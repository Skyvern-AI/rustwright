use std::collections::HashMap;

use serde_json::{json, Value};

fn is_protected_lower(name_lower: &str, value: &str) -> bool {
    match name_lower {
        "accept-charset"
        | "accept-encoding"
        | "access-control-request-headers"
        | "access-control-request-method"
        | "connection"
        | "content-length"
        | "cookie"
        | "date"
        | "dnt"
        | "expect"
        | "host"
        | "keep-alive"
        | "origin"
        | "referer"
        | "set-cookie"
        | "te"
        | "trailer"
        | "transfer-encoding"
        | "upgrade"
        | "via" => true,
        "x-http-method" | "x-http-method-override" | "x-method-override" => {
            value.eq_ignore_ascii_case("CONNECT")
                || value.eq_ignore_ascii_case("TRACE")
                || value.eq_ignore_ascii_case("TRACK")
        }
        _ => name_lower.starts_with("proxy-") || name_lower.starts_with("sec-"),
    }
}

pub(crate) fn continue_headers(
    original: &[(String, String)],
    overrides: Option<&[Value]>,
) -> Option<Value> {
    let overrides = overrides?;
    let mut headers = Vec::new();
    let mut positions = HashMap::new();
    let mut insert = |key: String, name: &str, value: &str| {
        // Chromium supplies the cookies for the destination.
        if key == "cookie" {
            return;
        }
        let entry = json!({ "name": name, "value": value });
        if let Some(&index) = positions.get(&key) {
            headers[index] = entry;
        } else {
            positions.insert(key, headers.len());
            headers.push(entry);
        }
    };
    for header in overrides {
        let name = header["name"].as_str().unwrap_or_default();
        let value = header["value"].as_str().unwrap_or_default();
        let key = name.to_ascii_lowercase();
        if !is_protected_lower(&key, value) {
            insert(key, name, value);
        }
    }
    for (name, value) in original {
        let key = name.to_ascii_lowercase();
        if is_protected_lower(&key, value) {
            insert(key, name, value);
        }
    }
    Some(Value::Array(headers))
}

pub(crate) fn add_fulfill_cors_headers(
    request_url: &str,
    origin: Option<&str>,
    headers: &mut Vec<Value>,
) {
    let Some(origin) = origin.filter(|value| !value.is_empty()) else {
        return;
    };
    let Ok(url) = reqwest::Url::parse(request_url) else {
        return;
    };
    if !url.scheme().starts_with("http") || url.origin().ascii_serialization() == origin.trim() {
        return;
    }
    if headers.iter().any(|header| {
        header["name"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case("access-control-allow-origin"))
    }) {
        return;
    }
    headers.push(json!({ "name": "access-control-allow-origin", "value": origin }));
    headers.push(json!({ "name": "access-control-allow-credentials", "value": "true" }));
    headers.push(json!({ "name": "vary", "value": "Origin" }));
}

pub(crate) fn is_preflight(method: &str, headers: &[(String, String)]) -> bool {
    method == "OPTIONS"
        && headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("access-control-request-method"))
}

pub(crate) fn preflight_response(request_id: &str, headers: &[(String, String)]) -> Value {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.is_empty())
    };
    let origin = header("origin").unwrap_or("*");
    let methods = header("access-control-request-method").unwrap_or("GET, POST, OPTIONS, DELETE");
    let mut response_headers = vec![
        json!({ "name": "Access-Control-Allow-Origin", "value": origin }),
        json!({ "name": "Access-Control-Allow-Methods", "value": methods }),
        json!({ "name": "Access-Control-Allow-Credentials", "value": "true" }),
    ];
    if let Some(names) = header("access-control-request-headers") {
        response_headers.push(json!({ "name": "Access-Control-Allow-Headers", "value": names }));
    }
    json!({
        "requestId": request_id,
        "responseCode": 204,
        "responsePhrase": "No Content",
        "responseHeaders": response_headers,
        "body": "",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_names_and_prefixes_ignore_case() {
        for name in [
            "Accept-Charset",
            "Accept-Encoding",
            "Access-Control-Request-Headers",
            "Access-Control-Request-Method",
            "Connection",
            "Content-Length",
            "Cookie",
            "Date",
            "DNT",
            "Expect",
            "Host",
            "Keep-Alive",
            "Origin",
            "Referer",
            "Set-Cookie",
            "TE",
            "Trailer",
            "Transfer-Encoding",
            "Upgrade",
            "Via",
            "PrOxY-Test",
            "SEC-Fetch-Mode",
        ] {
            assert!(
                is_protected_lower(&name.to_ascii_lowercase(), "value"),
                "{name}"
            );
        }
        for name in ["Accept", "Proxy", "Section", "X-Sec-Test", "Content-Type"] {
            assert!(
                !is_protected_lower(&name.to_ascii_lowercase(), "value"),
                "{name}"
            );
        }
    }

    #[test]
    fn method_overrides_only_protect_exact_forbidden_values() {
        for name in [
            "X-HTTP-Method",
            "X-HTTP-Method-Override",
            "X-Method-Override",
        ] {
            let name_lower = name.to_ascii_lowercase();
            for value in ["connect", "TrAcE", "TRACK"] {
                assert!(is_protected_lower(&name_lower, value), "{name} {value}");
            }
            for value in ["PATCH", " TRACE", "TRACE,GET", ""] {
                assert!(!is_protected_lower(&name_lower, value), "{name} {value}");
            }
        }
    }

    #[test]
    fn continuation_keeps_last_spelling_and_restores_protected_originals() {
        let original = [
            ("Host".to_string(), "first.example".to_string()),
            ("HOST".to_string(), "last.example".to_string()),
            ("Cookie".to_string(), "a=1".to_string()),
            ("X-Old".to_string(), "drop".to_string()),
            ("X-Method-Override".to_string(), "TRACE".to_string()),
        ];
        let overrides = [
            json!({"name": "hOst", "value": "other.example"}),
            json!({"name": "COOKIE", "value": "b=2"}),
            json!({"name": "X-Test", "value": "first"}),
            json!({"name": "x-method-override", "value": "PATCH"}),
            json!({"name": "x-test", "value": "last"}),
        ];
        assert_eq!(
            continue_headers(&original, Some(&overrides)),
            Some(json!([
                {"name": "x-test", "value": "last"},
                {"name": "X-Method-Override", "value": "TRACE"},
                {"name": "HOST", "value": "last.example"}
            ]))
        );
    }

    #[test]
    fn protected_overrides_without_originals_are_omitted() {
        let overrides = [
            json!({"name": "Host", "value": "other.example"}),
            json!({"name": "Cookie", "value": "a=1"}),
            json!({"name": "X-HTTP-Method", "value": "CONNECT"}),
            json!({"name": "X-Test", "value": "keep"}),
        ];
        assert_eq!(
            continue_headers(&[], Some(&overrides)),
            Some(json!([{"name": "X-Test", "value": "keep"}]))
        );
    }

    #[test]
    fn empty_header_override_differs_from_no_override() {
        let original = [
            ("Origin".to_string(), "null".to_string()),
            ("cookie".to_string(), "a=1".to_string()),
            ("Accept".to_string(), "text/plain".to_string()),
        ];
        assert_eq!(continue_headers(&original, None), None);
        assert_eq!(
            continue_headers(&original, Some(&[])),
            Some(json!([{"name": "Origin", "value": "null"}]))
        );
        assert_eq!(continue_headers(&[], Some(&[])), Some(json!([])));
    }

    #[test]
    fn no_cors_headers_for_missing_empty_or_same_origin_or_non_http_url() {
        for (url, origin) in [
            ("https://a.example/path", None),
            ("https://a.example/path", Some("")),
            ("https://a.example/path", Some("https://a.example")),
            ("https://a.example:443/path", Some(" https://a.example ")),
            ("http://a.example:80/path", Some("http://a.example")),
            ("file:///page", Some("https://a.example")),
            ("invalid", Some("https://a.example")),
        ] {
            let mut headers = Vec::new();
            add_fulfill_cors_headers(url, origin, &mut headers);
            assert!(headers.is_empty(), "{url} {origin:?}");
        }
    }

    #[test]
    fn cross_origin_fulfillment_echoes_origin_and_preserves_repeated_headers() {
        for origin in ["https://a.example", " https://a.example ", "null"] {
            let mut headers = vec![
                json!({"name": "Vary", "value": "Accept-Encoding"}),
                json!({"name": "Set-Cookie", "value": "a=1"}),
                json!({"name": "Set-Cookie", "value": "b=2"}),
            ];
            add_fulfill_cors_headers("https://b.example/path", Some(origin), &mut headers);
            assert_eq!(
                Value::Array(headers),
                json!([
                    {"name": "Vary", "value": "Accept-Encoding"},
                    {"name": "Set-Cookie", "value": "a=1"},
                    {"name": "Set-Cookie", "value": "b=2"},
                    {"name": "access-control-allow-origin", "value": origin},
                    {"name": "access-control-allow-credentials", "value": "true"},
                    {"name": "vary", "value": "Origin"}
                ])
            );
        }
    }

    #[test]
    fn explicit_allow_origin_suppresses_all_cors_additions() {
        let mut headers = vec![json!({"name": "Access-Control-Allow-ORIGIN", "value": "*"})];
        let original = headers.clone();
        add_fulfill_cors_headers("https://b.example", Some("https://a.example"), &mut headers);
        assert_eq!(headers, original);
    }

    #[test]
    fn preflight_requires_exact_options_and_a_request_method_header() {
        for (name, value) in [
            ("Access-Control-Request-Method", "GET"),
            ("access-control-request-method", "POST"),
            ("aCcEsS-CoNtRoL-ReQuEsT-MeThOd", ""),
        ] {
            let headers = [(name.to_string(), value.to_string())];
            assert!(is_preflight("OPTIONS", &headers));
            assert!(!is_preflight("GET", &headers));
            assert!(!is_preflight("options", &headers));
        }
        let headers = [("Origin".to_string(), "null".to_string())];
        assert!(!is_preflight("OPTIONS", &headers));
    }

    #[test]
    fn preflight_response_echoes_the_requested_method_and_headers() {
        let headers = [
            ("ORigin".to_string(), "https://a.example".to_string()),
            (
                "access-control-request-METHOD".to_string(),
                "PATCH".to_string(),
            ),
            (
                "Access-Control-Request-Headers".to_string(),
                "x-one, x-two".to_string(),
            ),
        ];
        assert_eq!(
            preflight_response("pause", &headers),
            json!({
                "requestId": "pause",
                "responseCode": 204,
                "responsePhrase": "No Content",
                "responseHeaders": [
                    {"name": "Access-Control-Allow-Origin", "value": "https://a.example"},
                    {"name": "Access-Control-Allow-Methods", "value": "PATCH"},
                    {"name": "Access-Control-Allow-Credentials", "value": "true"},
                    {"name": "Access-Control-Allow-Headers", "value": "x-one, x-two"}
                ],
                "body": "",
            })
        );
    }

    #[test]
    fn preflight_response_defaults_missing_or_empty_headers() {
        for headers in [
            vec![],
            vec![
                ("Origin".to_string(), String::new()),
                ("Access-Control-Request-Method".to_string(), String::new()),
                ("Access-Control-Request-Headers".to_string(), String::new()),
            ],
        ] {
            assert_eq!(
                preflight_response("pause", &headers)["responseHeaders"],
                json!([
                    {"name": "Access-Control-Allow-Origin", "value": "*"},
                    {"name": "Access-Control-Allow-Methods", "value": "GET, POST, OPTIONS, DELETE"},
                    {"name": "Access-Control-Allow-Credentials", "value": "true"}
                ])
            );
        }
    }
}
