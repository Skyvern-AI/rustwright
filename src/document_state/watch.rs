use super::{FrameDocument, LoadState, PageDocuments, RwError, RwResult};
use serde_json::Value;
use std::sync::Arc;
use tokio::time::Instant;

pub(super) const WATCH_LIMIT: usize = 10_000;

pub(crate) struct Watch {
    pub(super) frame: String,
    all_frames: bool,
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
    pub loader: Arc<str>,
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
    RwError::Message("Frame was detached".into())
}

impl FrameDocument {
    fn snapshot(&self, id: &str, kind: NavigationKind, sequence: u64) -> Navigation {
        Navigation {
            kind,
            sequence,
            frame: id.into(),
            url: self.url.clone(),
            parent: self.parent.clone(),
            name: self.name.clone(),
            loader: self.loader.clone(),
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
                events: vec![Arc::new(doc.snapshot(id, Initial, doc.changed_at))],
                detached: None,
                overflow: false,
                crashed: false,
            },
        );
        Ok(self.next_watch)
    }

    pub fn unwatch(&mut self, key: u64) {
        if let Some(watch) = self.watches.remove(&key) {
            for event in watch.events {
                // The last watch holding an event releases its document.
                if let Ok(nav) = Arc::try_unwrap(event) {
                    self.release(Some(nav.loader));
                }
            }
        }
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
        self.changed.notify_waiters();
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
    ) -> RwResult<Option<Option<Arc<Value>>>> {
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
            let Some(doc) = self.record(&nav.loader) else {
                return Ok(Some(None));
            };
            if let Some(value) = &doc.response {
                return Ok(Some(Some(value.clone())));
            } else if doc.finished {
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
