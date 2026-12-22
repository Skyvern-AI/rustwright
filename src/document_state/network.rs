use super::{string, NavigationKind::Failed, PageDocuments, Request, Session};
use crate::{apply_response_extra_info, navigation_response_from_event, request_from_event};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;
use tokio::time::Instant;

const MAX_EARLY_HEADERS: usize = 256;

#[derive(Default)]
pub(super) struct Document {
    pub(super) frame: String,
    pub(super) session: String,
    pub(super) source_ended: bool,
    request: Option<Value>,
    pub(super) response: Option<Arc<Value>>,
    pub(super) finished: bool,
    headers: VecDeque<Value>,
    skip_headers: usize,
    cached: bool,
    awaiting_headers: bool,
}

impl Document {
    pub(super) fn url(&self) -> Option<&str> {
        self.request.as_ref()?.get("url")?.as_str()
    }

    fn event(&mut self, method: &str, event: &Value) {
        let p = &event["params"];
        match method {
            "Network.requestWillBeSent" => {
                if !p["redirectResponse"].is_null()
                    && p["redirectHasExtraInfo"] == true
                    && !self.cached
                {
                    if self.request.is_some() {
                        self.skip_headers += 1;
                    } else {
                        // An unseen redirect has no response slot of its own.
                        self.headers.pop_front();
                    }
                }
                self.cached = false;
                self.request = request_from_event(event, self.request.take());
            }
            "Network.requestServedFromCache" => {
                self.cached = true;
                self.awaiting_headers = false;
            }
            "Network.responseReceivedExtraInfo" => {
                if self.headers.len() < MAX_EARLY_HEADERS
                    && (self.awaiting_headers || self.response.is_none())
                {
                    self.headers.push_back(p.clone());
                }
            }
            "Network.responseReceived" => {
                let Some(mut response) = navigation_response_from_event(
                    event,
                    None, // The main frame can change its id after the request started.
                    p["requestId"].as_str(),
                    self.request.clone(),
                    None,
                    None,
                ) else {
                    return;
                };
                if p["hasExtraInfo"] == true
                    && !self.cached
                    && p["response"]["fromDiskCache"] != true
                {
                    self.awaiting_headers = true;
                    response["pending_headers"] = Value::Bool(true);
                }
                self.response = Some(Arc::new(response));
            }
            "Network.loadingFinished" | "Network.loadingFailed" => self.finished = true,
            _ => {}
        }
        // Only hops advertising extra info consume slots on the second CDP channel.
        while self.skip_headers > 0 && self.headers.pop_front().is_some() {
            self.skip_headers -= 1;
        }
        if self.awaiting_headers {
            if let (Some(response), Some(extra)) = (&mut self.response, self.headers.pop_front()) {
                let response = Arc::make_mut(response);
                apply_response_extra_info(response, &extra);
                response.as_object_mut().unwrap().remove("pending_headers");
                self.awaiting_headers = false;
            }
        }
        if self.response.is_some() && !self.awaiting_headers {
            self.headers.clear();
        }
    }
}

impl PageDocuments {
    pub fn response_headers(&self, key: &str) -> Option<Option<Arc<Value>>> {
        let doc = self.records.get(key)?;
        Some(if doc.awaiting_headers {
            None
        } else {
            doc.response.clone()
        })
    }

    pub(super) fn finish(&mut self, key: &str, now: Instant) {
        let Some(req) = self.requests.remove(key) else {
            return;
        };
        let Some(f) = self.frames.get_mut(&req.frame) else {
            return;
        };
        f.requests.remove(key);
        if !req.excluded {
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
        source: &Session,
        session: &str,
        now: Instant,
    ) -> bool {
        let id = if source.worker {
            source.root.as_str()
        } else {
            string(p, "frameId")
        };
        let Some(f) = self.frames.get(id) else {
            return false;
        };
        let nav = !source.worker && p["type"] == "Document" && p["loaderId"] == key;
        let loader = string(p, "loaderId");
        if !source.worker
            && !self.requests.contains_key(key)
            && (f.owner != session || (!nav && !loader.is_empty() && loader != f.loader.as_ref()))
        {
            return false;
        }
        let url = string(&p["request"], "url");
        if url.starts_with("data:") {
            return false;
        }
        self.advance(now);
        let excluded = matches!(string(p, "type"), "EventSource" | "Preflight")
            || p["initiator"]["type"] == "preflight"
            || url.ends_with("/favicon.ico");
        if let Some(r) = self.requests.get_mut(key) {
            if r.session != session || r.frame != id {
                return false;
            }
            if excluded && !r.excluded {
                r.excluded = true;
                self.frames.get_mut(id).unwrap().busy -= 1;
                self.start_idle(id, now);
            }
        } else {
            self.requests.insert(
                key.into(),
                Request {
                    frame: id.into(),
                    session: session.into(),
                    excluded,
                },
            );
            let doc = self.frames.get_mut(id).unwrap();
            doc.requests.insert(key.into());
            if !excluded {
                doc.busy += 1;
                self.stop_idle(id);
            }
        }
        if !nav {
            return false;
        }
        if !self.records.contains_key(key) {
            let f = self.frames.get_mut(id).unwrap();
            let loader = if f.fired[0] && f.loader.as_ref() == key {
                if !url.is_empty() && f.url.get().is_none() {
                    f.set_url(url.into());
                }
                f.loader.clone()
            } else {
                let loader: Arc<str> = key.into();
                let old = f.pending.replace(loader.clone());
                self.release(old);
                loader
            };
            let mut doc = Document {
                frame: id.into(),
                session: session.into(),
                ..Default::default()
            };
            self.early.retain(|(s, k, extra)| {
                if s == session && k == key {
                    doc.headers.push_back(extra.clone());
                    return false;
                }
                true
            });
            self.records.insert(loader, doc);
        }
        true
    }

    pub(super) fn network(
        &mut self,
        seq: u64,
        method: &str,
        event: &Value,
        source: &Session,
        now: Instant,
    ) {
        let p = &event["params"];
        let key = string(p, "requestId");
        let session = string(event, "sessionId");
        if key.is_empty() {
            return;
        }
        if method == "Network.requestWillBeSent"
            && !self.start_request(p, key, source, session, now)
        {
            return;
        }
        let terminal = matches!(method, "Network.loadingFinished" | "Network.loadingFailed");
        if terminal {
            if let Some(r) = self.requests.get(key) {
                if r.session != session && self.frames[&r.frame].owner != session {
                    return;
                }
                self.advance(now);
                self.finish(key, now);
            }
        }
        let Some(record) = self.records.get_mut(key) else {
            if method == "Network.responseReceivedExtraInfo" && !self.requests.contains_key(key) {
                if self.early.len() >= MAX_EARLY_HEADERS {
                    self.early.pop_front();
                }
                self.early
                    .push_back((session.into(), key.into(), p.clone()));
            }
            return;
        };
        let Some(frame) = self.frames.get_mut(&record.frame) else {
            return;
        };
        if record.session != session && !(terminal && frame.owner == session) {
            return;
        }
        record.event(method, event);
        if method == "Network.loadingFailed" && frame.pending.as_deref() == Some(key) {
            let message = p["errorText"]
                .as_str()
                .filter(|text| !text.is_empty())
                .or_else(|| p["blockedReason"].as_str())
                .unwrap_or("net::ERR_FAILED")
                .to_owned();
            let url = record.url().unwrap_or_default().to_owned();
            if record.frame == self.main_frame {
                self.requested = false;
            }
            let id = record.frame.clone();
            let old = frame.pending.take();
            self.publish(
                &id,
                Failed {
                    loader: key.into(),
                    url,
                    message,
                },
                seq,
            );
            self.release(old);
        }
        self.changed.notify_waiters();
    }
}
