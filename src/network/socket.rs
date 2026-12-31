use super::headers::HeaderList;
use super::record::{Owner, SessionKey};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct Sockets(HashMap<(SessionKey, String), SocketRecord>);

struct SocketRecord {
    id: u64,
    origin: f64,
}

pub(crate) enum Update {
    Created(String, String, String),
    Request(HeaderList, Option<f64>, f64),
    Response(HeaderList, i64, String),
    Frame(bool, f64, u64, String),
    Error(String),
    Closed,
}

impl Sockets {
    pub(crate) fn close(&mut self, session: &str) -> Vec<u64> {
        let mut closed = Vec::new();
        self.0.retain(|(key, _), socket| {
            if &*key.id != session {
                return true;
            }
            closed.push(socket.id);
            false
        });
        closed
    }

    pub(crate) fn observe(
        &mut self,
        seq: u64,
        owner: &Owner,
        event: &Value,
    ) -> Option<(u64, Arc<Update>)> {
        let p = &event["params"];
        let key = (owner.key.clone(), p["requestId"].as_str()?.to_owned());
        let method = event["method"].as_str()?;
        if method == "Network.webSocketCreated" {
            let url = p["url"].as_str()?;
            if self.0.contains_key(&key) {
                return None;
            }
            let id = seq + 1;
            self.0.insert(key, SocketRecord { id, origin: 0.0 });
            return Some((
                id,
                Arc::new(Update::Created(
                    owner.page.to_string(),
                    owner.frame.to_string(),
                    url.into(),
                )),
            ));
        }
        let record = self.0.get_mut(&key)?;
        let id = record.id;
        let time = p["timestamp"].as_f64().unwrap_or_default();
        let r = &p["response"];
        let update = match method {
            "Network.webSocketWillSendHandshakeRequest" => {
                let wall = p["wallTime"].as_f64();
                record.origin = wall.unwrap_or_default() - time;
                Update::Request(HeaderList::from_event(event, "request"), wall, time)
            }
            "Network.webSocketHandshakeResponseReceived" => Update::Response(
                HeaderList::from_event(event, "response"),
                r["status"].as_f64()? as i64,
                r["statusText"].as_str().unwrap_or_default().into(),
            ),
            "Network.webSocketFrameSent" | "Network.webSocketFrameReceived" => Update::Frame(
                method.ends_with("Received"),
                (record.origin + time) * 1000.,
                r["opcode"].as_f64()? as u64,
                r["payloadData"].as_str()?.into(),
            ),
            "Network.webSocketFrameError" => Update::Error(p["errorMessage"].as_str()?.into()),
            "Network.webSocketClosed" => {
                self.0.remove(&key);
                Update::Closed
            }
            _ => return None,
        };
        Some((id, Arc::new(update)))
    }
}
