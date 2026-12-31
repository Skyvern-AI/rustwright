use crate::{RwError, RwResult};
use reqwest::{header::HeaderName, Url};
use serde_json::{json, Value};

pub(crate) mod multipart;

pub(crate) fn storage_origins(origins: &[Value], indexed_db: bool, opfs: bool) -> Vec<Value> {
    origins
        .iter()
        .map(|origin| {
            let mut state = json!({ "origin": origin["origin"], "indexedDB": [] });
            for (key, include) in [
                ("localStorage", true),
                ("indexedDB", indexed_db),
                ("opfs", opfs),
            ] {
                if include {
                    state[key] = Value::Array(origin[key].as_array().cloned().unwrap_or_default());
                }
            }
            state
        })
        .collect()
}

pub(crate) enum RequestQuery {
    None,
    Encoded(String),
    Pairs(Vec<(String, String)>),
}

pub(crate) enum RequestBody {
    None,
    Bytes(Vec<u8>),
    /// The caller retains the buffer and sends it directly.
    ExternalBytes(usize),
    Json(String),
    Form(Vec<(String, String)>),
}

#[derive(Debug)]
pub(crate) struct PreparedRequest {
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Option<Vec<u8>>,
}

fn set_header(headers: &mut Vec<(String, String)>, name: String, value: String) {
    if let Some((_, old)) = headers
        .iter_mut()
        .find(|(key, _)| key.eq_ignore_ascii_case(&name))
    {
        *old = value;
    } else {
        headers.push((name, value));
    }
}

fn resolve_url(base: Option<&str>, input: &str, redirect: bool) -> RwResult<Url> {
    let base = base.and_then(|s| Url::parse(s).ok());
    let url = Url::options()
        .base_url(base.as_ref())
        .parse(input)
        .map_err(|_| {
            RwError::Message(if redirect {
                format!("uri requested responds with an invalid redirect URL: {input}")
            } else {
                "Invalid URL".into()
            })
        })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(RwError::Message(format!(
            "Protocol \"{}:\" not supported. Expected \"http:\"",
            url.scheme()
        )));
    }
    Ok(url)
}

#[cfg(feature = "python")]
pub(crate) type ProxyParts = (String, String, Option<u16>, Option<String>, Option<String>);

#[cfg(feature = "python")]
pub(crate) fn proxy_parts(
    server: &str,
    target: Option<&str>,
    bypass: &str,
) -> RwResult<Option<ProxyParts>> {
    if let Some(target) = target.filter(|_| !bypass.is_empty()) {
        let url = resolve_url(None, target, false)?;
        let host = url.host_str().unwrap_or_default();
        if bypass.split(',').map(str::trim).any(|entry| {
            let domain = entry.strip_prefix('.').unwrap_or(entry);
            host == domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        }) {
            return Ok(None);
        }
    }
    let server = server.trim();
    let supplied = server.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    });
    let proxy = if supplied {
        Url::parse(server)
    } else {
        Url::parse(&format!("http://{server}"))
    }
    .map_err(|_| RwError::Message("Invalid URL".into()))?;
    let host = proxy
        .host_str()
        .ok_or_else(|| RwError::Message("Invalid URL".into()))?;
    fn decode(value: &str) -> RwResult<String> {
        let invalid = || RwError::Message("Invalid URL".into());
        let mut bytes = Vec::with_capacity(value.len());
        let mut input = value.bytes();
        while let Some(byte) = input.next() {
            if byte == b'%' {
                let mut digit = || {
                    input
                        .next()
                        .and_then(|b| char::from(b).to_digit(16))
                        .ok_or_else(invalid)
                };
                bytes.push((digit()? * 16 + digit()?) as u8);
            } else {
                bytes.push(byte);
            }
        }
        String::from_utf8(bytes).map_err(|_| invalid())
    }
    let user = (!proxy.username().is_empty() || proxy.password().is_some())
        .then(|| decode(proxy.username()))
        .transpose()?;
    Ok(Some((
        proxy.scheme().into(),
        host.into(),
        proxy.port(),
        user,
        proxy.password().map(decode).transpose()?,
    )))
}

#[cfg(feature = "python")]
pub(crate) fn redirect_url(base: &str, location: &str) -> RwResult<String> {
    resolve_url(Some(base), location, true).map(|url| url.to_string())
}

#[cfg(feature = "python")]
pub(crate) fn same_origin(a: &str, b: &str) -> bool {
    matches!((Url::parse(a), Url::parse(b)), (Ok(a), Ok(b)) if a.origin() == b.origin())
}

#[cfg(feature = "python")]
pub(crate) fn network_error(kind: &str, address: &str) -> String {
    match kind {
        "hangup" => "socket hang up (ECONNRESET)".into(),
        "reset" => "read ECONNRESET (ECONNRESET)".into(),
        "response_reset" => "aborted (ECONNRESET)".into(),
        "incomplete" => "aborted".into(),
        "proxy_eof" => "Proxy connection ended before receiving CONNECT response".into(),
        "refused" => format!("connect ECONNREFUSED {address} (ECONNREFUSED)"),
        _ => kind.into(),
    }
}

fn request_url(base: Option<&str>, url: &str, query: RequestQuery) -> RwResult<Url> {
    let mut url = resolve_url(base, url, false)?;
    match query {
        RequestQuery::Encoded(raw) => {
            let suffix = raw.strip_prefix('?').unwrap_or(&raw);
            if !suffix.is_empty() {
                let query = match url.query() {
                    Some(current) if !current.is_empty() => format!("{current}&{suffix}"),
                    _ => suffix.strip_prefix('?').unwrap_or(suffix).to_owned(),
                };
                url.set_query(Some(&query));
            }
        }
        RequestQuery::Pairs(pairs) if !pairs.is_empty() => {
            // URLSearchParams.append serializes the old pairs again, too.
            let existing: Vec<_> = url.query_pairs().into_owned().collect();
            url.query_pairs_mut()
                .clear()
                .extend_pairs(existing)
                .extend_pairs(pairs);
        }
        _ => {}
    }
    Ok(url)
}

/// The address, headers and bytes that a request sends.
pub(crate) fn prepare_request(
    base_url: Option<&str>,
    url: &str,
    query: RequestQuery,
    headers: Vec<(String, String)>,
    body: RequestBody,
    authorization: Option<(Option<String>, String)>,
) -> RwResult<PreparedRequest> {
    let mut parsed = request_url(base_url, url, query)?;
    let url = parsed.to_string();
    let mut merged = vec![
        ("accept".into(), "*/*".into()),
        ("accept-encoding".into(), "gzip,deflate".into()),
    ];
    for (name, value) in headers {
        set_header(&mut merged, name, value);
    }
    if let Some((origin, value)) = authorization {
        if origin.is_none_or(|s| Url::parse(&s).is_ok_and(|u| u.origin() == parsed.origin())) {
            set_header(&mut merged, "authorization".into(), value);
        }
    }
    let binary = "application/octet-stream";
    let form = "application/x-www-form-urlencoded";
    let payload = match body {
        RequestBody::None => None,
        RequestBody::ExternalBytes(len) => Some((binary, len, None)),
        RequestBody::Bytes(bytes) => Some((binary, bytes.len(), Some(bytes))),
        RequestBody::Json(text) => Some(("application/json", text.len(), Some(text.into_bytes()))),
        RequestBody::Form(fields) => {
            // The address is saved. Reuse its URLSearchParams encoder for the form.
            parsed.query_pairs_mut().clear().extend_pairs(fields);
            let bytes = parsed.query().unwrap_or_default().as_bytes().to_vec();
            Some((form, bytes.len(), Some(bytes)))
        }
    };
    let body = payload.and_then(|(content_type, len, bytes)| {
        if !merged
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            merged.push(("content-type".into(), content_type.into()));
        }
        set_header(&mut merged, "content-length".into(), len.to_string());
        bytes
    });
    for (name, value) in &merged {
        if HeaderName::from_bytes(name.as_bytes()).is_err() {
            return Err(RwError::Message(format!(
                "Header name must be a valid HTTP token [\"{name}\"]"
            )));
        }
        if !value
            .chars()
            .all(|c| matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{ff}'))
        {
            return Err(RwError::Message(format!(
                "Invalid character in header content [\"{name}\"]"
            )));
        }
    }
    Ok(PreparedRequest {
        url,
        headers: merged,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.org/";

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.into(), value.into())
    }

    #[test]
    fn addresses_and_queries() {
        for (base, input, expected) in [
            (None, "https://EXAMPLE.org:443", URL),
            (Some("bogus"), URL, URL),
            (Some(URL), "/a b", "https://example.org/a%20b"),
            (Some("https://example.org/a/"), "../", URL),
        ] {
            let url = request_url(base, input, RequestQuery::None).unwrap();
            assert_eq!(url.as_str(), expected);
        }
        for input in ["/relative", "http://", "http://host:99999"] {
            let error = request_url(None, input, RequestQuery::None).unwrap_err();
            assert_eq!(error.to_string(), "Invalid URL");
        }
        use RequestQuery::{Encoded, Pairs};
        let pairs = vec![pair("q", "a +"), pair("q", "é~*")];
        let url = request_url(None, URL, Encoded("??x=1".into())).unwrap();
        assert_eq!(url.query(), Some("x=1"));
        for (query, expected) in [
            (Encoded("?".into()), "q=%20"),
            (Encoded("??x=1".into()), "q=%20&?x=1"),
            (Encoded("q=cat".into()), "q=%20&q=cat"),
            (Encoded("?q=é+%2b".into()), "q=%20&q=%C3%A9+%2b"),
            (Pairs(vec![]), "q=%20"),
            (Pairs(pairs), "q=+&q=a+%2B&q=%C3%A9%7E*"),
        ] {
            let url = request_url(Some(URL), "?q=%20#end", query).unwrap();
            assert_eq!(url.as_str(), format!("{URL}?{expected}#end"));
        }
    }

    #[test]
    fn origin_storage() {
        let origin = json!({"origin": URL, "localStorage": [], "indexedDB": [1], "opfs": [2]});
        let origins = [origin];
        assert_eq!(storage_origins(&origins, true, true), origins);
        assert_eq!(
            storage_origins(&origins, false, false),
            [json!({"origin": URL, "localStorage": [], "indexedDB": []})]
        );
    }

    #[test]
    fn header_order_and_validation() {
        let prepare =
            |h, auth| prepare_request(None, URL, RequestQuery::None, h, RequestBody::None, auth);
        let headers = vec![pair("X-A", "\n"), pair("B", "\té"), pair("x-a", "new")];
        assert_eq!(
            prepare(headers, None).unwrap().headers,
            [
                pair("accept", "*/*"),
                pair("accept-encoding", "gzip,deflate"),
                pair("X-A", "new"),
                pair("B", "\té"),
            ]
        );
        let overrides = vec![
            pair("ACCEPT", "text/plain"),
            pair("Accept-Encoding", "identity"),
        ];
        assert_eq!(
            prepare(overrides, None).unwrap().headers,
            [
                pair("accept", "text/plain"),
                pair("accept-encoding", "identity"),
            ]
        );
        for (origin, valid) in [(URL, true), ("https://other.test", false)] {
            let auth = Some((Some(origin.into()), "replacement".into()));
            assert_eq!(
                prepare(vec![pair("Authorization", "Ж")], auth).is_ok(),
                valid
            );
        }
        for name in ["", "bad name", "bad:token"] {
            let error = prepare(vec![pair(name, "ok")], None).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("Header name must be a valid HTTP token [\"{name}\"]")
            );
        }
        for value in ["\0", "\r", "\n", "\x7f", "Ж"] {
            let error = prepare(vec![pair("Foo", value)], None).unwrap_err();
            assert_eq!(
                error.to_string(),
                "Invalid character in header content [\"Foo\"]"
            );
        }
    }

    #[test]
    fn body_bytes_and_headers() {
        use RequestBody::{Bytes, ExternalBytes, Form, Json};
        let binary = "application/octet-stream";
        let form = "application/x-www-form-urlencoded";
        let json = r#""é""#;
        let json_type = "application/json";
        let encoded = &b"a=1&a=+%2B%C3%A9*%7E"[..];
        let custom = vec![pair("Content-Type", "other"), pair("Content-Length", "99")];
        for headers in [vec![], custom] {
            let prepare = |body| {
                let query = RequestQuery::None;
                prepare_request(Some(URL), "?x=1", query, headers.clone(), body, None).unwrap()
            };
            let empty = prepare(RequestBody::None);
            assert!(empty.body.is_none());
            assert_eq!(empty.headers[2..], headers);
            let fields = vec![pair("a", "1"), pair("a", " +é*~")];
            for (body, bytes, mime, len) in [
                (ExternalBytes(0), None, binary, "0"),
                (ExternalBytes(42), None, binary, "42"),
                (Bytes(vec![255]), Some(&b"\xff"[..]), binary, "1"),
                (Json(json.into()), Some(json.as_bytes()), json_type, "4"),
                (Form(vec![]), Some(&b""[..]), form, "0"),
                (Form(fields), Some(encoded), form, "20"),
            ] {
                let request = prepare(body);
                let wanted = if headers.is_empty() {
                    [pair("content-type", mime), pair("content-length", len)]
                } else {
                    [pair("Content-Type", "other"), pair("Content-Length", len)]
                };
                assert_eq!(request.url, format!("{URL}?x=1"));
                assert_eq!(request.body.as_deref(), bytes);
                assert_eq!(request.headers[2..], wanted);
            }
        }
    }
}
