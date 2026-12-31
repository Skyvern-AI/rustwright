use super::headers::{HeaderEvidence, HeaderList};
use serde_json::{json, Value};

fn units(text: &str) -> i64 {
    text.encode_utf16().count() as i64
}

fn fields(list: &HeaderList) -> i64 {
    list.pairs
        .iter()
        .map(|(name, value)| units(name) + units(value) + 4)
        .sum()
}

pub(crate) struct Transfer<'a> {
    pub url: &'a str,
    pub method: &'a str,
    pub post_len: usize,
    pub request: &'a HeaderList,
    pub status_text: &'a str,
    pub response: &'a HeaderList,
    pub extra: Option<&'a HeaderEvidence>,
    pub encoded: Option<i64>,
}

impl Transfer<'_> {
    pub fn sizes(&self) -> Value {
        let path_len = reqwest::Url::parse(self.url)
            .map(|url| units(url.path()))
            .unwrap_or_default();
        let request = 12 + units(self.method) + path_len + fields(self.request);
        // HTTP/2 sends ExtraInfo without headersText. Its measured size is zero.
        let headers = match self.extra {
            Some(extra) => extra.text_utf16_len.unwrap_or_default() as i64,
            None => 17 + units(self.status_text) + fields(self.response),
        };
        let body = match self.encoded {
            Some(transfer) => transfer - headers,
            None => self
                .response
                .pairs
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<i64>().ok())
                .unwrap_or_default(),
        };
        json!({
            "requestHeadersSize": request,
            "requestBodySize": self.post_len,
            "responseHeadersSize": headers,
            "responseBodySize": body,
            "transferSize": self.encoded.unwrap_or_else(|| headers.saturating_add(body)),
        })
    }
}
