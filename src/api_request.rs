use crate::HeaderName;
use crate::{RwError, RwResult};
use serde_json::{json, Value};
use url::Url;

mod engine;
pub use crate::http::{Headers, Identity, Metadata, ProxyOptions, Trust};
pub use engine::*;
#[cfg(feature = "python")]
pub(crate) mod binding;
mod multipart;
pub use multipart::Field as MultipartField;

#[cfg(any(feature = "python", test))]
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

pub enum RequestQuery {
    None,
    Encoded(String),
    Pairs(Vec<(String, String)>),
}

pub enum RequestBody {
    None,
    Bytes(Vec<u8>),
    Json(String),
    Form(Vec<(String, String)>),
    Multipart(Vec<MultipartField>),
}

#[derive(Debug)]
pub(crate) struct PreparedRequest {
    pub(crate) url: Url,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Option<Vec<u8>>,
}

fn set_header(headers: &mut Headers, name: String, value: String) {
    if let Some((_, old)) = headers
        .iter_mut()
        .find(|(key, _)| key.eq_ignore_ascii_case(&name))
    {
        *old = value;
    } else {
        headers.push((name, value));
    }
}

fn resolve_url(base: Option<&Url>, input: &str, redirect: bool) -> RwResult<Url> {
    let url = Url::options().base_url(base).parse(input).map_err(|_| {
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

pub(crate) type ProxyParts = (String, String, Option<u16>, Option<String>, Option<String>);

pub(crate) fn proxy_parts(
    server: &str,
    target: Option<&Url>,
    bypass: &str,
) -> RwResult<Option<ProxyParts>> {
    if let Some(target) = target.filter(|_| !bypass.is_empty()) {
        let host = target.host_str().unwrap_or_default();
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
    let proxy = crate::endpoint::proxy_url(server)?;
    let host = proxy
        .host_str()
        .ok_or_else(|| RwError::Message("Invalid URL".into()))?;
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

pub(crate) fn decode(value: &str) -> RwResult<String> {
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

pub(crate) fn same_origin(a: &str, b: &Url) -> bool {
    Url::parse(a).is_ok_and(|url| url.origin() == b.origin())
}

fn request_url(base: Option<&str>, url: &str, query: RequestQuery) -> RwResult<Url> {
    let base = base.and_then(|s| Url::parse(s).ok());
    let mut url = resolve_url(base.as_ref(), url, false)?;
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
    url: Url,
    agent: String,
    headers: Headers,
    body: RequestBody,
    authorization: Option<String>,
) -> RwResult<PreparedRequest> {
    let mut merged = vec![
        ("user-agent".into(), agent),
        ("accept".into(), "*/*".into()),
        ("accept-encoding".into(), "gzip,deflate,br".into()),
    ];
    for (name, value) in headers {
        set_header(&mut merged, name, value);
    }
    if let Some(value) = authorization {
        set_header(&mut merged, "authorization".into(), value);
    }
    let payload = match body {
        RequestBody::None => None,
        RequestBody::Bytes(bytes) => Some(("application/octet-stream".to_owned(), bytes)),
        RequestBody::Multipart(fields) => Some(multipart::encode(fields)?),
        RequestBody::Json(text) => Some(("application/json".into(), text.into_bytes())),
        RequestBody::Form(fields) => {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            let bytes = form.extend_pairs(fields).finish().into_bytes();
            Some(("application/x-www-form-urlencoded".into(), bytes))
        }
    };
    let body = payload.map(|(content_type, bytes)| {
        if crate::http::values(&merged, "content-type")
            .next()
            .is_none()
        {
            merged.push(("content-type".into(), content_type));
        }
        set_header(
            &mut merged,
            "content-length".into(),
            bytes.len().to_string(),
        );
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
        let prepare = |h, auth| {
            prepare_request(
                Url::parse(URL).unwrap(),
                "agent".into(),
                h,
                RequestBody::None,
                auth,
            )
        };
        let headers = vec![pair("X-A", "\n"), pair("B", "\té"), pair("x-a", "new")];
        assert_eq!(
            prepare(headers, None).unwrap().headers,
            [
                pair("user-agent", "agent"),
                pair("accept", "*/*"),
                pair("accept-encoding", "gzip,deflate,br"),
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
                pair("user-agent", "agent"),
                pair("accept", "text/plain"),
                pair("accept-encoding", "identity"),
            ]
        );
        assert!(prepare(vec![pair("Authorization", "Ж")], Some("replacement".into())).is_ok());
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
        use RequestBody::{Bytes, Form, Json};
        let binary = "application/octet-stream";
        let form = "application/x-www-form-urlencoded";
        let json = r#""é""#;
        let json_type = "application/json";
        let encoded = &b"a=1&a=+%2B%C3%A9*%7E"[..];
        let custom = vec![pair("Content-Type", "other"), pair("Content-Length", "99")];
        for headers in [vec![], custom] {
            let prepare = |body| {
                let url = request_url(Some(URL), "?x=1", RequestQuery::None).unwrap();
                prepare_request(url, "agent".into(), headers.clone(), body, None).unwrap()
            };
            let multipart = prepare(RequestBody::Multipart(vec![]));
            if headers.is_empty() {
                assert_eq!(multipart.headers[3].0, "content-type");
                assert!(multipart.headers[3]
                    .1
                    .starts_with("multipart/form-data; boundary="));
            } else {
                assert_eq!(multipart.headers[3], headers[0]);
            }
            let empty = prepare(RequestBody::None);
            assert!(empty.body.is_none());
            assert_eq!(empty.headers[3..], headers);
            let fields = vec![pair("a", "1"), pair("a", " +é*~")];
            for (body, bytes, mime, len) in [
                (Bytes(vec![]), Some(&b""[..]), binary, "0"),
                (Bytes(vec![1; 42]), Some(&[1u8; 42][..]), binary, "42"),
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
                assert_eq!(request.url.as_str(), format!("{URL}?x=1"));
                assert_eq!(request.body.as_deref(), bytes);
                assert_eq!(request.headers[3..], wanted);
            }
        }
    }
}
