use super::{content, headers, Options};
use crate::recording::files::Sealed;
use reqwest::Url;
use serde_json::{json, Value};
use std::io;

#[derive(Default)]
pub(crate) struct Request {
    pub url: String,
    pub method: String,
    pub resource: String,
    pub frame: Option<String>,
    pub service: Option<String>,
    pub wall: Option<f64>,
    pub timestamp: Option<f64>,
    pub elapsed: f64,
    pub action: Option<String>,
    pub headers: Vec<(String, String)>,
    pub post: Option<Vec<u8>>,
    pub response: Vec<(String, String)>,
    pub status: i64,
    pub phrase: String,
    pub protocol: String,
    pub ip: Option<String>,
    pub port: Option<u64>,
    pub security: Value,
    pub redirect: String,
    pub failure: Option<String>,
    pub sizes: Option<Value>,
    pub timing: Value,
}

fn query(url: &str) -> Vec<Value> {
    Url::parse(url)
        .map(|url| {
            url.query_pairs()
                .map(|(k, v)| json!({"name":k,"value":v}))
                .collect()
        })
        .unwrap_or_default()
}

fn timing(entry: &mut Value, t: &Value, full: bool, finished: bool) {
    let delta = |end: &str, start: &str| {
        let end = t[end].as_f64().unwrap_or(-1.0);
        if end < 0.0 {
            -1.0
        } else {
            ((end - t[start].as_f64().unwrap_or(-1.0)) * 1000.0).round() / 1000.0
        }
    };
    if full {
        entry["timings"] = json!({
            "dns": delta("domainLookupEnd","domainLookupStart"),
            "connect":delta("connectEnd","connectStart"),
            "ssl":delta("connectEnd","secureConnectionStart"),
            "wait":delta("responseStart","requestStart"),"send":0,"receive":-1
        });
    }
    if finished {
        entry["timings"]["receive"] = json!(delta("responseEnd", "responseStart"));
    }
    if full || finished {
        entry["time"] = json!(entry["timings"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(Value::as_f64)
            .filter(|n| *n > 0.0)
            .sum::<f64>());
    }
}

impl Request {
    pub(super) fn base(&self, page: &str, full: bool, start: i64) -> Value {
        let protocol = match self.protocol.as_str() {
            "" | "http/1.1" => "HTTP/1.1",
            "h2" => "HTTP/2.0",
            other => other,
        };
        let mime = headers::mime(&self.response, "x-unknown");
        let mut e = json!({
            "startedDateTime":headers::iso(self.wall.map_or(start,|n|(n*1000.0) as i64)), "time":-1,
            "_resourceType": self.resource, "_monotonicTime":self.timestamp.unwrap_or_default()*1000.0,
            "request":{"url":self.url,"method":self.method,"httpVersion":protocol,
                "queryString":query(&self.url),"headersSize":-1,"bodySize":-1},
            "response":{"status":self.status,"statusText":self.phrase,"httpVersion":protocol,
                "content":{"size":-1,"mimeType":mime},"headersSize":-1,"bodySize":-1,"redirectURL":self.redirect},
            "cache":{}, "timings":{"send":-1,"wait":-1,"receive":-1}
        });
        headers::fill(&mut e["request"], &self.headers, false, full);
        headers::fill(&mut e["response"], &self.response, true, full);
        if let Some(id) = &self.service {
            e["_serviceWorkerRef"] = json!(format!("worker@{id}"));
        } else if full {
            e["pageref"] = json!(format!("page@{page}"));
        }
        if let Some(frame) = &self.frame {
            e["_frameref"] = json!(format!("frame@{frame}"));
        }
        if let Some(failure) = &self.failure {
            e["response"]["_failureText"] = json!(failure);
        }
        if let Some(action) = self.action.as_deref().filter(|s| !s.is_empty()) {
            e[action] = json!(true);
        }
        if full {
            e["response"]["_transferSize"] = json!(-1);
            if self.resource != "websocket" {
                e["request"]["bodySize"] = json!(self.post.as_ref().map_or(0, Vec::len));
            }
            if let Some(s) = &self.sizes {
                e["request"]["headersSize"] = s["requestHeadersSize"].clone();
                e["response"]["headersSize"] = s["responseHeadersSize"].clone();
                e["response"]["bodySize"] = s["responseBodySize"].clone();
                e["response"]["_transferSize"] = s["transferSize"].clone();
            }
            if let Some(ip) = self.ip.as_ref().filter(|s| !s.is_empty()) {
                e["serverIPAddress"] = json!(ip);
            }
            if let Some(port) = self.port.filter(|v| *v > 0) {
                e["_serverPort"] = json!(port);
            }
            if self.status >= 0 && self.resource != "websocket" {
                e["_securityDetails"] = crate::retained_object_fields(
                    &self.security,
                    &["issuer", "protocol", "subjectName", "validFrom", "validTo"],
                );
            }
        }
        e
    }

    pub(super) async fn render(
        mut self,
        page: &str,
        opts: &Options,
        start: i64,
        body: Option<Sealed>,
        spool: &super::Spool,
        files: &mut content::Files,
    ) -> io::Result<Value> {
        let mut entry = self.base(page, opts.full, start);
        if self.status >= 0 {
            timing(&mut entry, &self.timing, opts.full, self.sizes.is_some());
        } else if self.failure.is_some() {
            entry["time"] = json!(self.elapsed);
        }
        if let Some(post) = self.post.take() {
            let mime = headers::mime(&self.headers, "application/octet-stream");
            let mut data = json!({"mimeType":mime,"text":"","params":[]});
            if mime == "application/x-www-form-urlencoded" {
                data["params"] = Value::Array(query(&format!(
                    "http://form.invalid/?{}",
                    String::from_utf8_lossy(&post).replace('#', "%23")
                )));
            }
            match opts.content.as_str() {
                "attach" => {
                    content::attach(
                        &mut data,
                        mime,
                        content::save(spool, post).await?,
                        &opts.prefix,
                        files,
                    )
                    .await?
                }
                "embed" if mime != "application/octet-stream" => {
                    data["text"] = json!(String::from_utf8_lossy(&post))
                }
                _ => {}
            }
            entry["request"]["postData"] = data;
        }
        let content = &mut entry["response"]["content"];
        if opts.full && self.sizes.is_some() {
            let wire = self
                .sizes
                .as_ref()
                .and_then(|s| s["responseBodySize"].as_i64())
                .unwrap_or_default();
            content["compression"] =
                json!((body.as_ref().map_or(0, |b| b.length as i64) - wire).max(0));
        }
        if let Some(body) = body {
            let mime = headers::mime(&self.response, "x-unknown");
            if opts.full {
                content["size"] = json!(body.length);
            }
            match opts.content.as_str() {
                "attach" => content::attach(content, mime, body, &opts.prefix, files).await?,
                "embed" => content::embed(content, mime, body.bytes().await?),
                _ => {}
            }
        }
        Ok(entry)
    }
}

#[test]
fn sizes_and_times() {
    let r = Request {
        sizes: Some(
            json!({"responseBodySize":4,"requestHeadersSize":20,"responseHeadersSize":30,"transferSize":34}),
        ),
        ..Default::default()
    };
    for (full, size) in [(true, 4), (false, -1)] {
        let mut e = r.base("page", full, 0);
        assert_eq!(e["response"]["bodySize"], size);
        assert_eq!(e["request"]["bodySize"], if full { 0 } else { -1 });
        assert_eq!(e["response"].get("_transferSize").is_some(), full);
        timing(
            &mut e,
            &json!({"requestStart":1,"responseStart":3,"responseEnd":7}),
            full,
            true,
        );
        assert_eq!(e["time"], if full { 6.0 } else { 4.0 });
    }
}
