mod network;
mod watch;

use self::network::Document;
pub(super) use self::watch::NavigationKind;
use self::watch::Watch;
use super::webmcp;
use super::{cdp_frame_url, page_end_for_ids, PageEnd, RwError, RwResult, TargetClosedKind};
use crate::network::record::{Handle, Owner, SessionKey};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

const QUIET: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LoadState {
    Commit,
    DomContentLoaded,
    Load,
    NetworkIdle,
}
use LoadState::*;

#[derive(Default)]
pub(super) struct Documents {
    pages: HashMap<String, PageDocuments>,
    sessions: HashMap<String, Session>,
    next_generation: u64,
    services: HashMap<String, Arc<Owner>>,
}

struct Session {
    webmcp: Option<webmcp::Enable>,
    owner: Arc<Owner>,
    page: String,
    root: String,
    worker: bool,
    before_tree: Option<Vec<Value>>,
}

#[derive(Default)]
pub(super) struct PageDocuments {
    #[cfg(feature = "python")]
    pub har_context: Option<String>,
    target: String,
    pub root_id: Option<Arc<std::sync::Mutex<Option<String>>>>,
    pub decisions: HashMap<String, (String, String)>,
    stale_idle: HashSet<String>,
    pub(crate) history: VecDeque<Handle>,
    retired: Vec<Handle>,
    requested: bool,
    requested_at: u64,
    last_dialog_opened: u64,
    pub auto_dialog_open: bool,
    initialized: bool,
    pub first_document: bool,
    #[cfg(feature = "python")]
    pub binding_cursor: u64,
    pub popup: bool,
    pub dialogs: Option<super::DialogInterest>,
    invalid_root: bool,
    pub main_frame: String,
    pub main_non_html: bool,
    frames: HashMap<String, FrameDocument>,
    #[cfg(feature = "python")]
    detached_frames: VecDeque<Value>,
    requests: HashMap<u64, Request>,
    #[cfg(test)]
    test_network: crate::network::record::NetworkStore,
    #[cfg(test)]
    test_seq: u64,
    watches: HashMap<u64, Watch>,
    next_watch: u64,
    idle: BTreeSet<(Instant, String)>,
    pub changed: Arc<Notify>,
    defer_network_wake: bool,
    crashed: bool,
}

struct Request {
    hop: Handle,
    navigation: Option<Arc<Document>>,
    frame: String,
    session: String,
    excluded: bool,
    counted: bool,
}

#[derive(Default)]
struct FrameDocument {
    webmcp: Option<Box<webmcp::Frame>>,
    parent: Option<String>,
    children: Vec<String>,
    waiting: HashSet<String>,
    name: String,
    target_url: String,
    owner: String,
    takeover: bool,
    placeholder: Option<String>,
    swapping: bool,
    confirmed_at: Option<u64>,
    changed_at: u64,
    url: Arc<OnceLock<String>>,
    // A replay can give us the loader before the request arrives.
    current: Arc<Document>,
    // The tree or a lifecycle event can identify a loader before frameNavigated.
    navigation_confirmed: bool,
    pending: Option<Arc<Document>>,
    pending_since: u64,
    child_requested_at: Option<u64>,
    last_navigation_start: u64,
    committing: Option<Arc<Document>>,
    pending_source_ended: bool,
    pending_init: Option<String>,
    has_lifecycle: bool,
    fired: [bool; 4],
    counts: [u64; 4],
    requests: HashSet<u64>,
    busy: usize,
    idle_at: Option<Instant>,
    self_idle: bool,
}

use NavigationKind::*;

impl FrameDocument {
    fn info(&self, id: &str, detached: bool) -> Value {
        serde_json::json!({"id":id, "parentId":self.parent, "name":self.name,
            "url":self.url.get().unwrap_or(&self.target_url), "detached":detached})
    }

    // Snapshots of a replay share its first address, even when the tree supplies it later.
    fn set_url(&mut self, url: String) {
        if let Err(url) = self.url.set(url) {
            self.url = Arc::new(OnceLock::from(url));
        }
    }

    fn fire(&mut self, state: LoadState, id: &str, watches: &HashMap<u64, Watch>) -> bool {
        let i = state as usize;
        if self.fired[i] {
            return false;
        }
        self.fired[i] = true;
        self.counts[i] += 1;
        for watch in watches.values() {
            if watch.frame == id && watch.detached.is_none() {
                if let Some(progress) = &watch.progress {
                    progress
                        .lock()
                        .unwrap()
                        .fired(watch.events.len() - 1, state);
                }
            }
        }
        true
    }
}

impl Documents {
    #[cfg(feature = "python")]
    pub fn har_pages(&self, context: &Option<String>) -> Vec<(String, String)> {
        let mut pages: Vec<_> = self
            .pages
            .iter()
            .filter(|(_, p)| !p.crashed && &p.har_context == context)
            .map(|(id, p)| (id.clone(), p.main_frame.clone()))
            .collect();
        pages.sort_by_key(|(id, _)| self.sessions.get(id).map(|s| s.owner.key.generation));
        pages
    }

    pub fn register(&mut self, session: &str, target: &str) {
        if target.is_empty() {
            return;
        }
        let mut page = PageDocuments {
            target: target.into(),
            main_frame: target.into(),
            ..Default::default()
        };
        page.frame(target, None, session);
        self.pages.insert(session.into(), page);
        self.attach(session, session, target, false, None);
    }

    pub fn attach(
        &mut self,
        page: &str,
        session: &str,
        root: &str,
        worker: bool,
        parent: Option<&str>,
    ) -> bool {
        let Some(docs) = self.pages.get_mut(page) else {
            return false;
        };
        if !worker && session != page {
            // Replaying an attachment must not reclaim a frame from its successor.
            if let Some(existing) = self.sessions.get(session) {
                return existing.page == page && existing.root == root && docs.owns(root, session);
            }
            if root == docs.main_frame {
                return false;
            }
            let Some(parent) = parent
                .map(str::to_owned)
                .or_else(|| docs.frames.get(root)?.parent.clone())
            else {
                return false;
            };
            if !docs.take_over(root, &parent, session) {
                return false;
            }
        }
        let root = if worker && root == docs.target {
            docs.main_frame.clone()
        } else {
            root.to_owned()
        };
        self.next_generation += 1;
        let owner = Arc::new(Owner {
            key: SessionKey {
                id: session.into(),
                generation: self.next_generation,
            },
            page: page.into(),
            frame: root.as_str().into(),
            worker,
            parent: self
                .sessions
                .get(page)
                .filter(|_| page != session)
                .map(|s| s.owner.clone()),
            service_worker: None,
        });
        if !worker && page != session {
            docs.transfer(&root, &owner.key);
        }
        self.sessions.insert(
            session.into(),
            Session {
                webmcp: None,
                owner,
                page: page.into(),
                root,
                worker,
                before_tree: (!worker).then(Vec::new),
            },
        );
        true
    }

    pub fn link_parent(&mut self, session: &str, parent: &str) {
        let Some(owner) = self.sessions.get(parent).map(|s| s.owner.clone()) else {
            return;
        };
        if let Some(source) = self.sessions.get_mut(session) {
            if let Some(child) = Arc::get_mut(&mut source.owner) {
                child.parent = Some(owner);
            }
        }
    }

    pub fn service(&mut self, session: &str, target: &str, context: Option<&str>) {
        let key = (Arc::<str>::from(target), context.map(Arc::<str>::from));
        if self
            .services
            .values()
            .any(|owner| owner.service_worker.as_ref() == Some(&key))
        {
            return;
        }
        self.next_generation += 1;
        self.services.insert(
            session.into(),
            Arc::new(Owner {
                key: SessionKey {
                    id: session.into(),
                    generation: self.next_generation,
                },
                page: session.into(),
                service_worker: Some(key),
                ..Default::default()
            }),
        );
    }

    pub(super) fn webmcp_session(
        &mut self,
        id: &str,
    ) -> Option<(&mut Option<webmcp::Enable>, &mut PageDocuments)> {
        let source = self.sessions.get_mut(id)?;
        let page = self.pages.get_mut(&source.page)?;
        if source.worker || page.crashed || !page.owns(&source.root, id) {
            return None;
        }
        Some((&mut source.webmcp, page))
    }

    pub fn frame_session(&self, session: &str) -> bool {
        self.sessions
            .get(session)
            .is_some_and(|s| !s.worker && session != s.page)
    }

    pub fn public_request(&self, session: &str, event: &Value) -> bool {
        let Some(source) = self.sessions.get(session) else {
            return false;
        };
        let Some(page) = self.pages.get(&source.page) else {
            return false;
        };
        source.worker
            || event["params"]["frameId"]
                .as_str()
                .is_some_and(|id| page.owns(id, session))
    }

    pub fn network_owner(&self, session: &str) -> Option<&Arc<Owner>> {
        self.sessions
            .get(session)
            .map(|s| &s.owner)
            .or_else(|| self.services.get(session))
    }

    pub fn ended_sessions(&self, event: &Value) -> Vec<String> {
        let mut ended: Vec<_> = self
            .pages
            .iter()
            .filter(|(id, page)| page_end_for_ids(id, &page.target, event).is_some())
            .map(|(id, _)| id.clone())
            .collect();
        ended.extend(
            self.services
                .iter()
                .filter(|(_, owner)| owner.ended_by(event))
                .map(|(session, _)| session.clone()),
        );
        ended
    }

    pub fn retired(&mut self, session: &str) -> Vec<Handle> {
        self.registered(session)
            .map(|(_, page)| std::mem::take(&mut page.retired))
            .unwrap_or_default()
    }

    pub fn remove(&mut self, session: &str) {
        self.services.remove(session);
        if let Some(page) = self.pages.remove(session) {
            page.changed.notify_waiters();
            self.sessions.retain(|_, s| s.page != session);
        } else if let Some(source) = self.sessions.remove(session) {
            let Some(page) = self.pages.get_mut(&source.page) else {
                return;
            };
            if source.webmcp.is_some() {
                for frame in page.frames.values_mut().filter(|f| f.owner == session) {
                    frame.webmcp = None;
                }
            }
            if source.worker {
                let keys: Vec<_> = page
                    .requests
                    .iter()
                    .filter(|(_, r)| r.session == session)
                    .map(|(key, _)| key.clone())
                    .collect();
                for key in keys {
                    page.finish(&key, Instant::now());
                }
            } else {
                let Some(f) = page
                    .frames
                    .get_mut(&source.root)
                    .filter(|f| f.owner == session)
                else {
                    return;
                };
                f.pending_source_ended = f.pending.is_some();
                f.swapping = true;
                page.changed.notify_waiters();
                let parent = f.parent.clone();
                if let Some(parent) = parent.as_ref().and_then(|p| page.frames.get(p)) {
                    page.decisions
                        .insert(source.root, (session.into(), parent.owner.clone()));
                }
            }
        }
    }

    pub fn ended(&self, session: &str) -> bool {
        !self.sessions.contains_key(session)
    }

    pub fn deferred_frame(&self, parent: &str, child: &str) -> bool {
        self.sessions
            .get(parent)
            .and_then(|s| s.before_tree.as_ref())
            .is_some_and(|events| events.iter().any(|e| e["params"]["sessionId"] == child))
    }

    // Auto-attach can report grandchildren before the local parents are known.
    pub fn defer_attachment(&mut self, event: &Value) -> bool {
        // A known parent can accept the child before its own tree reply.
        let info = &event["params"]["targetInfo"];
        if info["type"] == "iframe"
            && self.owner(event).is_some_and(|(page, _)| {
                info["parentFrameId"].is_string()
                    || self.pages[page].parent(string(info, "targetId")).is_some()
            })
        {
            return false;
        }
        let Some(queue) = self
            .sessions
            .get_mut(string(event, "sessionId"))
            .and_then(|s| s.before_tree.as_mut())
        else {
            return false;
        };
        match string(event, "method") {
            "Target.attachedToTarget" if event["params"]["targetInfo"]["type"] == "iframe" => {
                queue.push(event.clone());
                true
            }
            "Target.detachedFromTarget" => {
                queue.retain(|e| e["params"]["sessionId"] != event["params"]["sessionId"]);
                false
            }
            _ => false,
        }
    }

    pub fn take_attachments(&mut self, session: &str) -> Vec<Value> {
        self.sessions
            .get_mut(session)
            .and_then(|s| s.before_tree.take())
            .unwrap_or_default()
    }

    pub fn unwatch(&mut self, session: &str, key: u64) {
        if let Some(page) = self.pages.get_mut(session) {
            page.unwatch(key);
        }
    }

    pub fn page(&mut self, session: &str) -> RwResult<&mut PageDocuments> {
        let page = self
            .pages
            .get_mut(session)
            .ok_or(RwError::TargetClosed(TargetClosedKind::Page))?;
        if page.crashed {
            return Err(RwError::PageCrashed);
        }
        Ok(page)
    }

    pub fn owner(&self, event: &Value) -> Option<(&str, &str)> {
        let id = string(event, "sessionId");
        let source = self.sessions.get(id)?;
        let page = self.pages.get(&source.page)?;
        let info = &event["params"]["targetInfo"];
        let parent = info["parentFrameId"].as_str();
        if source.worker {
            // A nested worker's frame belongs to its ancestor document session.
            if info["type"] != "worker" {
                return None;
            }
        } else if parent.is_some_and(|p| !page.owns(p, id)) || !page.owns(&source.root, id) {
            return None;
        }
        Some((&source.page, &source.root))
    }

    pub fn end_pages(&mut self, event: &Value) {
        self.services.retain(|_, owner| !owner.ended_by(event));
        self.pages.retain(|id, p| {
            let Some(end) = page_end_for_ids(id, &p.target, event) else {
                return true;
            };
            p.changed.notify_waiters();
            p.crashed = end == PageEnd::Crashed;
            if p.crashed {
                for frame in p.frames.values_mut() {
                    frame.webmcp = None;
                }
            }
            for w in p.watches.values_mut() {
                w.crashed = p.crashed;
            }
            p.crashed
        });
        self.sessions.retain(|_, s| {
            let Some(page) = self.pages.get(&s.page) else {
                return false;
            };
            if page.crashed {
                s.webmcp = None;
            }
            true
        });
    }

    pub fn root(&mut self, session: &str, id: &str, cursor: u64) {
        let Some(page) = self.pages.get_mut(session) else {
            return;
        };
        let old = &page.main_frame;
        if id.is_empty() || page.frames.get(old).is_none_or(|f| f.changed_at > cursor) {
            return;
        }
        page.invalid_root = false;
        if id == old {
            if let Some(cache) = &page.root_id {
                cache.lock().unwrap().get_or_insert_with(|| id.into());
            }
            return;
        }
        if page.frames.contains_key(id) {
            return;
        }
        let old = std::mem::replace(&mut page.main_frame, id.into());
        let mut frame = page.frames.remove(&old).unwrap();
        frame.changed_at = cursor;
        for child in &frame.children {
            page.frames.get_mut(child).unwrap().parent = Some(id.into());
        }
        for w in page.watches.values_mut().filter(|w| w.frame == old) {
            w.frame = id.into();
        }
        for r in page.requests.values_mut().filter(|r| r.frame == old) {
            r.frame = id.into();
        }
        for s in self.sessions.values_mut() {
            if s.page == session && s.root == old {
                s.root = id.into();
                Arc::make_mut(&mut s.owner).frame = id.into();
            }
        }
        if let Some(at) = frame.idle_at {
            page.idle.remove(&(at, old.clone()));
            page.idle.insert((at, id.into()));
        }
        if page.stale_idle.remove(&old) {
            page.stale_idle.insert(id.into());
        }
        page.frames.insert(id.into(), frame);
        if let Some(cache) = &page.root_id {
            *cache.lock().unwrap() = Some(id.into());
        }
    }

    fn registered(&mut self, session: &str) -> Option<(&Session, &mut PageDocuments)> {
        let source = self.sessions.get(session)?;
        Some((source, self.pages.get_mut(&source.page)?))
    }

    pub fn tree(&mut self, session: &str, node: &Value, cursor: u64, received: u64) {
        let root = string(&node["frame"], "id");
        self.root(session, root, cursor);
        let Some((source, page)) = self.registered(session) else {
            return;
        };
        if root == source.root && !source.worker && page.owns(root, session) {
            let now = Instant::now();
            page.advance(now);
            if page.seed_tree(node, session, None, cursor, received, now) {
                page.recalculate();
            }
        }
        if session == source.page {
            page.invalid_root = !page.initialized
                && root.is_empty()
                && !node.is_null()
                && !page
                    .frames
                    .get(&page.main_frame)
                    .is_some_and(|f| f.fired[0]);
            page.initialized = true;
        }
    }

    pub fn attached(&mut self, session: &str, cursor: u64, url: &str, name: Option<&str>) {
        if let Some((source, page)) = self.registered(session) {
            if let Some(f) = page
                .frames
                .get_mut(&source.root)
                .filter(|f| f.owner == session)
            {
                f.changed_at = cursor;
                if f.takeover || f.url.get().is_none() {
                    f.target_url = url.into();
                    if let Some(name) = name {
                        f.name = name.into();
                    }
                }
            }
        }
    }

    pub fn network_event(
        &mut self,
        seq: u64,
        method: &str,
        event: &Value,
        hop: Handle,
    ) -> Option<Arc<Notify>> {
        if let Some((source, page)) = self.registered(string(event, "sessionId")) {
            if hop.kind == Some("request") {
                if page.popup
                    && !page.first_document
                    && event["params"]["type"] == "Document"
                    && event["params"]["frameId"] == page.main_frame
                {
                    hop.before_popup_commit();
                }
                if page.history.len() == 100 {
                    page.history.pop_front();
                }
                page.history.push_back(hop.clone());
            }
            page.defer_network_wake = true;
            page.network(seq, method, event, source, Instant::now(), hop);
            page.defer_network_wake = false;
            if method == "Network.requestWillBeSent" && event["params"]["type"] == "Document" {
                if let Some(frame) = page.frames.get_mut(string(&event["params"], "frameId")) {
                    if frame.pending.is_some() && frame.pending_since == seq {
                        frame.child_requested_at = None;
                        frame.last_navigation_start = seq + 1;
                    }
                }
            }
            return Some(page.changed.clone());
        }
        None
    }

    pub fn push(&mut self, seq: u64, method: &str, event: &Value) {
        let session = string(event, "sessionId");
        let p = &event["params"];
        if method == "Page.frameNavigated" && p["frame"]["parentId"].is_null() {
            self.root(session, string(&p["frame"], "id"), seq + 1);
        }
        let Some((source, page)) = self.registered(session) else {
            return;
        };
        let now = Instant::now();
        if !source.worker && page.owns(&source.root, session) {
            page.apply(seq, method, p, source, session, now);
        }
    }
}

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

impl PageDocuments {
    pub fn finish_setup(&mut self, created: bool) {
        self.initialized = true;
        // Target.createTarget supplied the address even if the first tree was empty.
        if created {
            self.first_document = true;
            let root = self.main_frame.clone();
            if !self.frames[&root].fired[0] {
                self.reset(&root, "", 0, false, Instant::now());
            }
            let frame = self.frames.get_mut(&root).unwrap();
            if frame.url.get().is_none() {
                frame.set_url("about:blank".into());
            }
            self.invalid_root = false;
        }
    }

    pub fn require_root(&self) -> RwResult<()> {
        if self.invalid_root {
            return Err(RwError::Message(
                "CDP did not return a main frame id".into(),
            ));
        }
        Ok(())
    }

    pub fn navigation_pending_since(&self, id: &str, cursor: u64) -> bool {
        let Some(frame) = self.frames.get(id) else {
            return false;
        };
        let requested = if id == self.main_frame {
            self.requested.then_some(self.requested_at)
        } else {
            frame.child_requested_at
        };
        requested.is_some_and(|seq| seq >= cursor)
            || (frame.pending.is_some() && frame.pending_since >= cursor)
    }

    pub fn evaluation_stalled(&self, frame: &str, root: &str, cursor: u64) -> bool {
        // A dialog can close or a navigation can fail before the woken reader runs.
        let stalled = |id: &str| {
            self.navigation_pending_since(id, 0)
                || self
                    .frames
                    .get(id)
                    .is_some_and(|f| f.last_navigation_start > cursor)
        };
        self.auto_dialog_open
            || self.last_dialog_opened > cursor
            || stalled(frame)
            || (root != frame && stalled(root))
    }

    pub fn pending_navigation_url(&self) -> Option<String> {
        self.frames
            .get(&self.main_frame)?
            .pending
            .as_ref()?
            .selected()
            .map(|hop| hop.url())
    }

    pub(super) fn local_frames(&self) -> impl Iterator<Item = (&str, &str)> {
        self.frames
            .iter()
            .filter(|(_, frame)| !frame.swapping)
            .map(|(id, frame)| (id.as_str(), frame.owner.as_str()))
    }

    pub(super) fn webmcp_frame(&mut self, id: &str, session: &str) -> Option<&mut webmcp::Frame> {
        let frame = self.frames.get_mut(id)?;
        if frame.swapping || frame.owner != session {
            return None;
        }
        Some(frame.webmcp.get_or_insert_with(Default::default))
    }

    pub(super) fn webmcp_frames<'a>(
        &'a mut self,
        session: &'a str,
    ) -> impl Iterator<Item = &'a mut webmcp::Frame> {
        self.frames
            .values_mut()
            .filter(move |f| f.owner == session)
            .filter_map(|f| f.webmcp.as_deref_mut())
    }

    pub fn frame_url(&self, id: &str) -> Option<&String> {
        self.frames.get(id).filter(|f| !f.takeover)?.url.get()
    }

    fn owns(&self, id: &str, session: &str) -> bool {
        self.frames.get(id).is_some_and(|f| f.owner == session)
    }

    pub(super) fn local_frame_revision(&self, id: &str, session: &str) -> Option<u64> {
        self.frames
            .get(id)
            .filter(|f| f.owner == session && !f.swapping)
            .map(|f| f.changed_at)
    }

    pub(super) fn confirm_local(&mut self, id: &str, session: &str, revision: u64) -> bool {
        if self.local_frame_revision(id, session) != Some(revision) {
            return false;
        }
        self.frames.get_mut(id).unwrap().confirmed_at = Some(revision);
        true
    }

    pub(super) fn confirmed_local(&self, id: &str, session: &str) -> bool {
        self.local_frame_revision(id, session)
            .is_some_and(|rev| self.frames[id].confirmed_at == Some(rev))
    }

    fn frame(&mut self, id: &str, parent: Option<&str>, owner: &str) -> bool {
        if id.is_empty() {
            return false;
        }
        if let Some(f) = self.frames.get(id) {
            return parent.is_none() || f.parent.as_deref() == parent;
        }
        if let Some(parent) = parent {
            let Some(p) = self.frames.get_mut(parent) else {
                return false;
            };
            p.children.push(id.into());
            p.waiting.insert(id.into());
            if p.fired[NetworkIdle as usize] {
                self.stale_idle.insert(parent.into());
            }
        }
        self.changed.notify_waiters();
        self.frames.insert(
            id.into(),
            FrameDocument {
                owner: owner.into(),
                parent: parent.map(str::to_owned),
                ..Default::default()
            },
        );
        true
    }

    fn take_over(&mut self, id: &str, parent: &str, owner: &str) -> bool {
        self.advance(Instant::now());
        if !self.frame(id, Some(parent), owner) {
            return false;
        }
        self.decisions.remove(id);
        if self.frames[id].owner != owner {
            let frame = &self.frames[id];
            let stale: Vec<_> = frame
                .requests
                .iter()
                .copied()
                .filter(|key| {
                    let request = &self.requests[key];
                    request.navigation.is_none() && request.session == frame.owner
                })
                .collect();
            for key in stale {
                self.retired.push(self.requests[&key].hop.clone());
                self.finish(&key, Instant::now());
            }
        }
        if self.frames[id].owner != owner || self.frames[id].swapping || !self.frames[id].fired[0] {
            self.remove_children(id);
            let f = self.frames.get_mut(id).unwrap();
            f.webmcp = None;
            f.owner = owner.into();
            f.takeover = true;
            f.swapping = false;
            f.confirmed_at = None;
            self.recalculate();
        }
        self.changed.notify_waiters();
        true
    }

    // Sibling frames can change while the selected document and its owners stay live.
    pub(super) fn pin_documents(
        &self,
        frame: &str,
        session: &str,
    ) -> RwResult<impl Fn(&Self) -> bool + use<>> {
        let mut path = Vec::new();
        let mut id = frame;
        loop {
            let node = self.frames.get(id).ok_or(RwError::FrameOwnershipChanged)?;
            if node.swapping || (path.is_empty() && node.owner != session) {
                return Err(RwError::FrameOwnershipChanged);
            }
            path.push((id.to_owned(), node.owner.clone(), node.current.clone()));
            let Some(parent) = &node.parent else { break };
            id = parent;
        }
        Ok(move |docs: &Self| {
            path.iter().all(|(id, owner, document)| {
                docs.frames.get(id).is_some_and(|node| {
                    !node.swapping && &node.owner == owner && Arc::ptr_eq(document, &node.current)
                })
            })
        })
    }

    pub(super) fn children(&self, frame: &str) -> &[String] {
        self.frames
            .get(frame)
            .map_or(&[], |f| f.children.as_slice())
    }

    pub(super) fn has_document(&self, frame: &str) -> bool {
        self.frames
            .get(frame)
            .is_some_and(|f| f.navigation_confirmed || f.url.get().is_some() || f.has_lifecycle)
    }

    pub(super) fn parent(&self, frame: &str) -> Option<&str> {
        self.frames.get(frame)?.parent.as_deref()
    }

    pub(super) fn session(&self, frame: &str) -> Option<&str> {
        self.frames
            .get(frame)
            .filter(|f| !f.swapping)
            .map(|f| f.owner.as_str())
    }

    pub(super) fn snapshot(&self) -> Vec<Value> {
        let mut result = Vec::with_capacity(self.frames.len());
        let mut stack = vec![&self.main_frame];
        while let Some(id) = stack.pop() {
            let frame = &self.frames[id];
            result.push(frame.info(id, false));
            stack.extend(frame.children.iter().rev());
        }
        #[cfg(feature = "python")]
        result.extend(self.detached_frames.iter().cloned());
        result
    }

    #[cfg(feature = "python")]
    pub(super) fn was_removed(&self, id: &str) -> bool {
        self.detached_frames.iter().any(|info| info["id"] == id)
    }

    pub(super) fn document_number(&self, id: &str) -> Option<u64> {
        Some(self.frames.get(id)?.counts[Commit as usize])
    }

    pub fn detached(&self, id: &str) -> bool {
        !self.frames.contains_key(id)
    }

    pub fn confirm_detach(&mut self, id: &str, session: &str, cursor: u64) -> bool {
        if !self.owns(id, session) {
            return false;
        }
        self.advance(Instant::now());
        self.mark_removal(id, cursor);
        self.detach(id);
        self.recalculate();
        true
    }

    fn seed_tree(
        &mut self,
        node: &Value,
        owner: &str,
        parent: Option<&str>,
        cursor: u64,
        received: u64,
        now: Instant,
    ) -> bool {
        let frame = &node["frame"];
        let id = string(frame, "id");
        let loader = string(frame, "loaderId");
        // An earlier lifecycle event can commit the same loader without metadata.
        if let Some(doc) = self.frames.get_mut(id).filter(|f| {
            f.owner == owner
                && !f.swapping
                && f.changed_at > cursor
                && !loader.is_empty()
                && f.current.loader == loader
        }) {
            if doc.name.is_empty() {
                doc.name = string(frame, "name").into();
            }
            if doc.url.get().is_none() {
                if let Some(url) = cdp_frame_url(frame).filter(|s| !matches!(s.as_str(), "" | ":"))
                {
                    doc.set_url(url);
                }
            }
        }
        if self
            .frames
            .get(id)
            .is_some_and(|f| f.owner != owner || f.changed_at > cursor)
            || !self.frame(id, parent.or_else(|| frame["parentId"].as_str()), owner)
        {
            return false;
        }
        let mut changed = self.evidence(id, loader, Some(frame), received, "tree", now);
        let doc = self.frames.get_mut(id).unwrap();
        if !doc.swapping {
            doc.confirmed_at = Some(doc.changed_at);
        }
        if let Some(children) = node["childFrames"].as_array() {
            for child in children {
                changed |= self.seed_tree(child, owner, Some(id), cursor, received, now);
            }
        }
        changed
    }

    fn mark_removal(&mut self, id: &str, cursor: u64) {
        // A stale tree could otherwise recreate a child that no longer has a record.
        if let Some(parent) = self.frames[id].parent.clone() {
            self.frames.get_mut(&parent).unwrap().changed_at = cursor;
        }
    }

    fn stop_idle(&mut self, id: &str) {
        let doc = self.frames.get_mut(id).unwrap();
        if let Some(at) = doc.idle_at.take() {
            self.idle.remove(&(at, id.into()));
        }
        doc.self_idle = false;
        if doc.fired[NetworkIdle as usize] {
            self.stale_idle.insert(id.into());
        }
    }

    fn start_idle(&mut self, id: &str, now: Instant) {
        let f = self.frames.get_mut(id).unwrap();
        if f.busy != 0 || f.idle_at.is_some() {
            return;
        }
        let at = now + QUIET;
        f.idle_at = Some(at);
        let earliest = self.idle.first().is_none_or(|entry| at < entry.0);
        self.idle.insert((at, id.into()));
        if earliest && !self.defer_network_wake {
            self.changed.notify_waiters();
        }
    }

    pub fn advance(&mut self, now: Instant) -> Option<Instant> {
        if self.idle.first().is_some_and(|(at, _)| *at <= now) {
            self.recalculate();
        }
        while self.idle.first().is_some_and(|(at, _)| *at <= now) {
            let (_, id) = self.idle.pop_first().unwrap();
            if let Some(doc) = self.frames.get_mut(&id) {
                doc.self_idle = true;
                doc.idle_at = None;
                self.refresh_idle(id);
            }
        }
        self.idle.first().map(|entry| entry.0)
    }

    // A request start invalidates idle only on the next recalculation.
    fn recalculate(&mut self) {
        // Revoke stale children before a detach can make their parent idle.
        let dirty = std::mem::take(&mut self.stale_idle);
        let (quiet, busy): (Vec<_>, Vec<_>) =
            dirty.into_iter().partition(|id| self.frames[id].self_idle);
        for id in busy.into_iter().chain(quiet) {
            self.refresh_idle(id);
        }
    }

    fn refresh_idle(&mut self, mut id: String) {
        while let Some(f) = self.frames.get_mut(&id) {
            let idle = f.self_idle && f.waiting.is_empty();
            if idle == f.fired[NetworkIdle as usize] {
                break;
            }
            if idle {
                f.fire(NetworkIdle, &id, &self.watches);
                if !self.defer_network_wake {
                    self.changed.notify_waiters();
                }
            } else {
                f.fired[NetworkIdle as usize] = false;
            }
            let Some(parent) = f.parent.clone() else {
                break;
            };
            let p = self.frames.get_mut(&parent).unwrap();
            if idle {
                p.waiting.remove(&id);
            } else {
                p.waiting.insert(id);
            }
            id = parent;
        }
    }

    fn remove_children(&mut self, id: &str) {
        let children = std::mem::take(&mut self.frames.get_mut(id).unwrap().children);
        for child in children {
            self.detach(&child);
        }
    }

    fn detach(&mut self, id: &str) {
        let Some(doc) = self.frames.remove(id) else {
            return;
        };
        #[cfg(feature = "python")]
        {
            if self.detached_frames.len() == 128 {
                self.detached_frames.pop_front();
            }
            self.detached_frames.push_back(doc.info(id, true));
        }
        if let Some(at) = doc.idle_at {
            self.idle.remove(&(at, id.into()));
        }
        if let Some(p) = doc.parent.as_ref().and_then(|p| self.frames.get_mut(p)) {
            p.children.retain(|child| child != id);
            if p.waiting.remove(id) {
                self.stale_idle.insert(doc.parent.clone().unwrap());
            }
        }
        self.decisions.remove(id);
        self.stale_idle.remove(id);
        for child in doc.children {
            self.detach(&child);
        }
        for request in doc.requests {
            if let Some(hop) = self.requests.remove(&request).map(|r| r.hop) {
                self.retired.push(hop);
            }
        }
        for w in self.watches.values_mut().filter(|w| w.frame == id) {
            w.detached.get_or_insert(doc.counts);
        }
        self.changed.notify_waiters();
    }

    fn reset(&mut self, id: &str, loader: &str, cursor: u64, opened: bool, now: Instant) {
        // A lifecycle commit can publish the document before frameNavigated.
        self.reset_idle(id);
        let f = self.frames.get_mut(id).unwrap();
        f.webmcp = None;
        f.navigation_confirmed = false;
        f.child_requested_at = None;
        // B can commit after C has already become pending. Both remain live.
        let matches_pending = f.pending.as_ref().is_some_and(|doc| doc.loader == loader);
        let previous = f.committing.take();
        f.current = if !opened && matches_pending {
            f.pending.take().unwrap()
        } else {
            // The previous transfer can finish before the commit arrives.
            let committing = previous.filter(|doc| doc.loader == loader).or_else(|| {
                f.requests
                    .iter()
                    .filter_map(|key| self.requests[key].navigation.as_ref())
                    .find(|doc| doc.loader == loader && !Arc::ptr_eq(doc, &f.current))
                    .cloned()
            });
            if opened || (f.pending_source_ended && committing.is_none()) {
                f.pending = None;
            }
            committing
                .filter(|_| !opened)
                .unwrap_or_else(|| Document::new(loader))
        };
        f.changed_at = cursor;
        f.confirmed_at = None;
        f.placeholder = None;
        f.takeover = false;
        f.fired[..3].fill(false);
        f.has_lifecycle = f.pending_init.as_deref() == Some(loader);
        if f.has_lifecycle
            || f.pending_init.as_deref() != f.pending.as_ref().map(|doc| doc.loader.as_str())
        {
            f.pending_init = None;
        }
        f.fire(Commit, id, &self.watches);
        self.start_idle(id, now);
        self.changed.notify_waiters();
    }

    fn reset_idle(&mut self, id: &str) {
        self.stop_idle(id);
        if self.stale_idle.remove(id) {
            self.refresh_idle(id.into());
        }
    }

    fn commit_requests(&mut self, id: &str, now: Instant) {
        self.reset_idle(id);
        let f = self.frames.get_mut(id).unwrap();
        f.navigation_confirmed = true;
        f.busy = 0;
        f.requests.retain(|key| {
            let request = self.requests.get_mut(key).unwrap();
            if let Some(doc) = &request.navigation {
                let current = Arc::ptr_eq(doc, &f.current);
                if current || f.pending.as_ref().is_some_and(|p| Arc::ptr_eq(doc, p)) {
                    request.counted = current && !request.excluded;
                    f.busy += request.counted as usize;
                    return true;
                }
            }
            if let Some(hop) = self.requests.remove(key).map(|r| r.hop) {
                self.retired.push(hop);
            }
            false
        });
        self.start_idle(id, now);
    }

    fn evidence(
        &mut self,
        id: &str,
        loader: &str,
        frame: Option<&Value>,
        cursor: u64,
        kind: &str,
        now: Instant,
    ) -> bool {
        let mut url = frame.and_then(cdp_frame_url);
        let opened = kind == "Page.documentOpened";
        let restore = kind == "BackForwardCacheRestore";
        if let Some(name) = frame.and_then(|f| f["name"].as_str()) {
            self.frames.get_mut(id).unwrap().name = name.into();
        }
        let f = &self.frames[id];
        let blank = !opened && matches!(url.as_deref(), Some("" | ":"));
        if blank
            && (f.takeover
                || !f.fired[0]
                || (id == self.main_frame && !self.first_document && f.current.loader.is_empty()))
            && !(id == self.main_frame && f.target_url == "about:blank")
        {
            let changed = f.placeholder.as_deref() != Some(loader);
            self.stop_idle(id);
            let f = self.frames.get_mut(id).unwrap();
            f.placeholder = Some(loader.into());
            f.takeover = true;
            return changed;
        }
        let known = f.fired[0] && f.placeholder.is_none();
        let seq = if kind == "tree" {
            cursor
        } else {
            cursor.saturating_sub(1)
        };
        let new_document = !known
            || opened
            || (restore && loader.is_empty())
            || (!loader.is_empty() && f.current.loader != loader);
        if id == self.main_frame {
            if !self.first_document && url.as_deref().is_some_and(|url| !matches!(url, "" | ":")) {
                self.first_document = true;
                self.changed.notify_waiters();
            }
            if let Some(mime) = frame.and_then(|f| f["mimeType"].as_str()) {
                self.main_non_html = !matches!(mime, "" | "text/html" | "application/xhtml+xml");
            } else if new_document && !opened {
                self.main_non_html = false;
            }
        }
        let commit = frame.is_some() && kind != "tree" && (new_document || !f.navigation_confirmed);
        if new_document {
            if !opened && (blank || url.as_deref().is_none_or(str::is_empty)) {
                url = Some(
                    f.pending
                        .iter()
                        .chain(&f.committing)
                        .find(|doc| doc.loader == loader)
                        .and_then(|doc| doc.selected())
                        .map(|hop| hop.url())
                        .unwrap_or_else(|| f.target_url.clone()),
                );
            }
            if commit && f.fired[0] {
                self.remove_children(id);
            }
            self.reset(id, loader, cursor, opened, now);
            let doc = self.frames.get_mut(id).unwrap();
            if !opened {
                doc.url = Arc::default();
            }
            doc.target_url.clear();
            if id == self.main_frame {
                self.requested = false;
                self.invalid_root = false;
            }
        }
        if commit {
            self.commit_requests(id, now);
        }
        let doc = self.frames.get_mut(id).unwrap();
        if std::mem::take(&mut doc.takeover) {
            self.changed.notify_waiters();
        }
        if let Some(url) = url.filter(|u| !u.is_empty() && u != ":") {
            if doc.url.get() != Some(&url) {
                doc.set_url(url);
                self.changed.notify_waiters();
            }
        }
        let restored = restore
            && (doc.fire(DomContentLoaded, id, &self.watches) | doc.fire(Load, id, &self.watches));
        if restored {
            self.changed.notify_waiters();
        }
        if opened {
            self.publish(id, Opened, seq);
        } else if new_document && (known || self.initialized) {
            self.publish(id, NewDocument, seq);
        }
        new_document || restored || commit
    }

    fn lifecycle(&mut self, id: &str, p: &Value, cursor: u64, now: Instant) -> bool {
        let f = &self.frames[id];
        let loader = string(p, "loaderId");
        let name = string(p, "name");
        if f.placeholder.as_deref() == Some(loader) {
            return false;
        }
        let committed = (name == "commit"
            || ((f.takeover || !f.fired[0]) && f.placeholder.is_none()))
            && self.evidence(id, loader, None, cursor, name, now);
        let doc = self.frames.get_mut(id).unwrap();
        if doc.current.loader != loader {
            if name == "init" {
                doc.pending_init = Some(loader.into());
            }
            return false;
        }
        let changed = match name {
            "init" | "commit" => {
                doc.has_lifecycle = true;
                false
            }
            "DOMContentLoaded" => doc.fire(DomContentLoaded, id, &self.watches),
            "load" => doc.fire(Load, id, &self.watches),
            _ => false,
        };
        if changed {
            self.changed.notify_waiters();
        }
        changed || committed
    }

    fn clear_requested(&mut self, id: &str) -> bool {
        if id == self.main_frame {
            std::mem::take(&mut self.requested)
        } else {
            let frame = self.frames.get_mut(id).unwrap();
            frame.child_requested_at.take().is_some()
        }
    }

    fn apply(
        &mut self,
        seq: u64,
        method: &str,
        p: &Value,
        source: &Session,
        session: &str,
        now: Instant,
    ) {
        if method == "Page.javascriptDialogOpening" {
            self.last_dialog_opened = seq + 1;
            self.changed.notify_waiters();
            return;
        }
        let frame = &p["frame"];
        let id = p["frameId"]
            .as_str()
            .or_else(|| frame["id"].as_str())
            .unwrap_or(&source.root);
        if method == "Page.frameNavigated" && self.frames.get(id).is_none_or(|f| f.swapping) {
            let parent = string(frame, "parentId");
            if self.owns(parent, session) {
                self.take_over(id, parent, session);
            }
        }
        if method == "Page.frameAttached" {
            let parent = string(p, "parentFrameId");
            if self.owns(parent, session) && self.take_over(id, parent, session) {
                self.transfer(id, &source.owner.key);
                self.frames.get_mut(id).unwrap().changed_at = seq + 1;
                if !self.frames[id].fired[0] {
                    self.reset(id, "", seq + 1, false, now);
                }
            }
            return;
        }
        let Some(f) = self.frames.get(id) else {
            if method == "Page.frameDetached" {
                self.frames.get_mut(&source.root).unwrap().changed_at = seq + 1;
            }
            return;
        };
        if method == "Page.frameDetached" {
            let swap = p["reason"] == "swap";
            let Some(parent) = &f.parent else { return };
            if !(swap && f.owner == session || self.owns(parent, session)) {
                return;
            }
            self.advance(now);
            if swap {
                if self.frames[id].owner == session {
                    self.remove_children(id);
                    let frame = self.frames.get_mut(id).unwrap();
                    frame.webmcp = None;
                    frame.swapping = true;
                    self.changed.notify_waiters();
                    frame.changed_at = seq + 1;
                }
            } else {
                self.mark_removal(id, seq + 1);
                self.detach(id);
            }
            self.recalculate();
            return;
        }
        if f.owner != session {
            return;
        }
        self.advance(now);
        let changed = match method {
            "Page.lifecycleEvent" => self.lifecycle(id, p, seq + 1, now),
            "Page.frameRequestedNavigation" if p["disposition"] == "currentTab" => {
                let frame = self.frames.get_mut(id).unwrap();
                frame.last_navigation_start = seq + 1;
                if id == self.main_frame {
                    self.requested = true;
                    self.requested_at = seq;
                } else {
                    frame.child_requested_at = Some(seq);
                }
                self.changed.notify_waiters();
                return;
            }
            "Page.javascriptDialogClosed" => {
                if self.clear_requested(id) && p["result"] == false {
                    let message = "navigation cancelled by beforeunload dialog".into();
                    self.publish(
                        id,
                        Failed {
                            loader: String::new(),
                            url: String::new(),
                            message,
                        },
                        seq,
                    );
                }
                return;
            }
            "Page.domContentEventFired" | "Page.loadEventFired" | "Page.frameStoppedLoading" => {
                if method == "Page.frameStoppedLoading" && self.clear_requested(id) {
                    self.changed.notify_waiters();
                }
                if method != "Page.frameStoppedLoading" && id != self.main_frame {
                    return;
                }
                let f = &self.frames[id];
                if f.has_lifecycle || f.placeholder.is_some() {
                    return;
                }
                let first = !f.fired[0];
                if first {
                    // This event names no document. A pending tree can still supply its identity.
                    self.reset(id, "", f.changed_at, false, now);
                }
                let doc = self.frames.get_mut(id).unwrap();
                let changed = match method {
                    "Page.frameStoppedLoading" if id != self.main_frame => {
                        doc.fire(DomContentLoaded, id, &self.watches)
                            | doc.fire(Load, id, &self.watches)
                    }
                    "Page.domContentEventFired" => doc.fire(DomContentLoaded, id, &self.watches),
                    "Page.loadEventFired" => doc.fire(Load, id, &self.watches),
                    _ => false,
                };
                if changed {
                    self.changed.notify_waiters();
                }
                changed || first
            }
            "Page.navigatedWithinDocument" => {
                self.clear_requested(id);
                let frame = self.frames.get_mut(id).unwrap();
                frame.changed_at = seq + 1;
                frame.set_url(string(p, "url").into());
                self.publish(id, SameDocument, seq);
                return;
            }
            "Page.frameNavigated" | "Page.documentOpened" => {
                let loader = if method == "Page.documentOpened" {
                    self.frames[id].current.loader.clone()
                } else {
                    string(frame, "loaderId").into()
                };
                let kind = p["type"].as_str().unwrap_or(method);
                let changed = self.evidence(id, &loader, Some(frame), seq + 1, kind, now);
                self.frames.get_mut(id).unwrap().changed_at = seq + 1;
                self.clear_requested(id);
                if id == self.main_frame {
                    self.crashed = false;
                }
                changed
            }
            _ => return,
        };
        if changed {
            self.recalculate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::watch::WATCH_LIMIT;
    use super::*;
    use serde_json::json;

    impl PageDocuments {
        fn seed(&mut self, id: &str, parent: Option<&str>, loader: &str) {
            self.frame(id, parent, "s");
            self.reset(id, loader, 0, false, Instant::now());
            self.recalculate();
        }
    }

    fn page() -> PageDocuments {
        let mut docs = Documents::default();
        docs.register("s", "main");
        let mut page = docs.pages.remove("s").unwrap();
        page.seed("main", None, "a");
        page
    }

    fn emit(page: &mut PageDocuments, method: &str, p: Value, now: Instant) {
        let source = Session {
            webmcp: None,
            owner: Default::default(),
            page: "s".into(),
            root: "main".into(),
            worker: false,
            before_tree: None,
        };
        if method.starts_with("Network.") {
            page.test_seq += 1;
            let event = json!({"sessionId":"s","method":method,"params":p});
            if let Some(hop) = page
                .test_network
                .apply(page.test_seq, &event, &source.owner, true)
            {
                page.network(page.test_seq, method, &event, &source, now, hop);
            }
        } else {
            page.apply(1, method, &p, &source, "s", now);
        }
    }

    fn lifecycle(page: &mut PageDocuments, name: &str, loader: &str) {
        let params = json!({"name":name, "loaderId":loader, "frameId":"main"});
        emit(page, "Page.lifecycleEvent", params, Instant::now());
    }

    fn navigate(page: &mut PageDocuments, id: &str, now: Instant) {
        let params = json!({"frame":{"id":id, "loaderId":"b", "url":"about:blank"}});
        emit(page, "Page.frameNavigated", params, now);
    }

    fn idle(page: &PageDocuments, id: &str) -> bool {
        page.frames[id].fired[NetworkIdle as usize]
    }

    #[test]
    fn pending_init_selects_lifecycle_and_rejects_stale_load() {
        let mut p = page();
        lifecycle(&mut p, "init", "b");
        navigate(&mut p, "main", Instant::now());
        lifecycle(&mut p, "load", "a");
        emit(&mut p, "Page.loadEventFired", json!({}), Instant::now());
        assert!(!p.frames["main"].fired[Load as usize]);
        lifecycle(&mut p, "load", "b");
        assert!(p.frames["main"].fired[Load as usize]);
    }

    #[test]
    fn replay_seeds_without_navigation_or_duplicate_events() {
        let mut docs = Documents::default();
        docs.register("s", "main");
        docs.attached("s", 1, "", None);
        let blank = docs.page("s").unwrap();
        let now = Instant::now();
        emit(
            blank,
            "Page.frameStoppedLoading",
            json!({"frameId":"main"}),
            now,
        );
        blank.seed_tree(
            &json!({"frame":{"id":"main","url":"about:blank","loaderId":"L"}}),
            "s",
            None,
            1,
            3,
            now,
        );
        for name in ["commit", "DOMContentLoaded", "load"] {
            lifecycle(blank, name, "L");
        }
        assert!(blank.first_document && blank.frames["main"].fired[Load as usize]);
        assert_eq!(blank.frame_url("main").unwrap(), "about:blank");

        let mut p = page();
        let key = p.watch(None, false).unwrap();
        for _ in 0..2 {
            lifecycle(&mut p, "commit", "a");
            lifecycle(&mut p, "DOMContentLoaded", "a");
            lifecycle(&mut p, "load", "a");
        }
        assert_eq!(p.frames["main"].counts, [1, 1, 1, 0]);
        assert_eq!(p.get(key).unwrap().events.len(), 1);
        lifecycle(&mut p, "commit", "b");
        lifecycle(&mut p, "load", "b");
        let now = Instant::now();
        for url in ["", "https://example.test/b"] {
            p.seed_tree(&json!({"frame":{"id":"main","loaderId":"b","url":url,"mimeType":"application/json"}}),"s",None,3,4,now);
        }
        assert!(p.main_non_html);
        assert_eq!(p.frames["main"].counts, [2, 1, 2, 0]);
        assert_eq!(p.get(key).unwrap().events.len(), 2);
        assert_eq!(
            p.get(key).unwrap().events[1].url.get().unwrap(),
            "https://example.test/b"
        );
        p.advance(now + QUIET);
        emit(
            &mut p,
            "Network.requestWillBeSent",
            json!({"requestId":"late","frameId":"main"}),
            now + QUIET,
        );
        lifecycle(&mut p, "load", "b");
        assert!(!p.seed_tree(
            &json!({"frame":{"id":"main","loaderId":"b","url":"https://example.test/b"}}),
            "s",
            None,
            4,
            5,
            now + QUIET
        ));
        assert!(idle(&p, "main"));
    }

    #[test]
    fn delayed_wait_sees_load_before_replacement() {
        let mut p = page();
        let key = p.watch(None, false).unwrap();
        assert!(p.outcome(key, 0, Load, false).unwrap().is_none());
        lifecycle(&mut p, "load", "a");
        navigate(&mut p, "main", Instant::now());
        assert!(p.outcome(key, 0, Load, false).unwrap().is_some());
        assert!(!p.frames["main"].fired[Load as usize]);
    }

    #[test]
    fn each_open_restarts_idle_with_the_same_loader() {
        let mut p = page();
        let now = Instant::now() + QUIET;
        p.advance(now);
        assert!(idle(&p, "main"));
        for i in 1..=2 {
            let open = json!({"frame":{"id":"main"}});
            emit(&mut p, "Page.documentOpened", open, now);
            lifecycle(&mut p, "init", "a");
            assert_eq!(p.frames["main"].counts[0], i + 1);
            assert!(!idle(&p, "main"));
            assert_eq!(p.advance(now), Some(now + QUIET));
        }
    }

    #[test]
    fn same_document_preserves_state_and_history_is_bounded() {
        let mut p = page();
        lifecycle(&mut p, "load", "a");
        let key = p.watch(None, false).unwrap();
        for i in 0..70 {
            let params = json!({"frameId":"main","url":format!("about:blank#{i}")});
            emit(
                &mut p,
                "Page.navigatedWithinDocument",
                params,
                Instant::now(),
            );
        }
        assert_eq!(p.get(key).unwrap().events.len(), 71);
        assert_eq!(
            p.get(key).unwrap().events[70].url.get().unwrap(),
            "about:blank#69"
        );
        for _ in 70..=WATCH_LIMIT {
            emit(
                &mut p,
                "Page.navigatedWithinDocument",
                json!({"frameId":"main"}),
                Instant::now(),
            );
        }
        assert!(p.get(key).is_err());
        p.unwatch(key);
        assert!(p.watches.is_empty());
        assert!(p.frames["main"].fired[Load as usize]);
    }

    #[test]
    fn filtered_lifecycle_uses_main_events_and_child_stop() {
        let mut p = page();
        let now = Instant::now();
        p.seed("child", Some("main"), "c");
        for id in ["main", "child"] {
            emit(
                &mut p,
                "Page.frameStoppedLoading",
                json!({"frameId":id}),
                now,
            );
        }
        assert_eq!(p.frames["main"].counts, [1, 0, 0, 0]);
        assert_eq!(p.frames["child"].counts, [1, 1, 1, 0]);
        emit(&mut p, "Page.domContentEventFired", json!({}), now);
        emit(&mut p, "Page.loadEventFired", json!({}), now);
        assert_eq!(p.frames["main"].counts, [1, 1, 1, 0]);
    }

    #[test]
    fn request_before_or_after_the_quiet_interval() {
        for ms in [499, 501] {
            let mut p = page();
            let now = p.frames["main"].idle_at.unwrap() - QUIET + Duration::from_millis(ms);
            let request = json!({"frameId":"main","requestId":"f"});
            emit(&mut p, "Network.requestWillBeSent", request, now);
            assert_eq!(idle(&p, "main"), ms > 500);
            emit(
                &mut p,
                "Network.loadingFailed",
                json!({"requestId":"f"}),
                now,
            );
            p.advance(now + QUIET);
            assert!(idle(&p, "main"));
        }
    }

    #[test]
    fn excluded_requests_and_favicon_redirects_never_block() {
        let mut p = page();
        for (i, mut req) in [
            json!({"type":"EventSource"}),
            json!({"type":"Preflight"}),
            json!({"initiator":{"type":"preflight"}}),
            json!({"request":{"url":"data:,x"}}),
            json!({"request":{"url":"https://example.test/favicon.ico"}}),
            json!({"redirectResponse":{},"request":{"url":"https://example.test/icon"}}),
        ]
        .into_iter()
        .enumerate()
        {
            req["frameId"] = json!("main");
            req["requestId"] = json!(i.min(4).to_string());
            emit(&mut p, "Network.requestWillBeSent", req, Instant::now());
            assert_eq!(p.frames["main"].busy, 0);
        }
    }

    #[test]
    fn commit_keeps_only_its_request_and_removes_the_subtree() {
        let mut p = page();
        p.seed("child", Some("main"), "c");
        p.seed("nested", Some("child"), "d");
        let unchanged = p.pin_documents("nested", "s").unwrap();
        p.seed("sibling", Some("main"), "e");
        assert!(unchanged(&p));
        emit(
            &mut p,
            "Page.frameRequestedNavigation",
            json!({"frameId":"child","disposition":"currentTab"}),
            Instant::now(),
        );
        assert!(p.evaluation_stalled("child", "main", 2));
        assert!(p.evaluation_stalled("nested", "child", 2));
        assert!(!p.evaluation_stalled("nested", "main", 2));
        emit(
            &mut p,
            "Page.frameStoppedLoading",
            json!({"frameId":"child"}),
            Instant::now(),
        );
        assert!(!p.evaluation_stalled("child", "main", 2));
        assert!(p.evaluation_stalled("child", "main", 1));
        assert_eq!(p.parent("nested"), Some("child"));
        let first = p.watch(None, false).unwrap();
        let second = p.watch(None, false).unwrap();
        let now = Instant::now();
        for (id, frame) in [
            ("old", "main"),
            ("b", "main"),
            ("c", "main"),
            ("nested", "nested"),
        ] {
            let req = json!({"requestId":id, "loaderId":id, "type":"Document", "frameId":frame});
            emit(&mut p, "Network.requestWillBeSent", req, now);
        }
        assert!(unchanged(&p));
        assert!(p.navigation_pending_since("main", 3));
        assert!(!p.navigation_pending_since("main", 4));
        navigate(&mut p, "main", now);
        assert!(!unchanged(&p));
        assert!(p.navigation_pending_since("main", 3));
        assert_eq!(p.frames.len(), 1);
        assert_eq!(p.requests.len(), 2);
        let frame = &p.frames["main"];
        assert_eq!(frame.current.loader, "b");
        assert_eq!(frame.pending.as_ref().unwrap().loader, "c");
        assert_eq!(frame.busy, 1);
        assert_eq!(p.retired.len(), 2);
        emit(
            &mut p,
            "Network.responseReceived",
            json!({"requestId":"b","response":{"status":201}}),
            now,
        );
        assert_eq!(
            p.outcome(first, 1, Commit, true)
                .unwrap()
                .unwrap()
                .unwrap()
                .navigation()
                .unwrap()["status"],
            201
        );
        emit(
            &mut p,
            "Network.loadingFinished",
            json!({"requestId":"c"}),
            now,
        );
        assert!(p.watch(Some("child"), false).is_err());
        emit(
            &mut p,
            "Network.loadingFinished",
            json!({"requestId":"b"}),
            now,
        );
        p.advance(now + QUIET);
        assert!(idle(&p, "main"));
        let selected = Arc::downgrade(&p.frames["main"].current);
        p.reset("main", "later", 3, false, now + QUIET);
        p.unwatch(first);
        assert!(selected.upgrade().is_some());
        p.unwatch(second);
        assert!(selected.upgrade().is_none());

        let mut p = page();
        for id in ["b", "c"] {
            emit(
                &mut p,
                "Network.requestWillBeSent",
                json!({"requestId":id,"loaderId":id,"type":"Document","frameId":"main"}),
                now,
            );
        }
        emit(
            &mut p,
            "Network.responseReceived",
            json!({"requestId":"b","response":{"status":404}}),
            now,
        );
        emit(
            &mut p,
            "Network.loadingFinished",
            json!({"requestId":"b"}),
            now,
        );
        let watch = p.watch(None, false).unwrap();
        lifecycle(&mut p, "commit", "b");
        assert_eq!(p.frames["main"].busy, 1);
        navigate(&mut p, "main", now);
        assert_eq!(p.frames["main"].busy, 0);
        p.advance(now + QUIET);
        assert!(idle(&p, "main"));
        assert_eq!(p.frames["main"].pending.as_ref().unwrap().loader, "c");
        assert!(p
            .goto_error(watch, 0, Some("b"), "")
            .unwrap()
            .unwrap()
            .same(&p.frames["main"].current.selected().unwrap()));
    }

    #[test]
    fn child_navigation_revokes_parent_idle_until_detach() {
        for (request_first, tree, detach) in [
            (true, false, true),
            (false, false, true),
            (true, false, false),
            (false, false, false),
            (true, true, true),
        ] {
            let mut p = page();
            let main = p.pin_documents("main", "s").unwrap();
            let now = Instant::now();
            emit(
                &mut p,
                "Page.frameAttached",
                json!({"frameId":"f","parentFrameId":"main"}),
                now,
            );
            let request = json!({"requestId":"slow","loaderId":"slow","frameId":"f","type":"Document","request":{"url":"https://example.test/slow"}});
            if request_first {
                emit(&mut p, "Network.requestWillBeSent", request.clone(), now);
            }
            if tree {
                p.seed_tree(
                    &json!({"frame":{"id":"f","parentId":"main","loaderId":"empty","url":"about:blank"}}),
                    "s", Some("main"), 2, 2, now,
                );
            }
            for name in ["init", "commit", "DOMContentLoaded", "load"] {
                emit(
                    &mut p,
                    "Page.lifecycleEvent",
                    json!({"frameId":"f","loaderId":"empty","name":name}),
                    now,
                );
            }
            if !request_first {
                emit(&mut p, "Network.requestWillBeSent", request, now);
            }
            p.advance(now + QUIET);
            assert_eq!(p.frames["f"].busy, 1);
            assert!(!idle(&p, "f") && !idle(&p, "main"));
            if detach {
                emit(
                    &mut p,
                    "Page.frameDetached",
                    json!({"frameId":"f","reason":"remove"}),
                    now + QUIET,
                );
            } else {
                emit(
                    &mut p,
                    "Network.loadingFinished",
                    json!({"requestId":"slow"}),
                    now + QUIET,
                );
                assert!(!idle(&p, "main"));
                p.advance(now + QUIET + QUIET);
                assert!(idle(&p, "f"));
            }
            assert!(p.requests.is_empty() && idle(&p, "main"));
            assert!(main(&p));
        }
        let mut p = page();
        p.seed("child", Some("main"), "c");
        let now = Instant::now() + QUIET;
        p.advance(now);
        assert!(idle(&p, "main"));
        navigate(&mut p, "child", now);
        assert!(!idle(&p, "main"));
        let detach = json!({"frameId":"child","reason":"remove"});
        emit(&mut p, "Page.frameDetached", detach, now);
        assert!(idle(&p, "main"));
        assert_eq!(p.frames["main"].counts[NetworkIdle as usize], 2);
        p.seed("other", Some("main"), "d");
        p.advance(now + QUIET);
        let req = json!({"frameId":"main","requestId":"late","redirectResponse":{"status":302}});
        emit(&mut p, "Network.requestWillBeSent", req, now + QUIET);
        assert!(idle(&p, "main"));
        let remove = json!({"frameId":"other","reason":"remove"});
        emit(&mut p, "Page.frameDetached", remove, now + QUIET);
        assert!(!idle(&p, "main"));
    }

    #[test]
    fn frame_keeps_its_place_across_a_process_swap_and_back() {
        let mut p = page();
        p.seed("child", Some("main"), "c");
        p.seed("nested", Some("child"), "n");
        p.seed("sibling", Some("main"), "s");
        let local = p.pin_documents("child", "s").unwrap();
        let now = Instant::now();
        emit(
            &mut p,
            "Page.frameDetached",
            json!({"frameId":"child","reason":"swap"}),
            now,
        );
        assert!(!local(&p));
        assert!(p.detached("nested"));
        assert!(!p.detached("child"));
        let mut log = crate::CdpEventLog::new();
        log.documents.register("s", "main");
        log.documents.pages.insert("s".into(), p);
        let attach = json!({"sessionId":"s","method":"Target.attachedToTarget",
            "params":{"sessionId":"remote","targetInfo":{"type":"iframe","targetId":"child","parentFrameId":"main"}}});
        assert!(!log.documents.defer_attachment(&attach));
        log.push(attach);
        let cursor = log.cursor();
        for name in ["init", "load"] {
            log.push(json!({"sessionId":"remote","method":"Page.lifecycleEvent",
                "params":{"frameId":"child","loaderId":"d","name":name}}));
        }
        let tree = json!({"frame":{"id":"child","loaderId":"d","name":"child","url":"https://example.test/a"}});
        let received = log.cursor();
        log.documents.tree("remote", &tree, cursor, received);
        let mut p = log.documents.pages.remove("s").unwrap();
        assert_eq!(p.frames["child"].name, "child");
        assert_eq!(
            p.frames["child"].url.get().unwrap(),
            "https://example.test/a"
        );
        assert!(p.frames["child"].fired[Load as usize]);
        let remote = p.pin_documents("child", "remote").unwrap();
        assert_eq!(p.session("child"), Some("remote"));
        emit(
            &mut p,
            "Page.frameAttached",
            json!({"frameId":"child","parentFrameId":"main"}),
            now,
        );
        assert!(!remote(&p));
        assert_eq!(p.session("child"), Some("s"));
        assert_eq!(p.frames["main"].children, ["child", "sibling"]);
        emit(
            &mut p,
            "Page.frameDetached",
            json!({"frameId":"child","reason":"remove"}),
            now,
        );
        assert!(p.detached("child"));
    }

    #[test]
    fn swapped_frame_finishes_a_request_from_the_parent_session() {
        let mut log = crate::CdpEventLog::new();
        log.documents.register("s", "main");
        let page = log.documents.page("s").unwrap();
        page.seed("main", None, "m");
        page.seed("child", Some("main"), "c");
        let mut request = json!({"frameId":"child","requestId":"r","loaderId":"r",
            "type":"Document","request":{"url":"https://example.test/a"}});
        log.push(json!({"sessionId":"s","method":"Network.requestWillBeSent","params":request}));
        for (fetch, previous) in [("first", None), ("next", Some("first"))] {
            log.push(json!({"sessionId":"s","method":"Fetch.requestPaused","params":{
                "networkId":"r","requestId":fetch,"redirectedRequestId":previous,"request":{"postData":fetch}}}));
        }
        log.push(json!({"sessionId":"s","method":"Page.frameDetached","params":{"frameId":"child","reason":"swap"}}));
        assert!(log
            .documents
            .attach("s", "remote", "child", false, Some("main")));
        request["redirectResponse"] = json!({"status":302});
        request["request"]["url"] = json!("https://example.test/b");
        let seq = log.cursor();
        log.push(
            json!({"sessionId":"remote","method":"Network.requestWillBeSent","params":request}),
        );
        let selected = log.network_at(seq).unwrap();
        assert_eq!(selected.native(0, 0).request_body.as_deref(), Some("next"));
        assert!(log.documents.pages["s"].frames["child"]
            .pending
            .as_ref()
            .unwrap()
            .selected()
            .unwrap()
            .same(&selected));
        assert_eq!(log.documents.pages["s"].frames["child"].busy, 1);
        log.push(json!({"method":"Target.detachedFromTarget","params":{"sessionId":"remote"}}));
        log.push(json!({"sessionId":"s","method":"Page.frameAttached","params":{"frameId":"child","parentFrameId":"main"}}));
        assert_eq!(log.documents.pages["s"].frames["child"].busy, 1);
        log.push(json!({"sessionId":"s","method":"Page.frameNavigated","params":{"frame":{"id":"child","parentId":"main","loaderId":"error","url":"about:blank"}}}));
        let child = &log.documents.pages["s"].frames["child"];
        assert_eq!(child.busy, 0);
        assert!(child
            .pending
            .as_ref()
            .unwrap()
            .selected()
            .unwrap()
            .same(&selected));
        log.push(json!({"sessionId":"s","method":"Network.responseReceived","params":{"requestId":"r","response":{"status":200}}}));
        log.push(
            json!({"sessionId":"s","method":"Network.loadingFinished","params":{"requestId":"r"}}),
        );
        assert_eq!(log.documents.pages["s"].frames["child"].busy, 0);
        assert_eq!(selected.navigation().unwrap()["status"], 200);

        request["requestId"] = json!("old-owner");
        request["loaderId"] = json!("old-owner");
        request["redirectResponse"] = Value::Null;
        log.push(json!({"sessionId":"s","method":"Network.requestWillBeSent","params":request}));
        assert!(log
            .documents
            .attach("s", "other", "child", false, Some("main")));
        log.push(json!({"sessionId":"s","method":"Network.responseReceived","params":{"requestId":"old-owner","response":{"status":200}}}));
        let seq = log.cursor();
        for session in ["s", "other"] {
            log.push(json!({"sessionId":session,"method":"Network.loadingFailed","params":{"requestId":"old-owner","errorText":"failed"}}));
        }
        assert_eq!(log.network_at(seq).unwrap().kind, Some("requestfailed"));
        assert!(log.network_at(seq + 1).is_none());
        assert_eq!(log.documents.pages["s"].frames["child"].busy, 0);
        for (session, frame) in [("other", "child"), ("s", "main")] {
            log.push(json!({"sessionId":session,"method":"Network.requestWillBeSent",
                "params":{"frameId":frame,"requestId":"equal","loaderId":"equal","type":"Document","request":{"url":frame}}}));
        }
        let seq = log.cursor();
        log.push(json!({"sessionId":"other","method":"Network.requestWillBeSent",
            "params":{"frameId":"child","requestId":"image","loaderId":"error","type":"Image","request":{"url":"image"}}}));
        let image = log.network_at(seq).unwrap();
        log.push(json!({"method":"Target.detachedFromTarget","params":{"sessionId":"other"}}));
        log.push(json!({"sessionId":"s","method":"Page.frameAttached","params":{"frameId":"child","parentFrameId":"main"}}));
        assert_eq!(image.failure(u64::MAX).as_deref(), Some("net::ERR_ABORTED"));
        for (session, frame, status) in [("s", "main", 201), ("s", "child", 202)] {
            log.push(
                json!({"sessionId":session,"method":"Network.responseReceived",
                "params":{"requestId":"equal","loaderId":"equal","frameId":frame,"response":{"status":status}}}),
            );
            let doc = log.documents.pages["s"].frames[frame]
                .pending
                .as_ref()
                .unwrap();
            assert_eq!(
                doc.selected().unwrap().navigation().unwrap()["status"],
                status
            );
        }
        assert_eq!(log.documents.pages["s"].requests.len(), 2);
        log.push(json!({"sessionId":"s","method":"Network.loadingFinished","params":{"requestId":"equal"}}));
        assert_eq!(log.documents.pages["s"].frames["child"].busy, 1);
        let seq = log.cursor();
        log.push(json!({"sessionId":"s","method":"Page.frameNavigated","params":{"frame":{"id":"main","loaderId":"next","url":"about:blank"}}}));
        assert_eq!(log.network_at(seq).unwrap().kind, Some("requestfailed"));
        let seq = log.cursor();
        log.push(json!({"sessionId":"other","method":"Network.loadingFailed","params":{"requestId":"equal"}}));
        assert!(log.network_at(seq).is_none());
        assert!(log.documents.pages["s"].requests.is_empty());
    }

    #[test]
    fn parent_timer_rechecks_a_previously_idle_child() {
        let mut p = page();
        p.seed("child", Some("main"), "c");
        let now = Instant::now();
        emit(
            &mut p,
            "Network.requestWillBeSent",
            json!({"frameId":"main","requestId":"a"}),
            now,
        );
        p.advance(now + QUIET);
        assert!(idle(&p, "child"));
        emit(
            &mut p,
            "Network.requestWillBeSent",
            json!({"frameId":"child","requestId":"b"}),
            now + QUIET,
        );
        assert!(idle(&p, "child"));
        emit(
            &mut p,
            "Network.loadingFinished",
            json!({"requestId":"a"}),
            now + QUIET,
        );
        p.advance(now + QUIET + QUIET);
        assert!(!idle(&p, "main") && !idle(&p, "child"));
    }

    #[test]
    fn invalid_parents_and_stale_replay_cannot_create_frames() {
        let mut d = Documents::default();
        d.register("s", "");
        d.root("s", "main", 0);
        assert!(d.page("s").is_err());
        d.register("s", "main");
        let p = d.page("s").unwrap();
        p.seed("main", None, "a");
        p.seed("f", Some("main"), "f");
        p.seed("g", Some("f"), "g");
        for parent in ["f", "g", "missing"] {
            d.attach("s", "bad", "f", false, Some(parent));
        }
        assert!(!d.sessions.contains_key("bad"));
        let p = d.page("s").unwrap();
        emit(
            p,
            "Page.frameDetached",
            json!({"frameId":"f","reason":"swap"}),
            Instant::now(),
        );
        assert!(p.detached("g"));
        navigate(p, "main", Instant::now());
        assert!(p.detached("f"));
        d.attach("s", "late", "g", false, Some("f"));
        d.push(
            3,
            "Page.lifecycleEvent",
            &json!({"sessionId":"s","params":{"frameId":"g","loaderId":"g","name":"commit"}}),
        );
        assert!(d.page("s").unwrap().detached("g"));
    }

    #[test]
    fn data_has_no_document_request_and_favicon_redirect_releases_idle() {
        let mut p = page();
        let now = Instant::now();
        let mut req = json!({"frameId":"main","requestId":"b","loaderId":"b","type":"Document","request":{"url":"data:,text"}});
        emit(&mut p, "Network.requestWillBeSent", req.clone(), now);
        navigate(&mut p, "main", now);
        assert!(p.requests.is_empty() && p.frames["main"].current.selected().is_none());
        assert!(p.frames["main"].pending.is_none());
        req["type"] = json!("Image");
        req["requestId"] = json!("image");
        req["request"]["url"] = json!("https://example.test/image");
        emit(&mut p, "Network.requestWillBeSent", req.clone(), now);
        assert_eq!(p.frames["main"].busy, 1);
        req["request"]["url"] = json!("https://example.test/favicon.ico");
        req["redirectResponse"] = json!({"status":302});
        emit(&mut p, "Network.requestWillBeSent", req, now);
        p.advance(now + QUIET);
        assert!(idle(&p, "main"));
    }

    #[test]
    fn dismissal_rejects_the_requested_navigation_once() {
        let mut log = super::super::CdpEventLog::new();
        log.documents.register("s", "main");
        let key = log.documents.page("s").unwrap().watch(None, false).unwrap();
        for (method, params) in [
            (
                "Page.frameRequestedNavigation",
                json!({"frameId":"main","disposition":"currentTab"}),
            ),
            (
                "Page.frameRequestedNavigation",
                json!({"frameId":"main","disposition":"newTab"}),
            ),
            ("Page.javascriptDialogOpening", json!({"type":"alert"})),
            ("Page.javascriptDialogClosed", json!({"result":false})),
            (
                "Page.javascriptDialogOpening",
                json!({"type":"beforeunload"}),
            ),
            ("Page.javascriptDialogClosed", json!({"result":false})),
            ("Page.javascriptDialogClosed", json!({"result":false})),
        ] {
            log.push(json!({"sessionId":"s","method":method,"params":params}));
        }
        let p = log.documents.page("s").unwrap();
        let events = &p.get(key).unwrap().events;
        assert_eq!(events.len(), 2);
        assert!(
            matches!(&events[1].kind, Failed {message,..} if message == "navigation cancelled by beforeunload dialog")
        );
    }

    #[test]
    fn worker_traffic_belongs_only_to_its_attachment() {
        let mut log = super::super::CdpEventLog::new();
        log.documents.register("s", "main");
        log.documents.register("second", "main");
        for kind in ["worker", "service_worker"] {
            log.push(json!({
                "sessionId":"s", "method":"Target.attachedToTarget",
                "params":{"sessionId":kind, "targetInfo":{"type":kind}}
            }));
            log.push(json!({
                "sessionId":kind, "method":"Network.requestWillBeSent",
                "params":{"requestId":kind}
            }));
        }
        assert_eq!(log.documents.pages["s"].requests.len(), 1);
        log.documents.remove("worker");
        assert!(log.documents.pages["s"].requests.is_empty());
        log.documents.remove("s");
        assert!(log.documents.pages["second"].requests.is_empty());
        assert_eq!(log.documents.sessions.len(), 1);
    }
}
