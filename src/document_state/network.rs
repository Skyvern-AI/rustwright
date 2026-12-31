use super::{string, Handle, NavigationKind::Failed, PageDocuments, Request, Session, SessionKey};
use serde_json::Value;
use std::sync::Arc;
use tokio::time::Instant;

// A frame and its watches share this generation even when another frame
// uses the same wire ID, or a later restore reuses the loader.
#[derive(Default)]
pub(super) struct Document {
    pub(super) loader: String,
    hop: std::sync::Mutex<Option<Handle>>,
}

impl Document {
    pub(super) fn new(loader: &str) -> Arc<Self> {
        Arc::new(Self {
            loader: loader.into(),
            ..Default::default()
        })
    }

    pub(super) fn selected(&self) -> Option<Handle> {
        self.hop.lock().unwrap().clone()
    }
}

impl PageDocuments {
    pub(super) fn transfer(&mut self, frame: &str, session: &SessionKey) {
        self.frames.get_mut(frame).unwrap().pending_source_ended = false;
        for key in &self.frames[frame].requests {
            let request = self.requests.get_mut(key).unwrap();
            if request.navigation.is_some() {
                request.hop.transfer(session);
                request.session = session.id.to_string();
            }
        }
    }

    pub(super) fn finish(&mut self, key: &u64, now: Instant) {
        let Some(req) = self.requests.remove(key) else {
            return;
        };
        let Some(f) = self.frames.get_mut(&req.frame) else {
            return;
        };
        f.requests.remove(key);
        if req.counted {
            f.busy -= 1;
            if f.busy == 0 {
                self.start_idle(&req.frame, now);
            }
        }
    }

    fn start_request(
        &mut self,
        p: &Value,
        key: &str,
        seq: u64,
        hop: &Handle,
        source: &Session,
        session: &str,
        now: Instant,
    ) {
        let id = if source.worker {
            source.root.as_str()
        } else {
            string(p, "frameId")
        };
        let Some(f) = self.frames.get(id) else {
            return;
        };
        let nav = !source.worker && p["type"] == "Document" && p["loaderId"] == key;
        let loader = string(p, "loaderId");
        if !source.worker
            && (f.owner != session || (!nav && !loader.is_empty() && loader != f.current.loader))
        {
            return;
        }
        let url = string(&p["request"], "url");
        if url.starts_with("data:") {
            return;
        }
        self.advance(now);
        let previous = hop.previous.and_then(|old| {
            self.frames.get_mut(id).unwrap().requests.remove(&old);
            self.requests.remove(&old)
        });
        let excluded = hop.kind.is_none()
            || matches!(string(p, "type"), "EventSource" | "Preflight")
            || p["initiator"]["type"] == "preflight"
            || previous.as_ref().is_some_and(|r| r.excluded);
        let was_busy = previous.as_ref().is_some_and(|r| r.counted);
        let counted = !excluded && (previous.is_none() || was_busy);
        let f = self.frames.get_mut(id).unwrap();
        let navigation = nav.then(|| {
            let doc = if let Some(previous) = previous.and_then(|r| r.navigation) {
                previous
            } else if f.fired[0] && f.current.loader == key && f.current.selected().is_none() {
                if !url.is_empty() && f.url.get().is_none() {
                    f.set_url(url.into());
                }
                f.current.clone()
            } else {
                let doc = Document::new(key);
                f.pending_since = if id == self.main_frame && self.requested && f.pending.is_none()
                {
                    self.requested_at
                } else {
                    seq
                };
                f.committing = f.pending.replace(doc.clone());
                f.pending_source_ended = false;
                doc
            };
            *doc.hop.lock().unwrap() = Some(hop.clone());
            doc
        });
        self.requests.insert(
            hop.id,
            Request {
                hop: hop.clone(),
                navigation,
                frame: id.into(),
                session: session.into(),
                excluded,
                counted,
            },
        );
        f.requests.insert(hop.id);
        if !was_busy && counted {
            f.busy += 1;
            self.stop_idle(id);
        } else if was_busy && !counted {
            f.busy -= 1;
            self.start_idle(id, now);
        }
    }

    pub(super) fn network(
        &mut self,
        seq: u64,
        method: &str,
        event: &Value,
        source: &Session,
        now: Instant,
        hop: Handle,
    ) {
        let p = &event["params"];
        let key = string(p, "requestId");
        let session = string(event, "sessionId");
        if key.is_empty() {
            return;
        }
        if method == "Network.requestWillBeSent" {
            self.start_request(p, key, seq, &hop, source, session, now);
            return;
        }
        if !matches!(method, "Network.loadingFinished" | "Network.loadingFailed") {
            return;
        }
        let Some(request) = self.requests.get(&hop.id) else {
            return;
        };
        let failed = request.navigation.as_ref().and_then(|doc| {
            let pending = self.frames.get(&request.frame)?.pending.as_ref()?;
            (method == "Network.loadingFailed" && Arc::ptr_eq(doc, pending))
                .then(|| request.frame.clone())
        });
        self.advance(now);
        self.finish(&hop.id, now);
        if let Some(id) = failed {
            if id == self.main_frame {
                self.requested = false;
            }
            self.publish(
                &id,
                Failed {
                    loader: key.into(),
                    url: hop.url(),
                    message: hop.navigation_failure(),
                },
                seq,
            );
            self.frames.get_mut(&id).unwrap().pending = None;
        }
    }
}
