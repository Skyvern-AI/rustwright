#[cfg(any(feature = "python", test))]
use serde_json::json;
use serde_json::Value;

pub(super) struct Timing {
    pub(super) revision: u64,
    start: f64,
    dns_start: f64,
    dns_end: f64,
    connect_start: f64,
    ssl_start: f64,
    connect_end: f64,
    request_start: f64,
    response_start: f64,
    end: f64,
}

impl Timing {
    pub fn response(
        revision: u64,
        monotonic: Option<f64>,
        wall: Option<f64>,
        timing: &Value,
        cached: bool,
    ) -> Self {
        let offset = |name: &str| {
            if cached {
                -1.0
            } else {
                timing[name].as_f64().unwrap_or(-1.0)
            }
        };
        let shift = match (timing["requestTime"].as_f64(), monotonic) {
            (Some(request), Some(start)) if !cached => request - start,
            _ => 0.0,
        };
        Self {
            revision,
            start: (shift + wall.unwrap_or_default()) * 1000.0,
            dns_start: offset("dnsStart"),
            dns_end: offset("dnsEnd"),
            connect_start: offset("connectStart"),
            ssl_start: offset("sslStart"),
            connect_end: offset("connectEnd"),
            request_start: offset("sendStart"),
            response_start: offset("receiveHeadersEnd"),
            end: -1.0,
        }
    }

    pub fn finish(&mut self, start: Option<f64>, end: Option<f64>, redirect: bool) {
        if let Some((start, end)) = start.zip(end) {
            let elapsed = if redirect {
                (end - start) * 1000.0
            } else {
                ((end - start) * 1_000_000.0).trunc() / 1000.0
            };
            self.end = elapsed;
        }
        self.end = self.end.max(self.response_start);
    }

    #[cfg(any(feature = "python", test))]
    pub fn snapshot(timing: Option<&Self>, revision: u64, terminal: bool) -> Value {
        let t = timing.filter(|t| t.revision <= revision);
        let end = t.filter(|_| terminal).map_or(-1.0, |t| t.end);
        let start_or_end = |start| if start == -1.0 { end } else { start };
        json!({
            "startTime": t.map_or(0.0, |t| t.start),
            "domainLookupStart": t.map_or(-1.0, |t| t.dns_start),
            "domainLookupEnd": t.map_or(-1.0, |t| t.dns_end),
            "connectStart": t.map_or(-1.0, |t| t.connect_start),
            "secureConnectionStart": t.map_or(-1.0, |t| t.ssl_start),
            "connectEnd": t.map_or(-1.0, |t| t.connect_end),
            "requestStart": start_or_end(t.map_or(-1.0, |t| t.request_start)),
            "responseStart": start_or_end(t.map_or(-1.0, |t| t.response_start)),
            "responseEnd": end,
        })
    }
}
