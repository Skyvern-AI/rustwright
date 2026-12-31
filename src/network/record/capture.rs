use super::*;
use crate::har::{entry::Request, Body};
use crate::recording::files::Sealed;
use crate::CdpClient;
use tokio::sync::watch;

impl CdpClient {
    pub(crate) fn record_decision(&self, har: Option<(u64, String)>, params: &Value) {
        let Some((alias, action)) = har else { return };
        let mut log = self.event_log.lock().unwrap();
        let store = &mut log.network;
        if store.har.is_empty() {
            return;
        }
        let set = |pause: &mut Pause| {
            let mut decision = params.clone();
            decision["action"] = json!(action);
            pause.decision = Some(Box::new(decision));
        };
        if let Some(handle) = store.handle(alias) {
            let mut chain = handle.chain.lock().unwrap();
            if let Some(pause) = chain.hops[handle.index]
                .pause
                .as_mut()
                .filter(|p| p.alias == alias)
            {
                set(pause);
            }
        } else if let Some(Early {
            input: Input::Pause(p),
            ..
        }) = store.early.get_mut(&alias)
        {
            set(p);
        }
    }
}

impl Handle {
    pub(crate) fn capture(&self) -> Option<Arc<Body>> {
        self.chain.lock().unwrap().hops[self.index].capture.clone()
    }

    // The chain owns the notification. Stop releases open requests immediately.
    pub(crate) async fn ready(&self, mut stop: watch::Receiver<u64>, headers: bool) {
        loop {
            let (changed, deadline) = {
                let mut chain = self.chain.lock().unwrap();
                let hop = &chain.hops[self.index];
                if *stop.borrow() != u64::MAX
                    || hop.terminal()
                        && (!headers || !hop.promised || hop.extra.iter().all(Option::is_some))
                {
                    return;
                }
                let deadline = hop.deadline;
                let changed = chain.changed.get_or_insert_with(Default::default);
                (changed.clone().notified_owned(), deadline)
            };
            tokio::select! {
                _ = changed => {},
                _ = stop.changed() => return,
                _ = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => return,
            }
        }
    }

    pub(crate) async fn recorded_body(
        &self,
        client: &Arc<CdpClient>,
        stop: watch::Receiver<u64>,
    ) -> RwResult<Option<Sealed>> {
        self.ready(stop.clone(), false).await;
        let (body, session, wire) = {
            let chain = self.chain.lock().unwrap();
            let h = &chain.hops[self.index];
            let Some(body) = h.capture.clone() else {
                return Ok(None);
            };
            if h.state != State::Finished
                || h.response.is_none()
                || self.index + 1 < chain.hops.len()
                || h.terminal_seq.is_none_or(|s| s >= *stop.borrow())
            {
                return Ok(None);
            }
            (body, chain.session.id.clone(), chain.wire.clone())
        };
        body.read(client, session, wire).await
    }

    pub(crate) fn har_request(&self, cutoff: u64) -> Request {
        let chain = self.chain.lock().unwrap();
        let h = &chain.hops[self.index];
        let r = h.response.as_ref().filter(|r| r.timing.revision < cutoff);
        let done = h.terminal_seq.is_some_and(|s| s < cutoff);
        let decision = h
            .pause
            .as_ref()
            .and_then(|p| p.decision.as_deref())
            .unwrap_or(&Value::Null);
        let request = h.raw(0, true).unwrap();
        let post = decision["postData"]
            .as_str()
            .and_then(|s| STANDARD.decode(s).ok())
            .or_else(|| h.post(u64::MAX).map(<[u8]>::to_vec));
        Request {
            url: text(&decision["url"]).unwrap_or_else(|| h.head.url.clone()),
            method: text(&decision["method"]).unwrap_or_else(|| h.head.method.clone()),
            resource: h.head.resource.to_ascii_lowercase(),
            frame: h.frame.clone(),
            service: chain
                .origin
                .service_worker
                .as_ref()
                .map(|(id, _)| id.to_string()),
            wall: h.wall_time,
            timestamp: h.timestamp,
            elapsed: h
                .capture
                .as_ref()
                .map_or(0.0, |body| body.start.elapsed().as_secs_f64() * 1000.0),
            action: text(&decision["action"]),
            headers: if let Some(fields) = decision["headers"].as_array() {
                fields
                    .iter()
                    .filter_map(|v| Some((text(&v["name"])?, text(&v["value"])?)))
                    .collect()
            } else {
                request.pairs.clone()
            },
            post,
            response: r
                .map(|_| h.raw(1, true).unwrap().pairs.clone())
                .unwrap_or_default(),
            status: r.and_then(|r| r.status).unwrap_or(-1),
            phrase: r.and_then(|r| r.status_text.clone()).unwrap_or_default(),
            protocol: r.and_then(|r| r.protocol.clone()).unwrap_or_default(),
            ip: r.and_then(|r| r.remote_ip.clone()),
            port: r.and_then(|r| r.port),
            security: r
                .and_then(|r| r.security.as_deref().cloned())
                .unwrap_or_default(),
            redirect: chain
                .hops
                .get(self.index + 1)
                .filter(|next| next.id <= cutoff)
                .map(|next| next.head.url.clone())
                .unwrap_or_default(),
            failure: h.failure.clone().filter(|_| done),
            sizes: if done && h.state == State::Finished {
                h.sizes(true)
            } else {
                None
            },
            timing: Timing::snapshot(r.map(|r| &r.timing), cutoff, done),
        }
    }
}
