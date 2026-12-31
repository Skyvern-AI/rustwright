use super::{Document, FrameDocument, LoadState, PageDocuments, RwError, RwResult};
use crate::network::record::Handle;
use std::sync::Arc;
use tokio::time::Instant;

pub(super) const WATCH_LIMIT: usize = 10_000;

pub(crate) struct Watch {
    pub(super) frame: String,
    all_frames: bool,
    pub(super) progress: Option<crate::navigation::SharedProgress>,
    // Entry zero is the document at registration. Later entries are events.
    pub events: Vec<Arc<Navigation>>,
    pub(crate) detached: Option<[u64; 4]>,
    overflow: bool,
    pub(super) crashed: bool,
}

pub(crate) struct Navigation {
    pub kind: NavigationKind,
    pub frame: String,
    pub url: Arc<std::sync::OnceLock<String>>,
    pub parent: Option<String>,
    pub name: String,
    document: Arc<Document>,
    pub sequence: u64,
    counts: [u64; 4],
    fired: [bool; 4],
}

pub(crate) enum NavigationKind {
    Initial,
    NewDocument,
    SameDocument,
    Opened,
    Failed {
        loader: String,
        message: String,
        url: String,
    },
}
use NavigationKind::*;

fn detached() -> RwError {
    RwError::FrameDetached
}

impl Navigation {
    pub fn loader(&self) -> &str {
        &self.document.loader
    }
}

impl FrameDocument {
    fn snapshot(&self, id: &str, kind: NavigationKind, sequence: u64) -> Navigation {
        let document = match &kind {
            Failed { loader, .. } => self.pending.as_ref().filter(|d| d.loader == *loader),
            _ => None,
        }
        .unwrap_or(&self.current)
        .clone();
        Navigation {
            kind,
            sequence,
            frame: id.into(),
            url: self.url.clone(),
            parent: self.parent.clone(),
            name: self.name.clone(),
            document,
            counts: self.counts,
            fired: if self.takeover {
                [false; 4]
            } else {
                self.fired
            },
        }
    }
}

impl PageDocuments {
    pub fn watch(&mut self, frame: Option<&str>, all_frames: bool) -> RwResult<u64> {
        self.advance(Instant::now());
        let id = frame.unwrap_or(&self.main_frame);
        let doc = self.frames.get(id).ok_or_else(detached)?;
        self.next_watch += 1;
        self.watches.insert(
            self.next_watch,
            Watch {
                frame: id.into(),
                all_frames,
                progress: None,
                events: vec![Arc::new(doc.snapshot(id, Initial, doc.changed_at))],
                detached: None,
                overflow: false,
                crashed: false,
            },
        );
        Ok(self.next_watch)
    }

    pub fn log_states(&mut self, key: u64, progress: &crate::navigation::SharedProgress) {
        let watch = self.watches.get_mut(&key).unwrap();
        progress.lock().unwrap().initial = watch.events[0].fired;
        watch.progress = Some(progress.clone());
    }

    pub fn unwatch(&mut self, key: u64) {
        self.watches.remove(&key);
    }

    pub fn goto_error(
        &self,
        key: u64,
        cursor: u64,
        loader: Option<&str>,
        url: &str,
    ) -> RwResult<Option<Handle>> {
        let watch = self.get(key)?;
        let frame = self.frames.get(&watch.frame).ok_or_else(detached)?;
        Ok(frame
            .pending
            .iter()
            .chain(&frame.committing)
            .chain([&frame.current])
            .chain(
                watch
                    .events
                    .iter()
                    .rev()
                    .filter(|n| n.sequence >= cursor)
                    .map(|n| &n.document),
            )
            .filter(|doc| loader.is_none_or(|id| id == doc.loader))
            .filter_map(|doc| doc.selected())
            .find(|h| h.id > cursor && (loader.is_some() || h.url() == url) && h.http_error()))
    }

    pub fn get(&self, key: u64) -> RwResult<&Watch> {
        let watch = self.watches.get(&key).ok_or_else(detached)?;
        if watch.crashed {
            return Err(RwError::PageCrashed);
        }
        if watch.overflow {
            return Err(RwError::Message(
                "Navigation watch exceeded 10000 navigations".into(),
            ));
        }
        Ok(watch)
    }

    pub(super) fn publish(&mut self, id: &str, kind: NavigationKind, seq: u64) {
        let mut nav = None;
        let mut kind = Some(kind);
        for w in self.watches.values_mut() {
            if w.detached.is_some() || (!w.all_frames && w.frame != id) {
                continue;
            }
            if w.events.len() > WATCH_LIMIT {
                w.overflow = true;
                continue;
            }
            let event = nav.get_or_insert_with(|| {
                Arc::new(self.frames[id].snapshot(id, kind.take().unwrap(), seq))
            });
            w.events.push(Arc::clone(event));
        }
        if !self.defer_network_wake {
            self.changed.notify_waiters();
        }
    }

    pub fn waiting_for_url(&self, nav: &Navigation) -> bool {
        matches!(nav.kind, NewDocument)
            && nav.url.get().is_none()
            && self
                .frames
                .get(&nav.frame)
                .is_some_and(|f| Arc::ptr_eq(&nav.url, &f.url))
    }

    pub fn next(&self, key: u64, index: usize) -> RwResult<Option<&Navigation>> {
        let w = self.get(key)?;
        match w.events.get(index) {
            Some(n) => Ok(Some(n)),
            None if w.detached.is_some() => Err(detached()),
            None => Ok(None),
        }
    }

    pub fn outcome(
        &self,
        key: u64,
        index: usize,
        state: LoadState,
        response: bool,
    ) -> RwResult<Option<Option<Handle>>> {
        let watch = self.get(key)?;
        let nav = &watch.events[index];
        let i = state as usize;
        let reached = nav.fired[i]
            || match watch.detached {
                Some(counts) => counts[i] > nav.counts[i],
                None => {
                    let frame = &self.frames[&watch.frame];
                    (!frame.takeover && frame.fired[i]) || frame.counts[i] > nav.counts[i]
                }
            };
        if reached {
            if !response || !matches!(nav.kind, NewDocument) {
                return Ok(Some(None));
            }
            if let Some(hop) = nav.document.selected() {
                match hop.has_response() {
                    Some(true) => return Ok(Some(Some(hop))),
                    Some(false) if watch.detached.is_none() => return Ok(Some(None)),
                    _ => {}
                }
            } else {
                return Ok(Some(None));
            }
        }
        if watch.detached.is_some() {
            Err(detached())
        } else {
            Ok(None)
        }
    }
}
