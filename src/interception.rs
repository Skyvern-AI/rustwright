use super::*;
use network::record::{Owner, SessionKey};

mod chain;
#[cfg(test)]
pub(crate) use chain::Rule;
#[cfg(feature = "python")]
pub(crate) use chain::{registry, Registry};
pub(crate) use chain::{Offer, Router};

struct Pending {
    page: Arc<str>,
    page_key: u64,
    session: SessionKey,
    fetch: String,
    url: String,
    headers: Vec<(String, String)>,
    redirect: bool,
    internal: bool,
    candidates: Vec<u64>,
    failed: Option<u64>,
    handle: Option<NetworkHandle>,
    plan: Value,
}

fn validate(original: &str, url: &str) -> RwResult<()> {
    let invalid = || RwError::Message("Route.continue_: Invalid URL".into());
    let parsed = url::Url::parse(url).map_err(|_| invalid())?;
    if !original
        .split(':')
        .next()
        .unwrap_or_default()
        .eq_ignore_ascii_case(parsed.scheme())
    {
        return Err(RwError::Message(
            "Route.continue_: New URL must have same protocol as overridden URL".into(),
        ));
    }
    if parsed.host().is_none() {
        return Err(invalid());
    }
    Ok(())
}

fn gone(e: &RwError) -> bool {
    page_state::ended(e)
        || matches!(e, RwError::Cdp { message, .. } if
        message.contains("Session with given id not found") || message.contains("No session with given id")
        || message.contains("Invalid InterceptionId") || message.contains("Invalid state for continueInterceptedRequest")
        || message.contains("Fetch domain is not enabled"))
}

fn control(client: Arc<CdpClient>, session: String, method: &'static str, params: Value) {
    tokio::spawn(async move {
        let _ = client
            .send(
                method,
                params,
                Some(&session),
                BrowserInner::command_timeout(None),
            )
            .await;
    });
}

impl NetworkStore {
    // The transport has already separated user CDP sessions. Never wait here.
    pub(crate) fn intercept(&mut self, alias: u64, owner: Option<Arc<Owner>>, event: &Value) {
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let p = &event["params"];
        let Some(fetch) = p["requestId"].as_str() else {
            return;
        };
        let session = event["sessionId"].as_str().unwrap_or_default().to_owned();
        let endpoint = owner.as_ref().and_then(|o| {
            Some((
                o,
                self.routers.get(&*o.page)?.clone(),
                self.live.page_key(&o.page)?,
            ))
        });
        if event["method"] == "Fetch.authRequired" {
            let response = endpoint.map_or_else(
                || json!({"response":"Default"}),
                |(owner, router, _)| router.challenge(&owner.key, fetch, p),
            );
            control(
                client,
                session,
                "Fetch.continueWithAuth",
                json!({"requestId":fetch,"authChallengeResponse":response}),
            );
            return;
        }
        let Some((owner, router, page_key)) =
            endpoint.filter(|_| p["networkId"].as_str().is_some_and(|id| !id.is_empty()))
        else {
            control(
                client,
                session,
                "Fetch.continueRequest",
                json!({"requestId":fetch}),
            );
            return;
        };
        {
            let mut state = router.state.lock().unwrap();
            if !state.live(&owner.page) {
                return;
            }
            state
                .held
                .insert(alias, (owner.page.clone(), owner.key.clone(), fetch.into()));
            state.pending.insert(
                alias,
                Pending {
                    page: owner.page.clone(),
                    page_key,
                    session: owner.key.clone(),
                    fetch: fetch.into(),
                    url: p["request"]["url"].as_str().unwrap_or_default().into(),
                    headers: HeaderList::from_event(event, "request").pairs,
                    redirect: p["redirectedRequestId"].is_string(),
                    internal: false,
                    candidates: Vec::new(),
                    failed: None,
                    handle: None,
                    plan: json!({}),
                },
            );
        }
        if let Some((expires, joined)) = self.join_route(alias) {
            tokio::spawn(async move {
                let handle = tokio::time::timeout_at(expires, joined)
                    .await
                    .ok()
                    .and_then(Result::ok);
                // The join is signalled inside apply, just before it publishes Request.
                let _gate = client.event_log.lock().unwrap();
                router.joined(alias, handle);
            });
        } else {
            router.joined(alias, self.handle(alias));
        }
    }
}

impl Router {
    fn challenge(&self, session: &SessionKey, fetch: &str, params: &Value) -> Value {
        let mut state = self.state.lock().unwrap();
        let proxy = params["authChallenge"]["source"] == "Proxy";
        let origin = |url: &str| url::Url::parse(url).ok().map(|u| u.origin());
        let credentials = state.auth.as_ref().and_then(|(http, tunnel)| {
            if proxy {
                return tunnel.clone();
            }
            let (user, password, limit) = http.as_ref()?;
            let url = params["request"]["url"].as_str()?;
            if limit
                .as_ref()
                .is_some_and(|s| origin(s).is_none() || origin(s) != origin(url))
            {
                return None;
            }
            Some((user.clone(), password.clone()))
        });
        let Some((username, password)) = credentials else {
            return json!({"response":"Default"});
        };
        if !state
            .attempts
            .insert((session.clone(), fetch.into(), proxy))
        {
            return json!({"response":"CancelAuth"});
        }
        json!({"response":"ProvideCredentials","username":username,"password":password})
    }

    pub(crate) fn cancel(self: &Arc<Self>, alias: u64) {
        let mut state = self.state.lock().unwrap();
        state.pending.remove(&alias);
        let Some((id, session, fetch)) = state.held.remove(&alias) else {
            return;
        };
        state
            .attempts
            .retain(|(s, f, _)| *s != session || *f != fetch);
        if !state.retiring || state.enabled(&id) || state.held.values().any(|(p, _, _)| *p == id) {
            return;
        }
        if let Some(runtime) = &state.runtime {
            let router = self.clone();
            runtime.spawn(async move {
                let _ = router.refresh().await;
            });
        }
    }

    fn automatic(self: &Arc<Self>, alias: u64, p: Pending, action: &'static str, args: Value) {
        let router = self.clone();
        let Some(runtime) = self.state.lock().unwrap().runtime.clone() else {
            return;
        };
        runtime.spawn(async move {
            let _ = router
                .send(alias, p, action, args, BrowserInner::command_timeout(None))
                .await;
        });
    }

    async fn send(
        self: &Arc<Self>,
        alias: u64,
        p: Pending,
        action: &str,
        mut args: Value,
        timeout: Duration,
    ) -> RwResult<()> {
        let (page, auth) = {
            let state = self.state.lock().unwrap();
            if !state.live(&p.page) || !state.held.contains_key(&alias) {
                return Ok(());
            }
            (state.pages[&*p.page].0.clone(), state.auth.is_some())
        };
        let Some(page) = page.upgrade() else {
            return Ok(());
        };
        let client = &page.browser.client;
        let (method, mut params, marker) = match action {
            "preflight" => (
                "Fetch.fulfillRequest",
                preflight_response(&p.fetch, &p.headers),
                "",
            ),
            "favicon" => ("Fetch.failRequest", json!({"errorReason":"Aborted"}), ""),
            "abort" => ("Fetch.failRequest", args, "_wasAborted"),
            "fulfill" => {
                args["responsePhrase"] =
                    json!(phrase(args["responseCode"].as_u64().unwrap_or_default()));
                if let Some(headers) = args["responseHeaders"].as_array_mut() {
                    split_cookies(headers);
                }
                if !p.internal {
                    let origin = p
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("origin"))
                        .map(|(_, v)| v.as_str());
                    if let Some(headers) = args["responseHeaders"].as_array_mut() {
                        add_fulfill_cors_headers(
                            p.plan["url"].as_str().unwrap_or(&p.url),
                            origin,
                            headers,
                        );
                    }
                }
                ("Fetch.fulfillRequest", args, "_wasFulfilled")
            }
            _ => {
                let mut params = p.plan;
                if let Some(headers) =
                    continue_headers(&p.headers, params["headers"].as_array().map(Vec::as_slice))
                {
                    params["headers"] = headers;
                }
                if let Some(handle) = &p.handle {
                    if p.redirect {
                        handle.route_plan(&params);
                    }
                }
                (
                    "Fetch.continueRequest",
                    params,
                    if action == "continue" {
                        "_wasContinued"
                    } else {
                        ""
                    },
                )
            }
        };
        params["requestId"] = json!(p.fetch);
        #[cfg(feature = "python")]
        if let Some(handle) = p.handle.as_ref().filter(|_| !p.internal) {
            handle.record_decision(
                marker,
                if method == "Fetch.continueRequest" {
                    &params
                } else {
                    &Value::Null
                },
            );
        }
        #[cfg(not(feature = "python"))]
        let _ = marker;
        let keep = p.handle.is_some()
            && method == "Fetch.continueRequest"
            && (auth || params["headers"].is_array());
        let current = client
            .event_log
            .lock()
            .unwrap()
            .documents
            .network_owner(&p.session.id)
            .is_some_and(|o| o.key == p.session);
        if !current
            || page.has_ended()
            || page.lifecycle.is_closing_or_closed()
            || page.browser.lifecycle.is_closing_or_closed()
        {
            self.cancel(alias);
            return Ok(());
        }
        let result = client
            .send(method, params, Some(&p.session.id), timeout)
            .await;
        if !keep || result.is_err() {
            self.cancel(alias);
        }
        match result {
            Err(e)
                if !gone(&e)
                    && client.is_connected()
                    && !page.has_ended()
                    && !page.lifecycle.is_closing_or_closed() =>
            {
                Err(e)
            }
            _ => Ok(()),
        }
    }
}

fn phrase(code: u64) -> &'static str {
    use tokio_tungstenite::tungstenite::http::StatusCode;
    match code {
        103 => "Early Hints",
        306 => "Switch Proxy",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        418 => "I'm a teapot",
        422 => "Unprocessable Entity",
        _ => u16::try_from(code)
            .ok()
            .and_then(|n| StatusCode::from_u16(n).ok())
            .and_then(|s| s.canonical_reason())
            .unwrap_or("Unknown"),
    }
}

fn split_cookies(headers: &mut Vec<Value>) {
    let split = |h: &Value| {
        h["name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case("set-cookie"))
            && h["value"].as_str().is_some_and(|v| v.contains('\n'))
    };
    if !headers.iter().any(split) {
        return;
    }
    for header in std::mem::take(headers) {
        if split(&header) {
            headers.extend(
                header["value"]
                    .as_str()
                    .unwrap()
                    .lines()
                    .map(|v| json!({"name":"set-cookie","value":v})),
            );
        } else {
            headers.push(header);
        }
    }
}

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
    let Ok(url) = url::Url::parse(request_url) else {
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
