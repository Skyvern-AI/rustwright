use super::headers::{HeaderEvidence, HeaderList};
#[cfg(any(feature = "python", test))]
use super::sizes::Transfer;
use super::timing::Timing;
use crate::{url_without_fragment, RustwrightNetworkRecord};
#[cfg(feature = "python")]
use crate::{RwError, RwResult};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

#[cfg(feature = "python")]
mod capture;

const GRACE: Duration = Duration::from_secs(5);
const EARLY_LIMIT: usize = 1024;
const EARLY_BYTES: usize = 4 << 20;

#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct SessionKey {
    pub id: Arc<str>,
    pub generation: u64,
}

#[derive(Clone, Default)]
pub(crate) struct Owner {
    pub key: SessionKey,
    pub page: Arc<str>,
    pub frame: Arc<str>,
    pub parent: Option<Arc<Owner>>,
    pub worker: bool,
    pub service_worker: Option<(Arc<str>, Option<Arc<str>>)>,
}

impl Owner {
    pub(crate) fn ended_by(&self, event: &Value) -> bool {
        event["sessionId"] == &*self.key.id
            || self
                .service_worker
                .as_ref()
                .is_some_and(|(target, _)| event["params"]["targetId"] == &**target)
    }

    fn descends_from(&self, key: &SessionKey) -> bool {
        let mut parent = self.parent.as_deref();
        while let Some(owner) = parent {
            if &owner.key == key {
                return true;
            }
            parent = owner.parent.as_deref();
        }
        false
    }
}

#[derive(Clone)]
pub(crate) struct Handle {
    chain: Arc<Mutex<Chain>>,
    index: usize,
    pub(crate) id: u64,
    pub(crate) previous: Option<u64>,
    pub(crate) kind: Option<&'static str>,
    pub(crate) page: Arc<str>,
}

#[derive(Clone)]
pub(crate) struct Stored {
    chain: Weak<Mutex<Chain>>,
    index: usize,
    id: u64,
    previous: Option<u64>,
    pub(crate) kind: Option<&'static str>,
    pub(crate) page: Arc<str>,
}

impl Stored {
    pub(crate) fn pin(&self) -> Option<Handle> {
        Some(Handle {
            chain: self.chain.upgrade()?,
            index: self.index,
            id: self.id,
            previous: self.previous,
            kind: self.kind,
            page: self.page.clone(),
        })
    }
}

struct Chain {
    last_pin: u64,
    origin: Arc<Owner>,
    session: SessionKey,
    wire: Arc<str>,
    hops: Vec<Hop>,
    // Each channel advances only when its own evidence arrives.
    slots: Vec<Option<usize>>,
    queued_bytes: usize,
    hidden: bool,
    aliases: Vec<SessionKey>,
    cursors: [usize; 2],
    queued: [VecDeque<HeaderEvidence>; 2],
    changed: Option<Arc<Notify>>,
}

#[derive(PartialEq, Eq)]
enum State {
    Started,
    Responded,
    Finished,
    Failed,
}

struct Head {
    url: String,
    method: String,
    resource: String,
    headers: HeaderList,
    post: Option<Vec<u8>>,
}

struct Response {
    url: String,
    status: Option<i64>,
    received: Instant,
    initial_length: Option<i64>,
    status_text: Option<String>,
    protocol: Option<String>,
    mime: String,
    remote_ip: Option<String>,
    port: Option<u64>,
    security: Option<Box<Value>>,
    disk: bool,
    worker: bool,
    headers: HeaderList,
    timing: Timing,
    before_cache: Option<Box<(u64, Timing)>>,
}

struct Hop {
    #[cfg(feature = "python")]
    capture: Option<Arc<crate::har::Body>>,
    id: u64,
    observed_start: bool,
    revision: u64,
    frame: Option<String>,
    before_popup_commit: bool,
    loader: Option<String>,
    head: Head,
    response: Option<Response>,
    state: State,
    terminal_seq: Option<u64>,
    failure: Option<String>,
    cached: bool,
    promised: bool,
    extra: [Option<HeaderEvidence>; 2],
    pause: Option<Box<Pause>>,
    preflight: Option<bool>,
    deadline: Option<Instant>,
    timestamp: Option<f64>,
    wall_time: Option<f64>,
    encoded: Option<i64>,
}

fn post_bytes(request: &Value) -> Option<Vec<u8>> {
    let mut bytes = None;
    if let Some(entries) = request["postDataEntries"].as_array() {
        for chunk in entries.iter().filter_map(|entry| entry["bytes"].as_str()) {
            if let Ok(data) = STANDARD.decode(chunk) {
                bytes.get_or_insert_with(Vec::new).extend(data);
            }
        }
    }
    bytes.or_else(|| request["postData"].as_str().map(|s| s.as_bytes().to_vec()))
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

impl Hop {
    fn start(seq: u64, event: &Value, owner: &Owner) -> Self {
        let p = &event["params"];
        let request = &p["request"];
        Self {
            #[cfg(feature = "python")]
            capture: None,
            // The first sequence is zero. Each event starts at most one hop.
            id: seq + 1,
            observed_start: event["method"] == "Network.requestWillBeSent",
            revision: seq,
            before_popup_commit: false,
            frame: text(&p["frameId"]).or_else(|| owner.worker.then(|| owner.frame.to_string())),
            loader: text(&p["loaderId"]),
            head: Head {
                url: url_without_fragment(request["url"].as_str().unwrap_or_default()).into(),
                method: text(&request["method"]).unwrap_or_else(|| "GET".into()),
                resource: text(&p["type"]).unwrap_or_else(|| "Other".into()),
                headers: HeaderList::from_event(event, "request"),
                post: post_bytes(request),
            },
            response: None,
            state: State::Started,
            terminal_seq: None,
            failure: None,
            cached: false,
            promised: false,
            extra: [None, None],
            pause: None,
            preflight: None,
            deadline: None,
            timestamp: p["timestamp"].as_f64(),
            wall_time: p["wallTime"].as_f64(),
            encoded: None,
        }
    }

    fn matches_document(&self, p: &Value) -> bool {
        p["frameId"]
            .as_str()
            .is_none_or(|id| self.frame.as_deref() == Some(id))
            && p["loaderId"]
                .as_str()
                .is_none_or(|id| self.loader.as_deref() == Some(id))
    }

    fn terminal(&self) -> bool {
        matches!(self.state, State::Finished | State::Failed)
    }

    fn finish(&mut self, seq: u64, failure: Option<String>, event: &Value) {
        let redirect = event["method"] == "Network.requestWillBeSent";
        if let Some(response) = &mut self.response {
            response.timing.finish(
                self.timestamp,
                event["params"]["timestamp"].as_f64(),
                redirect,
            );
        }
        self.revision = seq;
        self.terminal_seq = Some(seq);
        self.state = if failure.is_some() {
            State::Failed
        } else {
            State::Finished
        };
        self.failure = failure;
        if event["method"] == "Network.loadingFinished" {
            self.encoded = event["params"]["encodedDataLength"]
                .as_f64()
                .map(|n| n as i64);
        }
        self.deadline = Some(Instant::now() + GRACE);
    }

    fn raw(&self, channel: usize, closed: bool) -> Option<&HeaderList> {
        if let Some(extra) = &self.extra[channel] {
            return Some(&extra.fields);
        }
        if channel == 0 {
            if let Some(pause) = self.pause.as_ref().filter(|p| p.user) {
                return Some(&pause.raw);
            }
        }
        if !closed
            && !self.cached
            && (self.state == State::Started || self.promised)
            && self.deadline.is_none_or(|end| Instant::now() < end)
        {
            return None;
        }
        if channel == 0 {
            Some(self.headers(u64::MAX))
        } else {
            Some(&self.response.as_ref()?.headers)
        }
    }

    #[cfg(any(feature = "python", test))]
    fn sizes(&self, closed: bool) -> Option<Value> {
        if !self.terminal() {
            return None;
        }
        let response = self.response.as_ref()?;
        Some(
            Transfer {
                url: &self.head.url,
                method: &self.head.method,
                post_len: self
                    .pause
                    .as_ref()
                    .and_then(|p| p.post_len)
                    .unwrap_or_else(|| self.post(u64::MAX).map_or(0, <[u8]>::len)),
                request: self.raw(0, closed)?,
                status_text: response.status_text.as_deref().unwrap_or_default(),
                response: self.raw(1, closed)?,
                extra: self.extra[1].as_ref(),
                encoded: self.encoded,
            }
            .sizes(),
        )
    }

    fn visible<'a>(&'a self, field: &str, original: &'a str) -> &'a str {
        self.pause
            .as_ref()
            .and_then(|p| p.plan[field].as_str())
            .unwrap_or(original)
    }

    fn headers(&self, revision: u64) -> &HeaderList {
        self.pause
            .as_ref()
            .filter(|p| p.alias - 1 <= revision)
            .map_or(&self.head.headers, |p| &p.headers)
    }

    fn post(&self, revision: u64) -> Option<&[u8]> {
        self.pause
            .as_ref()
            .filter(|p| p.alias - 1 <= revision)
            .and_then(|p| p.post.as_deref())
            .or(self.head.post.as_deref())
    }
}

pub(super) fn value_bytes(value: &Value) -> usize {
    std::mem::size_of::<Value>()
        + match value {
            Value::String(s) => s.capacity(),
            Value::Array(items) => items.iter().map(value_bytes).sum(),
            Value::Object(map) => map
                .iter()
                .map(|(k, v)| std::mem::size_of::<String>() + k.capacity() + value_bytes(v))
                .sum(),
            _ => 0,
        }
}

impl Chain {
    fn bytes(&self) -> usize {
        let strings = |values: &[&Option<String>]| {
            values
                .iter()
                .filter_map(|v| v.as_ref())
                .map(String::capacity)
                .sum::<usize>()
        };
        let mut bytes = std::mem::size_of::<Self>()
            + self.wire.len()
            + self.hops.capacity() * std::mem::size_of::<Hop>()
            + self.slots.capacity() * std::mem::size_of::<Option<usize>>()
            + self.aliases.capacity() * std::mem::size_of::<SessionKey>()
            + self.queued_bytes
            + self
                .queued
                .iter()
                .map(|q| q.capacity() * std::mem::size_of::<HeaderEvidence>())
                .sum::<usize>();
        for h in &self.hops {
            bytes += strings(&[&h.loader, &h.frame, &h.failure])
                + h.head.url.capacity()
                + h.head.resource.capacity()
                + h.head.method.capacity()
                + h.head.headers.bytes()
                + h.head.post.as_ref().map_or(0, Vec::capacity)
                + h.extra
                    .iter()
                    .flatten()
                    .map(HeaderEvidence::bytes)
                    .sum::<usize>()
                + h.pause
                    .as_ref()
                    .map_or(0, |p| std::mem::size_of::<Pause>() + p.bytes());
            if let Some(r) = &h.response {
                bytes += r.url.capacity()
                    + r.mime.capacity()
                    + r.headers.bytes()
                    + strings(&[&r.status_text, &r.protocol, &r.remote_ip])
                    + r.security.as_deref().map_or(0, value_bytes)
                    + r.before_cache.as_deref().map_or(0, std::mem::size_of_val);
            }
        }
        bytes
    }

    fn respond(&mut self, seq: u64, event: &Value, redirect: bool) {
        let p = &event["params"];
        let (source, flag) = if redirect {
            ("redirectResponse", "redirectHasExtraInfo")
        } else {
            ("response", "hasExtraInfo")
        };
        let r = &p[source];
        let index = self.hops.len() - 1;
        let hop = &mut self.hops[index];
        hop.revision = seq;
        hop.state = State::Responded;
        hop.response = Some(Response {
            url: text(&r["url"]).unwrap_or_else(|| hop.head.url.clone()),
            status: r["status"].as_f64().map(|n| n as i64),
            received: Instant::now(),
            initial_length: r["encodedDataLength"].as_f64().map(|n| n as i64),
            status_text: text(&r["statusText"]),
            protocol: text(&r["protocol"]),
            mime: text(&r["mimeType"]).unwrap_or_default(),
            remote_ip: text(&r["remoteIPAddress"]),
            port: r["remotePort"].as_u64(),
            security: r.get("securityDetails").cloned().map(Box::new),
            disk: r["fromDiskCache"] == true,
            worker: r["fromServiceWorker"] == true,
            headers: HeaderList::from_event(event, source),
            timing: Timing::response(seq, hop.timestamp, hop.wall_time, &r["timing"], hop.cached),
            before_cache: None,
        });
        hop.promised = !hop.cached && p[flag] == true;
        if hop.promised {
            self.slots.push(Some(index));
            for channel in 0..2 {
                self.match_headers(seq, channel);
            }
        }
    }

    fn match_headers(&mut self, seq: u64, channel: usize) {
        while let Some(&index) = self.slots.get(self.cursors[channel]) {
            let Some(mut extra) = self.queued[channel].pop_front() else {
                break;
            };
            self.queued_bytes = self.queued_bytes.saturating_sub(extra.bytes());
            self.cursors[channel] += 1;
            let Some(index) = index else { continue };
            let hop = &mut self.hops[index];
            // An expired slot still consumes its ordinal.
            if hop.deadline.is_none_or(|end| Instant::now() < end) {
                if hop.head.resource != "Document"
                    && hop.observed_start
                    && hop.loader.as_deref() != Some(&*self.wire)
                {
                    extra.discard_native();
                }
                hop.extra[channel] = Some(extra);
                hop.revision = seq;
            }
        }
    }

    fn last_pause(&self, session: &SessionKey, skip: usize) -> Option<&str> {
        self.hops
            .iter()
            .rev()
            .skip(skip)
            .filter_map(|h| h.pause.as_ref())
            .find(|p| &p.session == session)
            .map(|p| p.fetch.as_str())
    }

    fn accepts(&self, pause: &Pause) -> bool {
        pause.predecessor.as_deref() == self.last_pause(&pause.session, 1)
    }

    fn evidence(&mut self, seq: u64, input: Input) -> Option<u64> {
        match input {
            Input::Extra(channel, extra) => {
                let bytes = extra.bytes();
                if self.cursors[channel] >= self.slots.len()
                    && (self.queued[channel].len() >= 32 || self.queued_bytes + bytes > EARLY_BYTES)
                {
                    return None;
                }
                self.queued_bytes += bytes;
                self.queued[channel].push_back(extra);
                self.match_headers(seq, channel);
                None
            }
            Input::Pause(pause) => {
                let alias = pause.alias;
                let hop = self.hops.last_mut().unwrap();
                hop.revision = seq;
                hop.pause = Some(Box::new(pause));
                Some(alias)
            }
        }
    }

    fn cache(&mut self, seq: u64) {
        let index = self.hops.len() - 1;
        let hop = &mut self.hops[index];
        if hop.cached {
            return;
        }
        hop.cached = true;
        hop.revision = seq;
        if let Some(response) = &mut hop.response {
            let timing = Timing::response(
                response.timing.revision,
                hop.timestamp,
                hop.wall_time,
                &Value::Null,
                true,
            );
            response.before_cache = Some(Box::new((
                seq,
                std::mem::replace(&mut response.timing, timing),
            )));
        }
        if hop.promised {
            hop.promised = false;
            let removed = self.slots.pop();
            debug_assert_eq!(removed, Some(Some(index)));
            for channel in 0..2 {
                self.cursors[channel] = self.cursors[channel].min(self.slots.len());
                if let Some(extra) = hop.extra[channel].take() {
                    self.queued_bytes += extra.bytes();
                    self.queued[channel].push_front(extra);
                }
            }
        }
    }

    fn handle(&self, shared: &Shared, index: usize, kind: &'static str) -> Handle {
        Handle {
            chain: shared.clone(),
            index,
            id: self.hops[index].id,
            previous: index.checked_sub(1).map(|i| self.hops[i].id),
            page: self.origin.page.clone(),
            kind: (!self.hidden
                && self.hops[index].observed_start
                && self.origin.service_worker.is_none())
            .then_some(kind),
        }
    }

    fn settled(&self) -> bool {
        self.hops.last().unwrap().terminal() && self.cursors == [self.slots.len(); 2]
    }

    fn notify(&mut self, wake: &mut Vec<Arc<Notify>>) {
        if let Some(changed) = self.changed.take() {
            wake.push(changed);
        }
    }

    fn request(&self, index: usize, revision: u64, navigation: bool) -> Value {
        let mut previous = None;
        for (i, hop) in self.hops[..=index].iter().enumerate() {
            let head = &hop.head;
            let mut value = json!({
                "request_id": &*self.wire,
                "loader_id": hop.loader, "frame_id": hop.frame, "resource_type": head.resource,
                "url": hop.visible("url", &head.url), "method": hop.visible("method", &head.method), "redirect_hop": i,
                "timestamp": hop.timestamp, "wall_time": hop.wall_time,
                "is_navigation_request": head.resource == "Document",
            });
            if let Some(pause) = &hop.pause {
                if let Some(method) = pause.plan.get("method") {
                    value["method"] = method.clone();
                }
                if !navigation {
                    if let Some(headers) = pause.plan.get("headers") {
                        value["route_headers"] = headers.clone();
                    }
                }
            }
            if hop.before_popup_commit {
                value["frame_id"] = Value::Null;
            }
            if navigation {
                value["post_data"] = Value::Null;
                value["post_data_entries"] = Value::Null;
                value["timing"] = Value::Null;
                if let Some(bytes) = hop.post(revision) {
                    match std::str::from_utf8(bytes) {
                        Ok(data) => value["post_data"] = json!(data),
                        Err(_) => {
                            value["post_data_entries"] = json!([{"bytes": STANDARD.encode(bytes)}])
                        }
                    }
                }
                head.headers.navigation(&mut value, None);
            } else {
                value["hop_id"] = json!(hop.id);
                value["revision"] = json!(revision.min(hop.revision));
            }
            if let Some(prev) = previous {
                value["redirected_from"] = prev;
            }
            if navigation && hop.terminal_seq.is_some_and(|end| revision >= end) {
                if let Some(failure) = &hop.failure {
                    value["failure_text"] = json!(failure);
                }
            }
            previous = Some(value);
        }
        previous.unwrap()
    }

    fn response(&self, index: usize, revision: u64, navigation: bool) -> Option<Value> {
        let hop = &self.hops[index];
        let r = hop.response.as_ref()?;
        let mut value = json!({
            "request_id": &*self.wire,
            "redirect_hop": index, "frame_id": hop.frame, "loader_id": hop.loader,
            "resource_type": hop.head.resource, "url": hop.visible("url", &r.url), "status": r.status,
            "status_text": r.status_text, "protocol": r.protocol, "remote_ip_address": r.remote_ip,
            "remote_port": r.port, "security_details": r.security,
            "from_disk_cache": r.disk, "from_service_worker": r.worker,
            "encoded_data_length": r.initial_length,
        });
        if hop.observed_start {
            value["request"] = self.request(index, revision, navigation);
        } else {
            value.as_object_mut()?.remove("redirect_hop");
        }
        if navigation {
            r.headers.navigation(&mut value, hop.extra[1].as_ref());
        } else {
            value["hop_id"] = json!(hop.id);
            value["revision"] = json!(revision.min(hop.revision));
            if let Some(pause) = &hop.pause {
                value["pause_id"] = json!(pause.alias);
            }
            if index + 1 < self.hops.len() {
                value["is_redirect"] = json!(true);
            }
            r.headers.project(&mut value);
        }
        Some(value)
    }
}

impl Handle {
    #[cfg(feature = "python")]
    pub(crate) fn previous_handle(&self) -> Option<Self> {
        let index = self.index.checked_sub(1)?;
        Some(
            self.chain
                .lock()
                .unwrap()
                .handle(&self.chain, index, "request"),
        )
    }

    #[cfg(feature = "python")]
    pub(crate) fn next_handle(&self, revision: u64) -> Option<Self> {
        let chain = self.chain.lock().unwrap();
        let index = self.index + 1;
        (chain.hops.get(index)?.id - 1 <= revision)
            .then(|| chain.handle(&self.chain, index, "request"))
    }

    pub(crate) fn route_info(&self) -> (Option<bool>, Option<Value>) {
        let chain = self.chain.lock().unwrap();
        let headers = self
            .index
            .checked_sub(1)
            .and_then(|i| chain.hops[i].pause.as_ref())
            .and_then(|p| p.plan.get("headers"))
            .cloned();
        (chain.hops[self.index].preflight, headers)
    }

    pub(crate) fn route_plan(&self, plan: &Value) {
        let mut chain = self.chain.lock().unwrap();
        let Some(pause) = &mut chain.hops[self.index].pause else {
            return;
        };
        if !plan.is_null() {
            pause.plan = plan.clone();
            if let Some(fields) = pause.plan.as_object_mut() {
                fields.remove("postData");
            }
            if let Some(headers) = plan["headers"].as_array() {
                let mut list = HeaderList::default();
                list.pairs = headers
                    .iter()
                    .filter_map(|h| Some((text(&h["name"])?, text(&h["value"])?)))
                    .collect();
                pause.headers = list;
            }
            if let Some(post) = plan["postData"].as_str() {
                pause.post = STANDARD.decode(post).ok();
            }
        }
        pause.user = true;
        if let Some(changed) = chain.changed.take() {
            changed.notify_waiters();
        }
    }

    pub(crate) fn before_popup_commit(&self) {
        self.chain.lock().unwrap().hops[self.index].before_popup_commit = true;
    }

    pub(crate) fn stored(&self) -> Stored {
        Stored {
            chain: Arc::downgrade(&self.chain),
            index: self.index,
            id: self.id,
            previous: self.previous,
            kind: self.kind,
            page: self.page.clone(),
        }
    }

    pub(crate) fn transfer(&self, session: &SessionKey) {
        let mut chain = self.chain.lock().unwrap();
        if chain.session != *session && !chain.hops[self.index].terminal() {
            let previous = std::mem::replace(&mut chain.session, session.clone());
            if !chain.aliases.contains(&previous) {
                chain.aliases.push(previous);
            }
        }
    }

    pub(crate) fn failure(&self, revision: u64) -> Option<String> {
        let chain = self.chain.lock().unwrap();
        let hop = &chain.hops[self.index];
        hop.terminal_seq
            .filter(|seq| *seq <= revision)
            .and(hop.failure.clone())
    }

    #[cfg(feature = "python")]
    pub(crate) fn post(&self, revision: u64) -> Option<Vec<u8>> {
        self.chain.lock().unwrap().hops[self.index]
            .post(revision)
            .map(<[u8]>::to_vec)
    }

    #[cfg(feature = "python")]
    pub(crate) fn headers(&self, revision: u64) -> String {
        let chain = self.chain.lock().unwrap();
        let mut payload = json!({});
        chain.hops[self.index]
            .headers(revision)
            .project(&mut payload);
        payload["headers"].to_string()
    }

    #[cfg(feature = "python")]
    pub(crate) fn response_visible(&self, revision: u64) -> bool {
        self.chain.lock().unwrap().hops[self.index]
            .response
            .as_ref()
            .is_some_and(|r| r.timing.revision <= revision)
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        self.index == other.index && Arc::ptr_eq(&self.chain, &other.chain)
    }

    pub(crate) fn has_response(&self) -> Option<bool> {
        let chain = self.chain.lock().unwrap();
        let hop = &chain.hops[self.index];
        (hop.terminal() || hop.response.is_some()).then_some(hop.response.is_some())
    }

    pub(crate) fn url(&self) -> String {
        let chain = self.chain.lock().unwrap();
        let hop = &chain.hops[self.index];
        hop.visible("url", &hop.head.url).to_owned()
    }

    pub(crate) async fn native_headers(&self, payload: &mut Value, deadline: Instant) {
        loop {
            let (changed, end) = {
                let mut chain = self.chain.lock().unwrap();
                let hop = &chain.hops[self.index];
                let Some(response) = &hop.response else {
                    return;
                };
                if hop.raw(1, false).is_some() {
                    response.headers.navigation(payload, hop.extra[1].as_ref());
                    return;
                }
                let end = deadline.min(response.received + Duration::from_millis(100));
                if end <= Instant::now() {
                    return;
                }
                let notify = chain.changed.get_or_insert_with(Default::default);
                (notify.clone().notified_owned(), end)
            };
            if tokio::time::timeout_at(end, changed).await.is_err() {
                return;
            }
        }
    }

    pub(crate) fn navigation_failure(&self) -> String {
        self.failure(u64::MAX)
            .filter(|reason| !reason.is_empty())
            .unwrap_or_else(|| "net::ERR_FAILED".into())
    }

    pub(crate) fn has_attachment_disposition(&self) -> bool {
        let chain = self.chain.lock().unwrap();
        chain.hops[self.index].response.as_ref().is_some_and(|r| {
            r.headers.pairs.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("content-disposition")
                    && value.to_ascii_lowercase().contains("attachment")
            })
        })
    }

    pub(crate) fn http_error(&self) -> bool {
        self.chain.lock().unwrap().hops[self.index]
            .response
            .as_ref()
            .and_then(|r| r.status)
            .is_some_and(|s| s >= 400)
    }

    #[cfg(feature = "python")]
    pub(crate) fn python_navigation(&self) -> Option<Value> {
        self.chain
            .lock()
            .unwrap()
            .response(self.index, u64::MAX, false)
    }

    pub(crate) fn navigation(&self) -> Option<Value> {
        self.chain
            .lock()
            .unwrap()
            .response(self.index, u64::MAX, true)
    }

    #[cfg(any(feature = "python", test))]
    pub(crate) fn timing(&self, revision: u64) -> Value {
        let chain = self.chain.lock().unwrap();
        let hop = &chain.hops[self.index];
        Timing::snapshot(
            hop.response
                .as_ref()
                .map(|r| match r.before_cache.as_deref() {
                    Some((seq, timing)) if revision < *seq => timing,
                    _ => &r.timing,
                }),
            revision,
            hop.terminal_seq.is_some_and(|end| revision >= end),
        )
    }

    pub(crate) fn event(&self, page: &str, seq: u64, kind: &str) -> Option<Value> {
        let chain = self.chain.lock().unwrap();
        if chain.origin.service_worker.is_some() || &*chain.origin.page != page {
            return None;
        }
        if kind == "response" {
            if chain.hops[self.index].response.as_ref()?.timing.revision > seq {
                return None;
            }
            chain.response(self.index, seq, false)
        } else {
            Some(chain.request(self.index, seq, false))
        }
    }

    pub(crate) fn native(&self, index: u64, navigation_epoch: u64) -> RustwrightNetworkRecord {
        let chain = self.chain.lock().unwrap();
        let hop = &chain.hops[self.index];
        RustwrightNetworkRecord {
            index,
            navigation_epoch,
            url: hop.visible("url", &hop.head.url).into(),
            method: hop.visible("method", &hop.head.method).into(),
            resource_type: hop.head.resource.to_ascii_lowercase(),
            request_headers: hop.raw(0, true).unwrap().pairs.clone(),
            request_body: hop
                .post(u64::MAX)
                .map(|b| String::from_utf8_lossy(b).into_owned()),
            response_status: hop
                .response
                .as_ref()
                .and_then(|r| r.status?.try_into().ok()),
            response_headers: hop
                .raw(1, true)
                .map(|h| h.pairs.clone())
                .unwrap_or_default(),
            failure: hop.failure.clone(),
            completed: hop.terminal(),
        }
    }

    pub(crate) fn body_ref(&self) -> crate::NativeNetworkBodyRef {
        let chain = self.chain.lock().unwrap();
        let hop = &chain.hops[self.index];
        let content = hop
            .raw(1, true)
            .map(|h| crate::header_content_type(&h.pairs))
            .unwrap_or_default();
        crate::NativeNetworkBodyRef {
            request_id: chain.wire.to_string(),
            session_id: chain.session.id.to_string(),
            content_type: if content.is_empty() {
                hop.response
                    .as_ref()
                    .map(|r| r.mime.to_ascii_lowercase())
                    .unwrap_or_default()
            } else {
                content
            },
            unavailable_reason: (self.index + 1 < chain.hops.len())
                .then(|| "redirect response body is unavailable".into()),
            response_status: hop
                .response
                .as_ref()
                .and_then(|r| r.status?.try_into().ok()),
            completed: hop.terminal(),
        }
    }

    #[cfg(feature = "python")]
    pub(crate) async fn wait(
        &self,
        page: &crate::PageInner,
        field: &str,
        timeout_ms: Option<f64>,
    ) -> RwResult<String> {
        let wait = self.wait_for_field(page, field);
        match timeout_ms {
            Some(ms) => tokio::time::timeout(crate::BrowserInner::command_timeout(Some(ms)), wait)
                .await
                .map_err(|_| RwError::Timeout(ms as u64))?,
            None => wait.await,
        }
    }

    #[cfg(feature = "python")]
    async fn wait_for_field(&self, page: &crate::PageInner, field: &str) -> RwResult<String> {
        if field == "body" {
            let (_live, stop) = tokio::sync::watch::channel(u64::MAX);
            let body = self
                .recorded_body(&page.browser.client, stop)
                .await?
                .ok_or_else(|| RwError::Message("Response body is unavailable".into()))?;
            return Ok(
                json!({"body":STANDARD.encode(body.bytes().await?), "base64Encoded":true})
                    .to_string(),
            );
        }
        let mut alive = page.browser.client.alive_tx.subscribe();
        let mut lifecycle = page.lifecycle.changed.subscribe();
        loop {
            let closed = page.lifecycle.is_closing_or_closed()
                || page.target_closed.load(std::sync::atomic::Ordering::SeqCst)
                || !*alive.borrow();
            let (changed, deadline) = {
                let mut chain = self.chain.lock().unwrap();
                let hop = &chain.hops[self.index];
                match field {
                    "sizes" => {
                        if let Some(sizes) = hop.sizes(closed) {
                            return Ok(sizes.to_string());
                        }
                        if closed || (hop.terminal() && hop.response.is_none()) {
                            return Err(RwError::Message(
                                "Unable to fetch sizes for failed request".into(),
                            ));
                        }
                    }
                    "request" | "response" => {
                        if let Some(headers) = hop.raw(usize::from(field == "response"), closed) {
                            let mut payload = json!({});
                            headers.project_raw(&mut payload);
                            return Ok(payload.to_string());
                        }
                        if closed || (hop.terminal() && hop.response.is_none()) {
                            return Err(RwError::Message("Response unavailable".into()));
                        }
                    }
                    _ => return Err(RwError::Message("Unknown network field".into())),
                }
                let deadline = hop.deadline;
                let notify = chain.changed.get_or_insert_with(Default::default);
                (notify.clone().notified_owned(), deadline)
            };
            tokio::select! {
                _ = changed => {},
                _ = lifecycle.changed() => {},
                _ = alive.changed() => {},
                _ = async {
                    if let Some(end) = deadline {
                        tokio::time::sleep_until(end).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {},
            }
        }
    }
}

struct Pause {
    #[cfg(feature = "python")]
    decision: Option<Box<Value>>,
    plan: Value,
    session: SessionKey,
    fetch: String,
    predecessor: Option<String>,
    user: bool,
    intercept_options: bool,
    joined: Option<tokio::sync::oneshot::Sender<Handle>>,
    raw: HeaderList,
    alias: u64,
    headers: HeaderList,
    post_len: Option<usize>,
    post: Option<Vec<u8>>,
}

enum Input {
    Extra(usize, HeaderEvidence),
    Pause(Pause),
}

impl Input {
    fn bytes(&self) -> usize {
        match self {
            Self::Extra(_, extra) => extra.bytes(),
            Self::Pause(pause) => pause.bytes(),
        }
    }
}

impl Pause {
    fn bytes(&self) -> usize {
        self.headers.bytes()
            + value_bytes(&self.plan)
            + self.raw.bytes()
            + self.post.as_ref().map_or(0, Vec::capacity)
            + self.fetch.len()
            + self.predecessor.as_ref().map_or(0, String::len)
    }
}

struct Early {
    session: SessionKey,
    wire: String,
    input: Input,
    bytes: usize,
    expires: Instant,
}

type Shared = Arc<Mutex<Chain>>;

// Replay and the native index share one pin. Page history owns its last 100 starts.
struct Retained {
    _chain: Shared,
    page: Arc<str>,
    bytes: usize,
}

#[derive(Default)]
pub(crate) struct NetworkStore {
    pub(crate) live: crate::delivery::Network,
    #[cfg(feature = "python")]
    pub(crate) har: crate::har::Registry,
    #[cfg(feature = "python")]
    pub(crate) sockets: super::socket::Sockets,
    disconnected: bool,
    // Wire IDs can collide across sessions. Never select a chain by ID alone.
    active: HashMap<Arc<str>, Vec<(SessionKey, Shared)>>,
    pub(crate) client: Weak<crate::CdpClient>,
    pub(crate) routers: HashMap<String, Arc<crate::interception::Router>>,
    retired: HashMap<SessionKey, HashMap<Arc<str>, u64>>,
    retirement_order: VecDeque<(u64, SessionKey, Arc<str>)>,
    retained: BTreeMap<u64, Retained>,
    pub(crate) retained_bytes: usize,
    next_prune: u64,
    by_id: HashMap<u64, Stored>,
    early: BTreeMap<u64, Early>,
    early_index: HashMap<SessionKey, HashMap<String, VecDeque<u64>>>,
    early_bytes: usize,
    pub(crate) dropped_early: u64,
    expires: VecDeque<(Instant, Weak<Mutex<Chain>>)>,
    pub(crate) wake: Vec<Arc<Notify>>,
}

impl NetworkStore {
    fn account(&mut self, seq: u64, chain: &mut Chain, shared: &Shared) {
        // Keep every still-replayable transition alive through its last receipt.
        let mut pin = self
            .retained
            .remove(&chain.last_pin)
            .unwrap_or_else(|| Retained {
                _chain: shared.clone(),
                page: chain.origin.page.clone(),
                bytes: 0,
            });
        self.retained_bytes -= pin.bytes;
        pin.bytes = chain.bytes();
        self.retained_bytes += pin.bytes;
        chain.last_pin = seq + 1;
        self.retained.insert(chain.last_pin, pin);
    }

    pub(crate) fn reserve_receipt(&mut self, seq: u64, bytes: usize) {
        // A chain that cannot fit beside its own receipt must not evict the log.
        if self.retained_bytes + bytes <= crate::CDP_EVENT_LOG_MAX_BYTES {
            return;
        }
        let key = seq + 1;
        if self
            .retained
            .get(&key)
            .is_none_or(|pin| pin.bytes + bytes <= crate::CDP_EVENT_LOG_MAX_BYTES)
        {
            return;
        }
        let pin = self.retained.remove(&key).unwrap();
        self.retained_bytes -= pin.bytes;
    }

    pub(crate) fn trim(&mut self, oldest: u64, room: usize) {
        while self.retained.first_key_value().is_some_and(|(&id, _)| {
            id <= oldest
                && (self.retained_bytes > room || self.retained.len() > crate::CDP_EVENT_LOG_LIMIT)
        }) {
            self.retained_bytes -= self.retained.pop_first().unwrap().1.bytes;
        }
    }

    pub(crate) fn release_page(&mut self, session: &str) {
        self.retained.retain(|_, pin| {
            if &*pin.page != session {
                return true;
            }
            self.retained_bytes -= pin.bytes;
            false
        });
    }

    pub(crate) fn handle(&self, id: u64) -> Option<Handle> {
        self.by_id.get(&id)?.pin()
    }

    pub(crate) fn join_route(
        &mut self,
        alias: u64,
    ) -> Option<(Instant, tokio::sync::oneshot::Receiver<Handle>)> {
        let early = self.early.get_mut(&alias)?;
        let Input::Pause(pause) = &mut early.input else {
            return None;
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        pause.joined = Some(tx);
        Some((early.expires, rx))
    }

    fn remove(&mut self, wire: &str, chain: &Shared) {
        if let Some(bucket) = self.active.get_mut(wire) {
            bucket.retain(|(_, c)| !Arc::ptr_eq(c, chain));
            if bucket.is_empty() {
                self.active.remove(wire);
            }
        }
    }

    fn prune(&mut self, seq: u64) {
        let now = Instant::now();
        while self
            .early
            .first_key_value()
            .is_some_and(|(_, e)| e.expires <= now)
        {
            self.drop_early();
        }
        while self.expires.front().is_some_and(|(at, _)| *at <= now) {
            if let Some(chain) = self.expires.pop_front().unwrap().1.upgrade() {
                let mut record = chain.lock().unwrap();
                record.queued = Default::default();
                record.slots = Vec::new();
                self.remove(&record.wire, &chain);
            }
        }
        if seq >= self.next_prune {
            self.next_prune = seq.saturating_add(256);
            self.by_id
                .retain(|_, handle| handle.chain.strong_count() > 0);
        }
    }

    fn drop_early(&mut self) {
        let (seq, e) = self.early.pop_first().unwrap();
        let wires = self.early_index.get_mut(&e.session).unwrap();
        let ids = wires.get_mut(&e.wire).unwrap();
        let removed = ids.pop_front();
        debug_assert_eq!(removed, Some(seq));
        if ids.is_empty() {
            wires.remove(&e.wire);
        }
        if wires.is_empty() {
            self.early_index.remove(&e.session);
        }
        self.early_bytes -= e.bytes;
        self.dropped_early += 1;
    }

    fn clear_early(&mut self, session: &SessionKey, wire: &str) {
        if let Some(wires) = self.early_index.get_mut(session) {
            if let Some(ids) = wires.remove(wire) {
                for id in ids {
                    self.early_bytes -= self.early.remove(&id).unwrap().bytes;
                }
            }
            if wires.is_empty() {
                self.early_index.remove(session);
            }
        }
    }

    fn buffer(&mut self, seq: u64, session: &SessionKey, wire: &str, mut input: Input) {
        let overhead = wire.len() + session.id.len() + std::mem::size_of::<Early>();
        if let Input::Pause(pause) = &mut input {
            // Keep the Fetch identity even when the payload cannot fit.
            if pause.bytes() + overhead > EARLY_BYTES {
                pause.post_len = pause.post.take().map(|body| body.len());
                if pause.bytes() + overhead > EARLY_BYTES {
                    pause.raw = HeaderList::default();
                    pause.headers = HeaderList::default();
                }
            }
        }
        let bytes = input.bytes() + overhead;
        if bytes > EARLY_BYTES {
            self.dropped_early += 1;
            return;
        }
        while self.early.len() >= EARLY_LIMIT || self.early_bytes + bytes > EARLY_BYTES {
            self.drop_early();
        }
        self.early_bytes += bytes;
        self.early_index
            .entry(session.clone())
            .or_default()
            .entry(wire.into())
            .or_default()
            .push_back(seq + 1);
        self.early.insert(
            seq + 1,
            Early {
                session: session.clone(),
                wire: wire.into(),
                input,
                bytes,
                expires: Instant::now() + GRACE,
            },
        );
    }

    fn find(&self, owner: &Owner, wire: &str, evidence: bool, p: &Value) -> Option<Shared> {
        let mut alias = None;
        let mut ambiguous = false;
        let bucket = self.active.get(wire)?;
        // The original (session, wire) entry takes precedence over a transferred name.
        if let Some((_, shared)) = bucket.iter().find(|(session, _)| *session == owner.key) {
            if bucket.len() == 1
                || shared
                    .lock()
                    .unwrap()
                    .hops
                    .last()
                    .is_some_and(|hop| hop.matches_document(p))
            {
                return Some(shared.clone());
            }
        }
        for (_, shared) in bucket {
            let c = shared.lock().unwrap();
            if c.session == owner.key
                || ((evidence || p.get("request").is_none()) && c.aliases.contains(&owner.key))
            {
                if c.hops.last().is_some_and(|hop| hop.matches_document(p))
                    && (evidence || p.get("request").is_none() || p["redirectResponse"].is_object())
                {
                    ambiguous |= alias.is_some();
                    alias = Some(shared.clone());
                }
                continue;
            }
            if c.origin.key.id == owner.key.id
                || c.session.id == owner.key.id
                || c.origin.page != owner.page
                || owner.service_worker.is_some()
                || c.origin.service_worker.is_some()
            {
                continue;
            }
            let hop = c.hops.last()?;
            let ancestor = evidence && c.origin.worker && c.origin.descends_from(&owner.key);
            let worker_script = p.get("request").is_none()
                && owner.worker
                && owner
                    .parent
                    .as_ref()
                    .is_some_and(|parent| parent.key == c.origin.key)
                && matches!(hop.head.resource.as_str(), "Script" | "Other")
                && hop.frame.as_deref() == Some(&*owner.frame);
            if ancestor || worker_script {
                ambiguous |= alias.is_some();
                alias = Some(shared.clone());
            }
        }
        if ambiguous {
            None
        } else {
            alias
        }
    }

    fn end_pauses(&self, chain: &Chain) {
        if matches!(&chain.hops[..], [h] if h.pause.is_none() && h.preflight.is_none()) {
            return;
        }
        if let Some(router) = self.routers.get(&*chain.origin.page) {
            for hop in &chain.hops {
                if let Some(pause) = &hop.pause {
                    router.cancel(pause.alias);
                } else if hop.preflight == Some(true) {
                    router.cancel(hop.id);
                }
            }
        }
    }

    pub(crate) fn abandon(&mut self, seq: u64, handle: &Handle) -> Option<Handle> {
        let mut chain = handle.chain.lock().unwrap();
        let hop = &chain.hops[handle.index];
        if hop.terminal() {
            return None;
        }
        if hop.response.is_none() && chain.cursors[0] == chain.slots.len() {
            let surplus = chain.queued[0].pop_front();
            chain.hops[handle.index].extra[0] = surplus;
        }
        let hop = &mut chain.hops[handle.index];
        hop.finish(seq, Some("net::ERR_ABORTED".into()), &Value::Null);
        hop.promised = false;
        chain.notify(&mut self.wake);
        self.remove(&chain.wire, &handle.chain);
        for key in chain
            .aliases
            .iter()
            .chain([&chain.session, &chain.origin.key])
        {
            self.clear_early(key, &chain.wire);
            let wires = self.retired.entry(key.clone()).or_default();
            if wires.insert(chain.wire.clone(), seq) != Some(seq) {
                self.retirement_order
                    .push_back((seq, key.clone(), chain.wire.clone()));
            }
        }
        while self.retirement_order.len() > crate::CDP_EVENT_LOG_LIMIT {
            let (seq, key, wire) = self.retirement_order.pop_front().unwrap();
            if let Some(wires) = self.retired.get_mut(&key) {
                if wires.get(&wire) == Some(&seq) {
                    wires.remove(&wire);
                }
                if wires.is_empty() {
                    self.retired.remove(&key);
                }
            }
        }
        chain.queued = Default::default();
        chain.queued_bytes = 0;
        self.end_pauses(&chain);
        let failed = chain.handle(&handle.chain, handle.index, "requestfailed");
        failed.kind?;
        self.account(seq, &mut chain, &handle.chain);
        self.live
            .publish(&failed.page, "requestfailed", seq, || failed.clone());
        Some(failed)
    }

    pub(crate) fn close(&mut self, seq: u64, session: &str) {
        self.close_with_reason(seq, session, "page");
    }

    pub(crate) fn close_with_reason(&mut self, seq: u64, session: &str, reason: &'static str) {
        #[cfg(feature = "python")]
        for id in self.sockets.close(session) {
            self.har.close_socket(id);
        }
        self.retired.retain(|key, _| &*key.id != session);
        if let Some(router) = self.routers.remove(session) {
            router.close(session);
        }
        self.live.close(session, reason);
        self.finish_open(seq, Some(session));
        self.release_page(session);
    }

    pub(crate) fn finish_open(&mut self, seq: u64, session: Option<&str>) {
        self.disconnected |= session.is_none();
        if session.is_none() {
            for (id, router) in self.routers.drain() {
                router.close(&id);
            }
        }
        self.active.retain(|_, bucket| {
            bucket.retain(|(_, shared)| {
                let mut chain = crate::lock_unpoisoned(shared);
                if session.is_some_and(|id| &*chain.origin.page != id && &*chain.session.id != id) {
                    return true;
                }
                for hop in &mut chain.hops {
                    if !hop.terminal() {
                        hop.finish(seq, Some("net::ERR_ABORTED".into()), &Value::Null);
                    }
                    hop.promised = false;
                }
                chain.notify(&mut self.wake);
                false
            });
            !bucket.is_empty()
        });
    }

    // Some Chromium loaders restart Fetch on redirect without linking the two pauses.
    pub(crate) fn link_pause(&mut self, seq: u64, owner: &Owner, p: &mut Value) {
        if !p["redirectedRequestId"].is_null()
            || !p["responseStatusCode"].is_null()
            || !p["responseErrorReason"].is_null()
        {
            return;
        }
        let (Some(wire), Some(fetch)) = (p["networkId"].as_str(), p["requestId"].as_str()) else {
            return;
        };
        self.prune(seq);
        // Fetch can run ahead of requestWillBeSent, even by several hops.
        let pending = self
            .early_index
            .get(&owner.key)
            .and_then(|w| w.get(wire))
            .and_then(|ids| {
                ids.iter().rev().find_map(|id| match &self.early[id].input {
                    Input::Pause(pause) => Some(&pause.fetch),
                    _ => None,
                })
            });
        let previous = pending.cloned().or_else(|| {
            let shared = self.find(owner, wire, true, p)?;
            let chain = shared.lock().unwrap();
            if chain.hops.last()?.terminal() {
                return None;
            }
            chain.last_pause(&owner.key, 0).map(str::to_owned)
        });
        if let Some(previous) = previous.filter(|id| !id.is_empty() && id != fetch) {
            p["redirectedRequestId"] = Value::String(previous);
        }
    }

    pub(crate) fn apply(
        &mut self,
        seq: u64,
        event: &Value,
        owner: &Arc<Owner>,
        public: bool,
    ) -> Option<Handle> {
        if self.disconnected {
            return None;
        }
        let method = event["method"].as_str()?;
        let p = &event["params"];
        #[cfg(feature = "python")]
        if method.starts_with("Network.webSocket") && !self.har.is_empty() {
            if let Some((id, update)) = self.sockets.observe(seq, owner, event) {
                self.har.socket(owner, id, update);
            }
            return None;
        }
        let input = match method {
            "Network.requestWillBeSentExtraInfo" => {
                Some(Input::Extra(0, HeaderEvidence::from_event(event)))
            }
            "Network.responseReceivedExtraInfo" => {
                Some(Input::Extra(1, HeaderEvidence::from_event(event)))
            }
            "Fetch.requestPaused"
                if p["responseStatusCode"].is_null() && p["responseErrorReason"].is_null() =>
            {
                Some(Input::Pause(Pause {
                    #[cfg(feature = "python")]
                    decision: None,
                    plan: Value::Null,
                    session: owner.key.clone(),
                    fetch: text(&p["requestId"]).unwrap_or_default(),
                    predecessor: text(&p["redirectedRequestId"]),
                    user: false,
                    intercept_options: p["request"]["method"] == "OPTIONS"
                        && self
                            .routers
                            .get(&*owner.page)
                            .is_some_and(|r| r.enabled(&owner.page)),
                    joined: None,
                    alias: seq + 1,
                    raw: HeaderList::from_event(event, "request"),
                    headers: HeaderList::provisional_pause(event),
                    post_len: None,
                    post: post_bytes(&p["request"]),
                }))
            }
            "Network.requestWillBeSent"
            | "Network.requestServedFromCache"
            | "Network.responseReceived"
            | "Network.loadingFinished"
            | "Network.loadingFailed" => None,
            _ => return None,
        };
        let wire = p[if method == "Fetch.requestPaused" {
            "networkId"
        } else {
            "requestId"
        }]
        .as_str()?;
        if matches!(method, "Network.loadingFinished" | "Network.loadingFailed") {
            self.clear_early(&owner.key, wire);
        }
        self.prune(seq);
        let start = method == "Network.requestWillBeSent";
        let redirect = start && p["redirectResponse"].is_object();
        let shared = self.find(owner, wire, input.is_some(), p);
        if let Some(ids) = self.retired.get_mut(&owner.key) {
            if start && !redirect {
                ids.remove(wire);
            }
            if shared.is_none() && ids.contains_key(wire) {
                return None;
            }
        }
        // Attaching to an existing page can miss the start. Keep the response
        // without publishing an invented request or adding it to page history.
        let response_only = method == "Network.responseReceived" && shared.is_none();
        let shared = if start || response_only {
            if let Some(old) = shared
                .as_ref()
                .filter(|c| !c.lock().unwrap().hops.last().unwrap().terminal())
            {
                if !redirect {
                    return None;
                }
                old.clone()
            } else {
                if let Some(old) = shared {
                    self.remove(wire, &old);
                }
                let wire: Arc<str> = wire.into();
                let chain = Arc::new(Mutex::new(Chain {
                    last_pin: 0,
                    origin: owner.clone(),
                    session: owner.key.clone(),
                    wire: wire.clone(),
                    hops: Vec::with_capacity(1),
                    slots: Vec::new(),
                    aliases: Vec::new(),
                    hidden: false,
                    queued_bytes: 0,
                    cursors: [0; 2],
                    queued: Default::default(),
                    changed: None,
                }));
                self.active
                    .entry(wire)
                    .or_default()
                    .push((owner.key.clone(), chain.clone()));
                chain
            }
        } else if let Some(chain) = shared {
            chain
        } else {
            if let Some(input) = input {
                self.buffer(seq, &owner.key, wire, input);
            }
            return None;
        };
        let mut chain = shared.lock().unwrap();
        if chain.session != owner.key
            && chain.aliases.contains(&owner.key)
            && !chain.hops.last()?.matches_document(p)
        {
            return None;
        }
        let mut publish = None;
        if let Some(input) = input {
            if let Input::Pause(pause) = &input {
                if chain.hops.last()?.terminal() || !chain.accepts(pause) {
                    self.buffer(seq, &owner.key, wire, input);
                    return None;
                }
            }
            if let Some(alias) = chain.evidence(seq, input) {
                let handle = chain.handle(&shared, chain.hops.len() - 1, "request");
                self.by_id.insert(alias, handle.stored());
            }
        } else if start || response_only {
            if let Some(previous) = chain.hops.last() {
                if chain.session != owner.key {
                    return None;
                }
                if !chain.aliases.is_empty()
                    && previous.head.resource == "Document"
                    && (previous.frame.as_deref() != p["frameId"].as_str()
                        || previous.loader.as_deref() != p["loaderId"].as_str())
                {
                    return None;
                }
                let new_response = previous.response.is_none();
                chain.respond(seq, event, true);
                chain.hops.last_mut().unwrap().finish(seq, None, event);
                if !chain.hidden && chain.origin.service_worker.is_none() {
                    let index = chain.hops.len() - 1;
                    if new_response && chain.hops[index].response.as_ref()?.status.is_some() {
                        self.live.publish(&chain.origin.page, "response", seq, || {
                            chain.handle(&shared, index, "response")
                        });
                    }
                    self.live
                        .publish(&chain.origin.page, "requestfinished", seq, || {
                            chain.handle(&shared, index, "requestfinished")
                        });
                }
            } else if redirect && p["redirectHasExtraInfo"] == true {
                chain.slots.push(None);
            }
            let mut hop = Hop::start(seq, event, owner);
            if hop.head.method == "OPTIONS" && p["initiator"]["type"] == "preflight" {
                // Freeze the policy on the first receipt, in either arrival order.
                let early = self
                    .early_index
                    .get(&owner.key)
                    .and_then(|w| w.get(wire))
                    .and_then(|ids| {
                        ids.iter().find_map(|id| match &self.early[id].input {
                            Input::Pause(p) => Some(p.intercept_options),
                            _ => None,
                        })
                    });
                let active = self
                    .routers
                    .get(&*owner.page)
                    .is_some_and(|router| router.preflight(owner, hop.id, early));
                hop.preflight = Some(active);
            }
            chain.hidden |= !public
                || !hop.observed_start
                || hop.head.url.starts_with("data:")
                || hop.head.url.ends_with("/favicon.ico")
                || hop.preflight == Some(true);
            chain.hops.push(hop);
            let handle = chain.handle(&shared, chain.hops.len() - 1, "request");
            self.by_id.insert(seq + 1, handle.stored());
            #[cfg(feature = "python")]
            if start && (!chain.hidden || owner.service_worker.is_some()) {
                let hop = chain.hops.last_mut()?;
                hop.capture = self.har.admit(owner, &handle);
            }
            if !self.early.is_empty() {
                let mut pending = Vec::new();
                let sources = std::iter::successors(Some(owner.as_ref()), |s| {
                    s.parent.as_deref().filter(|_| owner.worker)
                });
                for key in sources.map(|s| &s.key).chain(&chain.aliases) {
                    if let Some(wires) = self.early_index.get_mut(key) {
                        if let Some(ids) = wires.remove(wire) {
                            pending.extend(ids);
                        }
                        if wires.is_empty() {
                            self.early_index.remove(key);
                        }
                    }
                }
                pending.sort_unstable();
                for id in pending {
                    let e = &self.early[&id];
                    if let Input::Pause(pause) = &e.input {
                        if !chain.accepts(pause) {
                            self.early_index
                                .entry(e.session.clone())
                                .or_default()
                                .entry(e.wire.clone())
                                .or_default()
                                .push_back(id);
                            continue;
                        }
                    }
                    let mut e = self.early.remove(&id).unwrap();
                    if let Input::Pause(pause) = &mut e.input {
                        if let Some(joined) = pause.joined.take() {
                            let _ = joined.send(handle.clone());
                        }
                    }
                    self.early_bytes -= e.bytes;
                    if let Some(alias) = chain.evidence(seq, e.input) {
                        self.by_id.insert(alias, handle.stored());
                    }
                }
            }
            if response_only {
                chain.hops.last_mut()?.head.url = text(&p["response"]["url"]).unwrap_or_default();
                chain.respond(seq, event, false);
            }
            publish = Some(if response_only { "response" } else { "request" });
        } else {
            if chain.hops.last()?.terminal() {
                return None;
            }
            if chain.session != owner.key {
                if owner.worker {
                    chain.session = owner.key.clone();
                } else if !chain.aliases.contains(&owner.key) {
                    return None;
                }
            }
            match method {
                "Network.requestServedFromCache" => chain.cache(seq),
                "Network.responseReceived" if chain.hops.last()?.state == State::Started => {
                    chain.respond(seq, event, false);
                    publish = Some("response");
                }
                "Network.loadingFinished" | "Network.loadingFailed" => {
                    let hop = chain.hops.last()?;
                    let nav =
                        hop.head.resource == "Document" && hop.loader.as_deref() == Some(wire);
                    let aborted_204 =
                        !nav && hop.response.as_ref().and_then(|r| r.status) == Some(204);
                    let failure = (method == "Network.loadingFailed" && !aborted_204).then(|| {
                        ["errorText", "blockedReason"]
                            .iter()
                            .find_map(|key| p[*key].as_str().filter(|v| !v.is_empty()))
                            .unwrap_or_default()
                            .to_owned()
                    });
                    publish = Some(if failure.is_some() {
                        "requestfailed"
                    } else {
                        "requestfinished"
                    });
                    if failure.is_some()
                        && chain.hops.last()?.response.is_none()
                        && chain.cursors[0] == chain.slots.len()
                    {
                        let surplus = chain.queued[0].pop_front();
                        chain.hops.last_mut()?.extra[0] = surplus;
                    }
                    chain.hops.last_mut()?.finish(seq, failure, event);
                    self.end_pauses(&chain);
                    chain.queued = Default::default();
                    chain.queued_bytes = 0;
                    if !chain.settled() {
                        self.expires
                            .push_back((chain.hops.last()?.deadline?, Arc::downgrade(&shared)));
                    }
                }
                _ => return None,
            }
        }
        chain.notify(&mut self.wake);
        if chain.settled() {
            chain.slots = Vec::new();
            chain.queued = Default::default();
            self.remove(wire, &shared);
        }
        self.account(seq, &mut chain, &shared);
        let kind = publish?;
        let handle = chain.handle(&shared, chain.hops.len() - 1, kind);
        if handle.kind.is_some()
            && (kind != "response" || chain.hops.last()?.response.as_ref()?.status.is_some())
        {
            self.live
                .publish(&handle.page, kind, seq, || handle.clone());
        }
        Some(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_independent_header_channels() {
        // Uppercase events belong to A, lowercase events to B. D promises a pair,
        // K is a disk-cached redirect. A digit tags the raw field that follows.
        for (events, expected) in [
            ("S0Q0XRF", vec!["00"]),
            ("SRF0Q0X", vec!["00"]),
            ("S0QRE0X", vec!["00"]),
            ("SDK0Q0X2Q2XRF", vec!["00", "--", "22"]),
            ("SCRF", vec!["--"]),
            ("S0Q0XRCF", vec!["--"]),
            ("D0Q0X1Q1XRF", vec!["11"]),
            ("0Q0XD1Q1XRF", vec!["11"]),
            ("SNF", vec!["--"]),
            ("S0Q0X1QDEF", vec!["00", "1-"]),
            ("0Q0XSRF", vec!["00"]),
            ("0XS0QRF", vec!["00"]),
            ("Ss0Q1q1xRrfF0X", vec!["00", "11"]),
            ("SDDR0Q0X1Q1X2Q2XF", vec!["00", "11", "22"]),
        ] {
            let mut log = crate::CdpEventLog::new();
            log.documents.register("s", "main");
            let mut tag = String::new();
            let mut handles = Vec::new();
            for token in events.chars() {
                if token.is_ascii_digit() {
                    tag = token.to_string();
                    continue;
                }
                let kind = token.to_ascii_uppercase();
                let (method, mut p) = match kind {
                    'S' | 'D' | 'K' => (
                        "requestWillBeSent",
                        json!({"request":{
                        "url":"https://example.test/repeated#fragment","headers":{"tag":"-"}}}),
                    ),
                    'Q' => ("requestWillBeSentExtraInfo", json!({"headers":{"tag":tag}})),
                    'X' => ("responseReceivedExtraInfo", json!({"headers":{"tag":tag}})),
                    'C' => ("requestServedFromCache", json!({})),
                    'R' | 'N' => (
                        "responseReceived",
                        json!({"hasExtraInfo":kind == 'R',
                        "response":{"status":200,"headers":{"tag":"-"}}}),
                    ),
                    'F' => ("loadingFinished", json!({"encodedDataLength":0})),
                    'E' => ("loadingFailed", json!({"errorText":"net::ERR_FAILED"})),
                    _ => unreachable!(),
                };
                if matches!(kind, 'D' | 'K') {
                    p["redirectHasExtraInfo"] = json!(kind == 'D');
                    p["redirectResponse"] =
                        json!({"status":302,"headers":{"tag":"-"},"fromDiskCache":kind == 'K'});
                }
                p["requestId"] = json!(if token.is_uppercase() { "a" } else { "b" });
                let seq = log.cursor();
                log.push(json!({"method":format!("Network.{method}"),"sessionId":"s","params":p}));
                if method == "requestWillBeSent" {
                    handles.push(log.network_at(seq).unwrap());
                } else if kind == 'R' {
                    assert!(log.network_at(seq).unwrap().navigation().is_some());
                }
            }
            assert_eq!(handles.len(), expected.len());
            for (handle, tags) in handles.iter().zip(expected) {
                assert_eq!(handle.url(), "https://example.test/repeated");
                let chain = handle.chain.lock().unwrap();
                let hop = &chain.hops[handle.index];
                let actual: String = (0..2)
                    .map(|channel| {
                        hop.raw(channel, false)
                            .map(|h| h.pairs[0].1.as_str())
                            .unwrap_or("-")
                    })
                    .collect();
                assert_eq!(actual, tags, "{events}");
                assert!(hop.terminal());
                if hop.response.is_none() {
                    assert!(hop.state == State::Failed);
                }
            }
            assert!(log.network.active.is_empty(), "{events}");
        }

        let mut store = NetworkStore::default();
        let session = |generation| {
            Arc::new(Owner {
                key: SessionKey {
                    id: "s".into(),
                    generation,
                },
                page: "s".into(),
                ..Default::default()
            })
        };
        let old = session(1);
        let new = session(2);
        let start =
            json!({"method":"Network.requestWillBeSent","params":{"requestId":"r","request":{}}});
        let end = json!({"method":"Network.loadingFinished","params":{"requestId":"r"}});
        let hop = store.apply(0, &start, &new, true).unwrap();
        assert!(store.apply(1, &end, &old, true).is_none());
        assert!(!hop.native(1, 0).completed);
        assert!(store.apply(2, &end, &new, true).unwrap().same(&hop));
        assert!(store.apply(3, &end, &new, true).is_none());

        // A parent may send evidence for a dedicated worker's fetch. A second
        // observer of the same service worker must not supply an extra pair.
        let mut log = crate::CdpEventLog::new();
        log.documents.register("page", "main");
        for (session, kind, target) in [
            ("worker", "worker", "w"),
            ("service", "service_worker", "sw"),
            ("duplicate", "service_worker", "sw"),
        ] {
            log.push(
                json!({"method":"Target.attachedToTarget","sessionId":"page",
                "params":{"sessionId":session,"targetInfo":{"type":kind,"targetId":target}}}),
            );
        }
        for session in ["worker", "service", "duplicate"] {
            let mut event = start.clone();
            event["sessionId"] = json!(session);
            log.push(event);
        }
        let fetch = log.network_at(3).unwrap();
        let service = log.network_at(4).unwrap();
        assert!(log.network_at(5).is_none());
        assert_eq!(
            fetch.event("page", 3, "request").unwrap()["frame_id"],
            "main"
        );
        assert!(service.event("page", 4, "request").is_none());
        for session in ["page", "service", "duplicate"] {
            for method in ["requestWillBeSentExtraInfo", "responseReceivedExtraInfo"] {
                log.push(
                    json!({"sessionId":session,"method":format!("Network.{method}"),
                    "params":{"requestId":"r","headers":{"tag":session}}}),
                );
            }
        }
        for session in ["worker", "service"] {
            log.push(
                json!({"sessionId":session,"method":"Network.responseReceived",
                "params":{"requestId":"r","hasExtraInfo":true,"response":{"status":200}}}),
            );
            let mut finished = end.clone();
            finished["sessionId"] = json!(session);
            log.push(finished);
        }
        for (handle, tag) in [(fetch, "page"), (service, "service")] {
            let record = handle.native(1, 0);
            assert!(record.completed);
            assert_eq!(record.request_headers[0].1, tag);
            assert_eq!(record.response_headers[0].1, tag);
        }

        // A paused route has raw request headers before the response. Its Q
        // still consumes a slot, even though the handler never waits for it.
        let mut store = NetworkStore::default();
        let pause = json!({"method":"Fetch.requestPaused","params":{
            "networkId":"r","request":{"headers":{"tag":" route \n other "},"postDataEntries":[{"bytes":"YQ=="},{"bytes":"Yg=="}]}}});
        store.apply(0, &pause, &new, true);
        let (_, mut joined) = store.join_route(1).unwrap();
        let hop = store.apply(1, &start, &new, true).unwrap();
        let pin = joined.try_recv().unwrap();
        assert!(pin.same(&hop));
        hop.route_plan(&Value::Null);
        assert!(store.handle(1).unwrap().same(&hop));
        assert_eq!(hop.native(0, 0).request_body.as_deref(), Some("ab"));
        assert_eq!(
            hop.chain.lock().unwrap().hops[0]
                .raw(0, false)
                .unwrap()
                .pairs[0]
                .1,
            "route"
        );
        assert_eq!(
            hop.chain.lock().unwrap().hops[0].headers(1).pairs[0].1,
            " route \n other "
        );
        let answer = json!({"method":"Network.responseReceived",
            "params":{"requestId":"r","hasExtraInfo":true,"response":{"status":65536,"statusText":"Unknown",
            "timing":{"receiveHeadersEnd":8},"headers":{"tag":"fallback"}}}});
        store.apply(2, &answer, &new, true);
        let wire = json!({"method":"Network.requestWillBeSentExtraInfo",
            "params":{"requestId":"r","headers":{"cookie":"a=1\nb=2","tag":"wire"}}});
        store.apply(3, &wire, &new, true);
        let mut raw = json!({});
        hop.chain.lock().unwrap().hops[0]
            .raw(0, false)
            .unwrap()
            .project_raw(&mut raw);
        assert_eq!(raw["all_headers"]["cookie"], "a=1; b=2");
        assert_eq!(raw["all_headers"]["tag"], "wire");
        let python = hop.event("s", 3, "response").unwrap();
        for key in ["headers", "post_data", "post_data_entries", "timing"] {
            assert!(python["request"].get(key).is_none());
            assert!(hop.navigation().unwrap()["request"].get(key).is_some());
        }
        store.apply(4, &end, &new, true);
        assert!(hop.chain.lock().unwrap().hops[0].raw(1, false).is_none());
        store.close(5, "s");
        assert_eq!(
            hop.chain.lock().unwrap().hops[0]
                .raw(1, false)
                .unwrap()
                .pairs[0]
                .1,
            "fallback"
        );

        drop(hop);
        store.release_page("s");
        assert!(pin.native(0, 0).completed);
        let second = store.apply(5, &start, &new, true).unwrap();
        let mut pause = pause;
        pause["params"]["requestId"] = json!("a");
        store.apply(6, &pause, &new, true);
        assert!(store.handle(7).unwrap().same(&second));
        assert!(!store.handle(1).unwrap().same(&second));
        let next = json!({"method":"Fetch.requestPaused","params":{"networkId":"r",
            "requestId":"b","redirectedRequestId":"a","request":{"postData":"next","headers":{"tag":"b"}}}});
        store.apply(7, &next, &new, true);
        assert_eq!(second.native(0, 0).request_body.as_deref(), Some("ab"));
        let mut redirect = start.clone();
        redirect["params"]["redirectResponse"] = json!({"status":302});
        let mut last = next.clone();
        last["params"]["requestId"] = json!("c");
        last["params"]["redirectedRequestId"] = json!("b");
        last["params"]["request"]["postData"] = json!("last");
        store.apply(8, &last, &new, true);
        let third = store.apply(9, &redirect, &new, true).unwrap();
        assert!(store.handle(8).unwrap().same(&third));
        assert_eq!(third.native(0, 0).request_body.as_deref(), Some("next"));
        assert!(store.handle(9).is_none());
        let fourth = store.apply(10, &redirect, &new, true).unwrap();
        assert!(store.handle(9).unwrap().same(&fourth));
        assert_eq!(fourth.native(0, 0).request_body.as_deref(), Some("last"));
        store.apply(
            11,
            &json!({"method":"Network.requestWillBeSentExtraInfo",
            "params":{"requestId":"r","headers":{"tag":"raw"}}}),
            &new,
            true,
        );
        store.apply(12, &answer, &new, true);
        assert_eq!(fourth.navigation().unwrap()["status"], 65536);
        assert_eq!(fourth.navigation().unwrap()["status_text"], "Unknown");
        assert_eq!(fourth.native(0, 0).request_headers[0].1, "raw");
        assert_eq!(
            store.abandon(13, &fourth).unwrap().kind,
            Some("requestfailed")
        );
        assert_eq!(fourth.timing(13)["responseEnd"], 8.0);
        assert!(store.apply(14, &end, &new, true).is_none());
        assert!(store.apply(15, &answer, &new, true).is_none());

        let mut store = NetworkStore::default();
        let huge = json!({"method":"Fetch.requestPaused","params":{"requestId":"early","networkId":"r",
            "request":{"postData":"x".repeat(EARLY_BYTES + 1)}}});
        store.apply(0, &huge, &new, true);
        let (_, mut joined) = store.join_route(1).unwrap();
        let started = store.apply(1, &start, &new, true).unwrap();
        let saved = joined.try_recv().unwrap();
        assert!(saved.same(&started));
        store.apply(2, &answer, &new, true);
        store.apply(3, &json!({"method":"Network.loadingFailed","params":{"requestId":"r","errorText":"broken"}}), &new, true);
        store.close(4, "s");
        assert_eq!(saved.failure(u64::MAX).as_deref(), Some("broken"));
        assert_eq!(saved.navigation().unwrap()["status"], 65536);
        assert_eq!(
            saved.chain.lock().unwrap().hops[0].sizes(true).unwrap()["requestBodySize"],
            EARLY_BYTES + 1
        );

        let mut store = NetworkStore::default();
        let waiting = store.apply(0, &start, &new, true).unwrap();
        for seq in 1..100 {
            store.apply(
                seq,
                &json!({"method":"Network.requestWillBeSentExtraInfo",
                "params":{"requestId":"r","headers":{"x":"value"}}}),
                &new,
                true,
            );
        }
        assert_eq!(waiting.chain.lock().unwrap().queued[0].len(), 32);

        let mut log = crate::CdpEventLog::new();
        log.documents.register("s", "main");
        let router = Arc::new(crate::interception::Router::default());
        router.register(crate::interception::Rule::all(1));
        log.network.routers.insert("s".into(), router);
        for (id, params) in [
            ("d", json!({"request":{"url":"data:,test"}})),
            (
                "i",
                json!({"request":{"url":"https://example.test/favicon.ico"}}),
            ),
            (
                "i",
                json!({"redirectResponse":{"status":302},"request":{"url":"https://example.test/icon"}}),
            ),
            (
                "p",
                json!({"request":{"method":"OPTIONS"},"initiator":{"type":"preflight"}}),
            ),
        ] {
            let seq = log.cursor();
            let mut params = params;
            params["requestId"] = json!(id);
            params["frameId"] = json!("main");
            log.push(json!({"sessionId":"s","method":"Network.requestWillBeSent","params":params}));
            assert!(log.network_at(seq).unwrap().kind.is_none());
        }
        let seq = log.cursor();
        log.push(json!({"sessionId":"s","method":"Network.responseReceived","params":{"requestId":"orphan","response":{"status":200}}}));
        assert!(log.network_at(seq).unwrap().kind.is_none());
        log.network.routers.clear();
        assert_eq!(log.network.handle(seq).unwrap().route_info().0, Some(true));
        log.push(json!({"sessionId":"s","method":"Network.requestWillBeSent","params":{"requestId":"frameless","request":{"method":"OPTIONS"}}}));
        assert!(log.documents.page("s").unwrap().history.is_empty());
        let ordinary = json!({"method":"Network.requestWillBeSent","params":{"requestId":"options",
            "frameId":"main","request":{"method":"OPTIONS","headers":{"Access-Control-Request-Method":"GET"}}}});
        let mut store = NetworkStore::default();
        let router = Arc::new(crate::interception::Router::default());
        router.register(crate::interception::Rule::all(1));
        store.routers.insert(new.page.to_string(), router);
        let options = store.apply(1, &ordinary, &new, true).unwrap();
        assert_eq!(options.route_info().0, None);
        assert_eq!(options.kind, Some("request"));

        let mut log = crate::CdpEventLog::new();
        log.documents.register("s", "main");
        let mut large = start.clone();
        large["sessionId"] = json!("s");
        large["params"]["frameId"] = json!("main");
        large["params"]["request"]["postData"] = json!("x".repeat(1 << 20));
        for n in 0..10 {
            large["params"]["requestId"] = json!(n.to_string());
            log.push(large.clone());
            log.push(json!({"sessionId":"s","method":"Network.loadingFinished","params":{"requestId":n.to_string()}}));
            assert!(
                log.retained_bytes + log.network.retained_bytes <= crate::CDP_EVENT_LOG_MAX_BYTES
            );
        }
        assert!(log.network.handle(1).is_some());
        let pin = log.network.handle(19).unwrap();
        log.documents.register("other", "other-main");
        let seq = log.cursor();
        log.push(json!({"sessionId":"other","method":"Page.loadEventFired","params":{}}));
        large["params"]["requestId"] = json!("large");
        large["params"]["request"]["postData"] = Value::Null;
        let mut probe = NetworkStore::default();
        probe.apply(0, &large, &new, true);
        let room = crate::CDP_EVENT_LOG_MAX_BYTES - probe.retained_bytes;
        large["params"]["request"]["postData"] = json!("x".repeat(room - 1));
        log.push(large.clone());
        assert!(log.oldest_seq() <= seq);
        let live = log.network_at(seq + 1).unwrap();
        log.push(json!({"sessionId":"s","method":"Network.responseReceived","params":{"requestId":"large","response":{"status":200}}}));
        log.push(json!({"sessionId":"s","method":"Network.loadingFinished","params":{"requestId":"large"}}));
        assert!(log.oldest_seq() <= seq);
        assert_eq!(log.network_at(seq + 1).unwrap().kind, Some("request"));
        assert_eq!(
            log.network_at(seq + 3).unwrap().kind,
            Some("requestfinished")
        );
        for n in 0..100 {
            log.push(
                json!({"sessionId":"s","method":"Network.requestWillBeSent","params":{
                "frameId":"main","requestId":format!("small-{n}"),"request":{}}}),
            );
        }
        assert_eq!(log.network_at(seq + 2).unwrap().kind, Some("response"));
        drop(live);
        assert!(log.network_at(seq + 2).is_none());

        large["params"]["request"]["postData"] =
            json!("x".repeat(crate::CDP_EVENT_LOG_MAX_BYTES + 1));
        log.push(large);
        log.push(json!({"sessionId":"s","method":"Network.loadingFinished","params":{"requestId":"large"}}));
        assert!(!log.network.retained.contains_key(&log.cursor()));
        for _ in 0..crate::CDP_EVENT_LOG_LIMIT {
            log.push(json!({"sessionId":"other","method":"Page.loadEventFired"}));
        }
        log.network.release_page("s");
        assert_eq!(log.network.retained_bytes, 0);
        assert!(pin.native(0, 0).completed);
        for poisoned in [true, false] {
            let mut store = NetworkStore::default();
            let open = store.apply(0, &start, &new, true).unwrap();
            if poisoned {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _chain = open.chain.lock().unwrap();
                    panic!("simulate a failure while updating the request");
                }));
                assert!(result.is_err());
            }
            store.close(1, "s");
            assert!(crate::lock_unpoisoned(&open.chain).hops[0].terminal());
            assert_eq!(store.retained_bytes, 0);
        }

        for (resource, kind) in [("Fetch", "requestfinished"), ("Document", "requestfailed")] {
            let mut start = start.clone();
            start["params"]["type"] = json!(resource);
            start["params"]["loaderId"] = json!("r");
            let mut store = NetworkStore::default();
            let hop = store.apply(0, &start, &new, true).unwrap();
            store.apply(1, &json!({"method":"Network.responseReceived","params":{"requestId":"r","response":{"status":204}}}), &new, true);
            let fail = json!({"method":"Network.loadingFailed","params":{"requestId":"r","errorText":"","blockedReason":"blocked"}});
            assert_eq!(store.apply(2, &fail, &new, true).unwrap().kind, Some(kind));
            assert_eq!(
                hop.native(0, 0).failure.as_deref(),
                (resource == "Document").then_some("blocked")
            );
        }
    }

    #[test]
    fn replay_transfer_sizes_and_clocks() {
        // The request fixtures share 474 UTF-16 units of fields. Add the
        // validator on revalidation and pseudo-headers on HTTP/2.
        for (case, path, request, headers, body, total) in [
            ("plain", "/plain", 495, 111, 2400, 2511),
            ("gzip", "/gzip", 494, 133, 52, 185),
            ("chunked", "/chunk", 495, 117, 23, 140),
            ("empty", "/empty", 495, 108, 0, 108),
            ("404", "/404", 493, 118, 2400, 2518),
            ("head", "/head", 495, 111, 0, 111),
            ("revalidate", "/etag", 518, 114, 0, 114),
            ("repeat", "/repeat", 496, 131, 2400, 2531),
            ("redirect", "/redirect", 498, 147, 2400, 2547),
            ("memory", "/css", 58, 123, -123, 0),
            ("h2", "/plain", 541, 0, 2434, 2434),
            ("short", "/short", 495, 111, 2400, 2511),
        ] {
            let mut log = crate::CdpEventLog::new();
            log.documents.register("s", "main");
            let emit = |log: &mut crate::CdpEventLog, method: &str, mut p: Value| {
                p["requestId"] = json!("r");
                log.push(json!({"sessionId":"s","method":format!("Network.{method}"),"params":p}));
            };
            let url = format!("https://example.test{path}?omit=true#fragment");
            emit(
                &mut log,
                "requestWillBeSent",
                json!({
                    "timestamp":10.0,"wallTime":100.0,
                    "request":{"method":if case == "head" {"HEAD"} else {"GET"},
                        "url":url,"headers":{"Accept":"a".repeat(29)}}
                }),
            );
            let first = log.network_at(0).unwrap();
            if case == "memory" {
                emit(&mut log, "requestServedFromCache", json!({}));
            } else {
                let mut fields = json!({"X-Test":"x".repeat(464)});
                if case == "revalidate" {
                    fields["If-None-Match"] = json!("abcdefg");
                }
                if case == "h2" {
                    fields[":method"] = json!("GET");
                    fields[":authority"] = json!("example.test:12345");
                }
                emit(
                    &mut log,
                    "requestWillBeSentExtraInfo",
                    json!({"headers":fields}),
                );
            }
            let response = json!({
                "status":match case { "404" => 404, "redirect" => 302, _ => 200 },
                "statusText":"OK","encodedDataLength":138,
                "headers":{"Content-Length":"15","X-Test":"x".repeat(74)},
                "timing":{"requestTime":10.25,"dnsStart":1,"dnsEnd":2,"connectStart":3,
                    "sslStart":4,"connectEnd":5,"sendStart":6,"receiveHeadersStart":7,"receiveHeadersEnd":8}
            });
            if case == "redirect" {
                emit(
                    &mut log,
                    "requestWillBeSent",
                    json!({"timestamp":10.1234567,
                    "redirectResponse":response,"redirectHasExtraInfo":true,
                    "request":{"url":"https://example.test/end"}}),
                );
            } else {
                emit(
                    &mut log,
                    "responseReceived",
                    json!({"hasExtraInfo":true,"response":response}),
                );
                assert!(first.chain.lock().unwrap().hops[0].sizes(false).is_none());
                let end = if case == "short" {
                    "loadingFailed"
                } else {
                    "loadingFinished"
                };
                emit(
                    &mut log,
                    end,
                    json!({"timestamp":10.1234567,"encodedDataLength":total}),
                );
            }
            if case != "memory" {
                assert!(first.chain.lock().unwrap().hops[0].sizes(false).is_none());
                let mut extra = json!({"headers":{"Content-Length":"2400","X-Repeat":"a\nb"},
                    "statusCode":if case == "revalidate" {304} else {200}});
                if case != "h2" {
                    extra["headersText"] = json!(format!("😀{}", "h".repeat(headers - 2)));
                }
                emit(&mut log, "responseReceivedExtraInfo", extra);
            }
            let initial = first.timing(0);
            assert_eq!(initial["startTime"], 0.0);
            assert_eq!(initial["responseEnd"], -1.0);
            let timing = first.timing(u64::MAX);
            let end = timing["responseEnd"].as_f64().unwrap();
            if case == "redirect" {
                assert!((end - 123.4567).abs() < 0.000001);
            } else {
                assert_eq!(end, 123.456);
            }
            if case == "memory" {
                assert_eq!(timing["startTime"], 100000.0);
                assert_eq!(timing["responseStart"], end);
                assert_eq!(timing["requestStart"], end);
            } else {
                assert_eq!(timing["startTime"], 100250.0);
                assert_eq!(timing["requestStart"], 6.0);
                assert_eq!(timing["responseStart"], 8.0);
            }
            let chain = first.chain.lock().unwrap();
            let hop = &chain.hops[0];
            assert_eq!(
                hop.sizes(false).unwrap(),
                json!({
                    "requestHeadersSize":request,"requestBodySize":0,
                    "responseHeadersSize":headers,"responseBodySize":body,"transferSize":total,
                }),
                "{case}"
            );
            if case == "revalidate" {
                assert_eq!(hop.response.as_ref().unwrap().status, Some(200));
                assert!(hop.extra[1].is_some());
            }
        }
    }
}
