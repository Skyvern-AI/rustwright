//! HTTP request routing for the language bindings.
//!
//! A [`RustwrightRouteSession`] pauses the requests of one page with `Fetch.enable` and hands
//! the paused requests to the binding. It costs nothing until the binding sets a route: no
//! `Fetch.enable`, no event subscription and no task. The URL globs are compiled one time,
//! when the binding sets the routes, and matched here. A request that matches no glob, when
//! the binding has no other kind of route, is continued here, without a call into the binding.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use base64::Engine;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};
use tokio::task::{AbortHandle, JoinSet};

use super::{
    page_end_from_cdp, BrowserInner, CdpClient, PageInner, RustwrightPage, RwError, RwResult,
};

/// Paused requests that wait for the binding. A full queue holds back the listener, and so
/// the browser, which is the backpressure. The binding reads the queue without waiting.
const REQUEST_QUEUE: usize = 1024;

const BASE64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// A node of a compiled URL glob. The rules are those of Playwright, and they are the rules
/// of the JavaScript `globToRegExp()` of the Node package, which this matcher replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Literal(String),
    /// `*`: any run of characters except `/`.
    Segment,
    /// `**`, not followed by `/`: any run of characters except a line terminator.
    Any,
    /// `**/` after a `/`: nothing, or a run of one or more characters that ends in `/`.
    OptionalSegments,
    /// `**/` after another character: any run that ends in `/`.
    AnyThenSlash,
    /// `{a,b}`: one of the alternatives. A group has no group inside.
    Group(Vec<Vec<Token>>),
}

/// A URL glob that was compiled one time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobPattern {
    tokens: Vec<Token>,
}

fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn push_literal(tokens: &mut Vec<Token>, character: char) {
    if let Some(Token::Literal(text)) = tokens.last_mut() {
        text.push(character);
    } else {
        tokens.push(Token::Literal(character.to_string()));
    }
}

fn invalid_glob(glob: &str, reason: &str) -> RwError {
    let quoted = serde_json::to_string(glob).unwrap_or_else(|_| glob.to_string());
    RwError::Message(format!("Invalid glob pattern {quoted}: {reason}"))
}

impl GlobPattern {
    /// Compiles a glob. `*` matches inside one path segment and `**` matches across
    /// segments. `{a,b}` matches one of its parts, and a group cannot contain a group. A
    /// backslash makes the next character literal. Each other character is literal.
    pub fn compile(glob: &str) -> RwResult<Self> {
        let characters: Vec<char> = glob.chars().collect();
        let mut tokens: Vec<Token> = Vec::new();
        let mut group: Option<Vec<Vec<Token>>> = None;
        let mut index = 0;
        while index < characters.len() {
            let character = characters[index];
            let in_group = group.is_some();
            let target = match group
                .as_mut()
                .and_then(|alternatives| alternatives.last_mut())
            {
                Some(alternative) => alternative,
                None => &mut tokens,
            };
            if character == '\\' && index + 1 < characters.len() {
                index += 1;
                push_literal(target, characters[index]);
            } else if character == '*' {
                let before = index.checked_sub(1).map(|previous| characters[previous]);
                let mut stars = 1;
                while characters.get(index + 1) == Some(&'*') {
                    stars += 1;
                    index += 1;
                }
                if stars == 1 {
                    target.push(Token::Segment);
                } else if characters.get(index + 1) != Some(&'/') {
                    target.push(Token::Any);
                } else {
                    target.push(if before == Some('/') {
                        Token::OptionalSegments
                    } else {
                        Token::AnyThenSlash
                    });
                    index += 1;
                }
            } else if character == '{' {
                if in_group {
                    return Err(invalid_glob(glob, "nested '{' is not supported"));
                }
                group = Some(vec![Vec::new()]);
            } else if character == '}' {
                let Some(alternatives) = group.take() else {
                    return Err(invalid_glob(glob, "unmatched '}'"));
                };
                tokens.push(Token::Group(alternatives));
            } else if character == ',' && in_group {
                if let Some(alternatives) = group.as_mut() {
                    alternatives.push(Vec::new());
                }
            } else {
                push_literal(target, character);
            }
            index += 1;
        }
        if group.is_some() {
            return Err(invalid_glob(glob, "unmatched '{'"));
        }
        Ok(Self { tokens })
    }

    /// True when the whole text matches.
    pub fn is_match(&self, text: &str) -> bool {
        matches_sequence(&self.tokens, text, &mut str::is_empty)
    }
}

/// Matches `tokens` at the start of `text`, and then calls `rest` with what is left. The
/// continuation lets a run or a group try each way that it can end.
fn matches_sequence(tokens: &[Token], text: &str, rest: &mut dyn FnMut(&str) -> bool) -> bool {
    let Some((first, tail)) = tokens.split_first() else {
        return rest(text);
    };
    match first {
        Token::Literal(literal) => text
            .strip_prefix(literal.as_str())
            .is_some_and(|left| matches_sequence(tail, left, rest)),
        Token::Segment => matches_run(text, |c| c != '/', 0, None, tail, rest),
        Token::Any => matches_run(text, |c| !is_line_terminator(c), 0, None, tail, rest),
        Token::OptionalSegments => {
            matches_sequence(tail, text, rest)
                || matches_run(text, |c| !is_line_terminator(c), 1, Some('/'), tail, rest)
        }
        Token::AnyThenSlash => {
            matches_run(text, |c| !is_line_terminator(c), 0, Some('/'), tail, rest)
        }
        Token::Group(alternatives) => alternatives.iter().any(|alternative| {
            matches_sequence(alternative, text, &mut |left| {
                matches_sequence(tail, left, rest)
            })
        }),
    }
}

/// Matches a run of at least `minimum` characters that satisfy `allowed`, then `terminator`
/// when there is one, then `tail`. Tries each length of the run.
fn matches_run(
    text: &str,
    allowed: impl Fn(char) -> bool,
    minimum: usize,
    terminator: Option<char>,
    tail: &[Token],
    rest: &mut dyn FnMut(&str) -> bool,
) -> bool {
    let mut offset = 0;
    let mut length = 0;
    loop {
        if length >= minimum {
            let left = &text[offset..];
            let after_terminator = match terminator {
                Some(terminator) => left.strip_prefix(terminator),
                None => Some(left),
            };
            if after_terminator.is_some_and(|left| matches_sequence(tail, left, rest)) {
                return true;
            }
        }
        let Some(next) = text[offset..].chars().next() else {
            return false;
        };
        if !allowed(next) {
            return false;
        }
        offset += next.len_utf8();
        length += 1;
    }
}

/// One route of the binding. A route with a glob is matched here. A route without one, for
/// example a regular expression or a function, is matched by the binding.
#[derive(Debug, Clone)]
pub struct RouteSpec {
    pub id: u32,
    pub glob: Option<String>,
}

#[derive(Debug, Default)]
struct RouteTable {
    globs: Vec<(u32, GlobPattern)>,
    has_dynamic: bool,
}

impl RouteTable {
    fn compile(routes: &[RouteSpec]) -> RwResult<Self> {
        let mut table = Self::default();
        for route in routes {
            match &route.glob {
                Some(glob) => table.globs.push((route.id, GlobPattern::compile(glob)?)),
                None => table.has_dynamic = true,
            }
        }
        Ok(table)
    }

    fn matching(&self, url: &str) -> Vec<u32> {
        self.globs
            .iter()
            .filter(|(_, pattern)| pattern.is_match(url))
            .map(|(id, _)| *id)
            .collect()
    }
}

/// A request that the page paused and that the binding must answer with one call of
/// [`RustwrightRouteSession::fulfill`], [`RustwrightRouteSession::continue_request`] or
/// [`RustwrightRouteSession::fail`].
#[derive(Debug, Clone)]
pub struct RoutedRequest {
    pub id: String,
    pub network_id: Option<String>,
    pub frame_id: Option<String>,
    pub resource_type: String,
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub post_data: Option<Vec<u8>>,
    /// The ids of the routes with a glob that match the URL.
    pub matched: Vec<u32>,
}

/// What `Route.continue()` changes in the request.
#[derive(Debug, Default, Clone)]
pub struct ContinueOverrides {
    pub url: Option<String>,
    pub method: Option<String>,
    pub headers: Option<Vec<(String, String)>>,
    pub post_data: Option<Vec<u8>>,
}

fn header_entries(headers: &[(String, String)]) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect(),
    )
}

pub(crate) fn fulfill_params(
    request_id: &str,
    status: i64,
    headers: Value,
    body_base64: &str,
    phrase: Option<&str>,
) -> Value {
    let mut params = json!({
        "requestId": request_id,
        "responseCode": status,
        "responseHeaders": headers,
        "body": body_base64,
    });
    if let Some(phrase) = phrase {
        params["responsePhrase"] = Value::String(phrase.to_string());
    }
    params
}

pub(crate) fn continue_params(
    request_id: &str,
    url: Option<&str>,
    method: Option<&str>,
    headers: Option<Value>,
    post_data_base64: Option<&str>,
) -> Value {
    let mut params = json!({ "requestId": request_id });
    if let Some(url) = url {
        params["url"] = Value::String(url.to_string());
    }
    if let Some(method) = method {
        params["method"] = Value::String(method.to_string());
    }
    if let Some(headers) = headers {
        params["headers"] = headers;
    }
    if let Some(post_data_base64) = post_data_base64 {
        params["postData"] = Value::String(post_data_base64.to_string());
    }
    params
}

pub(crate) fn fail_params(request_id: &str, error_reason: &str) -> Value {
    json!({ "requestId": request_id, "errorReason": error_reason })
}

/// The post data of a paused request. Chrome gives the bytes as base64 entries, and the text
/// of the data for a body that is text.
fn post_data_of(request: &mut Value) -> Option<Vec<u8>> {
    if let Some(entries) = request.get("postDataEntries").and_then(Value::as_array) {
        let mut bytes = Vec::new();
        let mut found = false;
        for entry in entries {
            let Some(encoded) = entry.get("bytes").and_then(Value::as_str) else {
                continue;
            };
            let Ok(decoded) = BASE64.decode(encoded) else {
                continue;
            };
            found = true;
            bytes.extend_from_slice(&decoded);
        }
        if found {
            return Some(bytes);
        }
    }
    match request.get_mut("postData").map(Value::take) {
        Some(Value::String(text)) => Some(text.into_bytes()),
        _ => None,
    }
}

fn string_field(object: &mut Value, key: &str) -> Option<String> {
    match object.get_mut(key).map(Value::take) {
        Some(Value::String(text)) => Some(text),
        _ => None,
    }
}

/// Reads a `Fetch.requestPaused` event of the page. The strings move out of the event.
fn paused_request(event: &mut Value) -> Option<RoutedRequest> {
    let params = event.get_mut("params")?;
    let id = string_field(params, "requestId")?;
    let network_id = string_field(params, "networkId");
    let frame_id = string_field(params, "frameId");
    let resource_type = string_field(params, "resourceType").unwrap_or_default();
    let request = params.get_mut("request")?;
    let url = string_field(request, "url")?;
    let method = string_field(request, "method").unwrap_or_default();
    let headers = match request.get_mut("headers").map(Value::take) {
        Some(Value::Object(map)) => map
            .into_iter()
            .filter_map(|(name, value)| match value {
                Value::String(value) => Some((name, value)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let post_data = post_data_of(request);
    Some(RoutedRequest {
        id,
        network_id,
        frame_id,
        resource_type,
        url,
        method,
        headers,
        post_data,
        matched: Vec::new(),
    })
}

struct Listener {
    abort: AbortHandle,
    table: Arc<RwLock<Arc<RouteTable>>>,
}

/// The routing of one page. Created by [`RustwrightPage::route_session`].
pub struct RustwrightRouteSession {
    page: Arc<PageInner>,
    /// `None` until the first routes, and after `close()`. The lock also orders the calls of
    /// `set_routes()` and `close()`.
    listener: tokio::sync::Mutex<Option<Listener>>,
    /// True while this session has `Fetch` enabled. `Drop` reads it.
    fetch_enabled: AtomicBool,
    requests: tokio::sync::Mutex<mpsc::Receiver<RoutedRequest>>,
    /// The only sender moves into the listener task, so the queue ends with that task.
    sender: Mutex<Option<mpsc::Sender<RoutedRequest>>>,
}

impl RustwrightPage {
    /// Starts the routing of this page. It does nothing to the page until `set_routes()`.
    pub fn route_session(&self) -> RustwrightRouteSession {
        let (sender, requests) = mpsc::channel(REQUEST_QUEUE);
        RustwrightRouteSession {
            page: Arc::clone(&self.inner),
            listener: tokio::sync::Mutex::new(None),
            fetch_enabled: AtomicBool::new(false),
            requests: tokio::sync::Mutex::new(requests),
            sender: Mutex::new(Some(sender)),
        }
    }
}

impl RustwrightRouteSession {
    fn client(&self) -> &Arc<CdpClient> {
        &self.page.browser.client
    }

    /// Sets the routes. The first call with routes pauses the requests of the page, and the
    /// call returns when the browser has accepted that. Each later call replaces the routes.
    /// A glob that does not compile is an error, and the earlier routes stay.
    pub async fn set_routes(&self, routes: &[RouteSpec]) -> RwResult<()> {
        let table = Arc::new(RouteTable::compile(routes)?);
        let mut listener = self.listener.lock().await;
        if let Some(listener) = listener.as_ref() {
            *listener
                .table
                .write()
                .unwrap_or_else(PoisonError::into_inner) = table;
            return Ok(());
        }
        // A session that was closed does not start again.
        let Some(sender) = self
            .sender
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return Err(RwError::Closed);
        };
        let shared = Arc::new(RwLock::new(table));
        // The subscription starts before `Fetch.enable`, so no paused request is missed.
        let events = self.client().subscribe();
        let abort = spawn_listener(&self.page, events, Arc::clone(&shared), sender);
        let enabled = self
            .client()
            .send(
                "Fetch.enable",
                json!({ "patterns": [{ "urlPattern": "*" }] }),
                Some(&self.page.session_id),
                BrowserInner::command_timeout(None),
            )
            .await;
        if let Err(error) = enabled {
            abort.abort();
            return Err(error);
        }
        self.fetch_enabled.store(true, Ordering::Release);
        *listener = Some(Listener {
            abort,
            table: shared,
        });
        Ok(())
    }

    /// The next request that the binding must answer. `None` when the routing ended: after
    /// `close()`, and when the page or the browser closed. A session does not start again
    /// after it ended.
    pub async fn next(&self) -> Option<RoutedRequest> {
        self.requests.lock().await.recv().await
    }

    pub async fn fulfill(
        &self,
        request_id: &str,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
        phrase: Option<&str>,
        timeout_ms: Option<f64>,
    ) -> RwResult<()> {
        let params = fulfill_params(
            request_id,
            i64::from(status),
            header_entries(headers),
            &BASE64.encode(body),
            phrase,
        );
        self.send("Fetch.fulfillRequest", params, timeout_ms).await
    }

    pub async fn continue_request(
        &self,
        request_id: &str,
        overrides: &ContinueOverrides,
        timeout_ms: Option<f64>,
    ) -> RwResult<()> {
        let params = continue_params(
            request_id,
            overrides.url.as_deref(),
            overrides.method.as_deref(),
            overrides.headers.as_deref().map(header_entries),
            overrides
                .post_data
                .as_deref()
                .map(|bytes| BASE64.encode(bytes))
                .as_deref(),
        );
        self.send("Fetch.continueRequest", params, timeout_ms).await
    }

    pub async fn fail(
        &self,
        request_id: &str,
        error_reason: &str,
        timeout_ms: Option<f64>,
    ) -> RwResult<()> {
        let params = fail_params(request_id, error_reason);
        self.send("Fetch.failRequest", params, timeout_ms).await
    }

    async fn send(&self, method: &str, params: Value, timeout_ms: Option<f64>) -> RwResult<()> {
        self.client()
            .send(
                method,
                params,
                Some(&self.page.session_id),
                BrowserInner::command_timeout(timeout_ms),
            )
            .await?;
        Ok(())
    }

    /// Stops the routing: the page no longer pauses requests, and `next()` returns `None`
    /// when the requests that are queued have been read.
    pub async fn close(&self) -> RwResult<()> {
        let mut listener = self.listener.lock().await;
        // Without routes there is no listener, and this ends the queue.
        self.sender
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(listener) = listener.take() else {
            return Ok(());
        };
        listener.abort.abort();
        self.fetch_enabled.store(false, Ordering::Release);
        self.client()
            .send(
                "Fetch.disable",
                json!({}),
                Some(&self.page.session_id),
                BrowserInner::command_timeout(None),
            )
            .await?;
        Ok(())
    }
}

impl Drop for RustwrightRouteSession {
    fn drop(&mut self) {
        // A session that is dropped with routes must not leave the page with paused requests.
        let Some(listener) = self.listener.get_mut().take() else {
            return;
        };
        listener.abort.abort();
        if !self.fetch_enabled.swap(false, Ordering::AcqRel) {
            return;
        }
        let client = Arc::clone(self.client());
        let session_id = self.page.session_id.clone();
        self.page.browser.runtime.handle().spawn(async move {
            // The page can be gone already. Then there is nothing to disable.
            let _ = client
                .send(
                    "Fetch.disable",
                    json!({}),
                    Some(&session_id),
                    BrowserInner::command_timeout(None),
                )
                .await;
        });
    }
}

/// Reads the events of the browser, and for each paused request of the page: continues it
/// here when no route of the binding can match, or queues it for the binding. Ends, and so
/// ends the queue, when the page or the browser ends.
fn spawn_listener(
    page: &Arc<PageInner>,
    mut events: broadcast::Receiver<Value>,
    table: Arc<RwLock<Arc<RouteTable>>>,
    sender: mpsc::Sender<RoutedRequest>,
) -> AbortHandle {
    let client = Arc::clone(&page.browser.client);
    let session_id = page.session_id.clone();
    let runtime = page.browser.runtime.handle().clone();
    let page = Arc::downgrade(page);
    let mut alive = client.alive_tx.subscribe();
    let task = runtime.spawn(async move {
        // The answers of the requests that this task continues. Dropping the set with the task
        // aborts the waits.
        let mut continues = JoinSet::new();
        while *alive.borrow() {
            let received = tokio::select! {
                event = events.recv() => event,
                // A continue that is done. The browser can refuse it when the request is gone
                // already, and then there is nothing left to do for that request.
                Some(_) = continues.join_next(), if !continues.is_empty() => continue,
                changed = alive.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    continue;
                }
            };
            let mut event = match received {
                Ok(event) => event,
                // Events were dropped. A paused request among them stays paused, as it does
                // for the Python listener, because the browser does not send it again.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            };
            let method = event
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if method != "Fetch.requestPaused" {
                if method.starts_with("Target.") || method.starts_with("Inspector.") {
                    let ended = page
                        .upgrade()
                        .is_none_or(|page| page_end_from_cdp(&page, &event).is_some());
                    if ended {
                        break;
                    }
                }
                continue;
            }
            if event.get("sessionId").and_then(Value::as_str) != Some(session_id.as_str()) {
                continue;
            }
            let Some(mut request) = paused_request(&mut event) else {
                continue;
            };
            let routes = Arc::clone(&table.read().unwrap_or_else(PoisonError::into_inner));
            request.matched = routes.matching(&request.url);
            if request.matched.is_empty() && !routes.has_dynamic {
                // The command is queued now, and the set waits for its answer. Waiting here
                // would hold back the next paused request for one round trip.
                let queued = client.enqueue(
                    "Fetch.continueRequest",
                    continue_params(&request.id, None, None, None, None),
                    Some(&session_id),
                    BrowserInner::command_timeout(None),
                );
                match queued {
                    Ok(queued) => {
                        continues.spawn(queued.wait());
                        continue;
                    }
                    Err(_) => break,
                }
            }
            if sender.send(request).await.is_err() {
                break;
            }
        }
    });
    task.abort_handle()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(glob: &str, url: &str) -> bool {
        GlobPattern::compile(glob).unwrap().is_match(url)
    }

    #[test]
    fn literal_and_segment_stars() {
        assert!(matches("http://example.com/a", "http://example.com/a"));
        assert!(!matches("http://example.com/a", "http://example.com/a/"));
        assert!(matches("http://example.com/*", "http://example.com/a"));
        assert!(!matches("http://example.com/*", "http://example.com/a/b"));
        assert!(matches("http://example.com/a*", "http://example.com/abc"));
        assert!(matches(
            "http://example.com/a?b=1",
            "http://example.com/a?b=1"
        ));
    }

    #[test]
    fn double_star_crosses_segments() {
        assert!(matches("**", "http://example.com/a/b?x=1"));
        assert!(matches("**/*.js", "https://example.com/path/x/y/app.js"));
        assert!(matches("**/*.js", "https://example.com/app.js"));
        assert!(!matches("**/*.js", "https://example.com/app.css"));
        assert!(matches(
            "http://example.com/a/**",
            "http://example.com/a/b/c"
        ));
    }

    #[test]
    fn double_star_slash_forms() {
        // `/**/` also matches one slash.
        assert!(matches(
            "http://example.com/a/**/b",
            "http://example.com/a/b"
        ));
        assert!(matches(
            "http://example.com/a/**/b",
            "http://example.com/a/x/y/b"
        ));
        assert!(!matches(
            "http://example.com/a/**/b",
            "http://example.com/a/b/c"
        ));
        assert!(matches("**/b", "http://example.com/b"));
    }

    #[test]
    fn groups_and_escapes() {
        assert!(matches("http://example.com/{a,b}", "http://example.com/a"));
        assert!(matches("http://example.com/{a,b}", "http://example.com/b"));
        assert!(!matches("http://example.com/{a,b}", "http://example.com/c"));
        assert!(matches("**/{a,b}.js", "http://example.com/x/b.js"));
        assert!(matches(
            "http://example.com/a\\*b",
            "http://example.com/a*b"
        ));
        assert!(!matches(
            "http://example.com/a\\*b",
            "http://example.com/axb"
        ));
        assert!(matches("a,b", "a,b"));
    }

    #[test]
    fn a_run_does_not_cross_a_line_terminator() {
        assert!(!matches("a**b", "a\nb"));
        assert!(matches("a*b", "a\nb"));
    }

    #[test]
    fn invalid_globs_fail_with_the_message_of_the_node_package() {
        for (glob, reason) in [
            ("**/{a,{b}}", "nested '{' is not supported"),
            ("**/a}", "unmatched '}'"),
            ("**/{a", "unmatched '{'"),
        ] {
            let error = GlobPattern::compile(glob).unwrap_err().to_string();
            assert_eq!(
                error,
                format!(
                    "Invalid glob pattern {}: {reason}",
                    serde_json::to_string(glob).unwrap()
                )
            );
        }
    }

    #[test]
    fn a_table_reports_the_glob_routes_that_match() {
        let table = RouteTable::compile(&[
            RouteSpec {
                id: 1,
                glob: Some("**/*.js".to_string()),
            },
            RouteSpec { id: 2, glob: None },
            RouteSpec {
                id: 3,
                glob: Some("**/*.css".to_string()),
            },
        ])
        .unwrap();
        assert!(table.has_dynamic);
        assert_eq!(table.matching("http://example.com/app.js"), vec![1]);
        assert!(table.matching("http://example.com/app.png").is_empty());
    }

    #[test]
    fn a_paused_request_event_becomes_a_routed_request() {
        let mut event = json!({
            "method": "Fetch.requestPaused",
            "sessionId": "s",
            "params": {
                "requestId": "interception-1",
                "networkId": "net-1",
                "frameId": "frame-1",
                "resourceType": "Fetch",
                "request": {
                    "url": "http://example.com/api",
                    "method": "POST",
                    "headers": { "Content-Type": "application/json" },
                    "postData": "{\"a\":1}"
                }
            }
        });
        let request = paused_request(&mut event).unwrap();
        assert_eq!(request.url, "http://example.com/api");
        assert_eq!(request.id, "interception-1");
        assert_eq!(request.network_id.as_deref(), Some("net-1"));
        assert_eq!(request.resource_type, "Fetch");
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.headers,
            vec![("Content-Type".to_string(), "application/json".to_string())]
        );
        assert_eq!(request.post_data.as_deref(), Some(&b"{\"a\":1}"[..]));
    }

    #[test]
    fn post_data_entries_win_over_the_text() {
        let mut request = json!({
            "postData": "lossy",
            "postDataEntries": [{ "bytes": "AAH/" }, { "bytes": "Ag==" }]
        });
        assert_eq!(post_data_of(&mut request), Some(vec![0, 1, 255, 2]));
    }

    use super::super::RustwrightNavigationHarness;
    use std::time::Duration;

    fn paused_event(request_id: &str, url: &str) -> Value {
        json!({
            "method": "Fetch.requestPaused",
            "sessionId": "page-session",
            "params": {
                "requestId": request_id,
                "networkId": "net",
                "frameId": "frame",
                "resourceType": "Script",
                "request": { "url": url, "method": "GET", "headers": {} }
            }
        })
    }

    /// The commands that the engine sends for a page with routes: one `Fetch.enable` for the
    /// first routes, one answer for each paused request, nothing to change the routes, and
    /// one `Fetch.disable` at the end. A page with no routes sends nothing.
    #[test]
    fn routing_sends_one_command_for_each_step() {
        let mut harness = RustwrightNavigationHarness::new(64);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let session = Arc::new(harness.page().route_session());
        let glob = |id, glob: &str| RouteSpec {
            id,
            glob: Some(glob.to_string()),
        };

        let routes = vec![glob(1, "**/*.js")];
        let setting = {
            let session = Arc::clone(&session);
            runtime.spawn(async move { session.set_routes(&routes).await })
        };
        let enable = harness.next_command("Fetch.enable");
        assert_eq!(
            enable["params"],
            json!({ "patterns": [{ "urlPattern": "*" }] })
        );
        harness.reply(&enable, json!({}));
        runtime.block_on(setting).unwrap().unwrap();

        // A request that no glob matches is continued by the engine. The binding sees nothing.
        harness.emit(paused_event("png", "http://a.test/logo.png"));
        let continued = harness.next_command("Fetch.continueRequest");
        assert_eq!(continued["params"], json!({ "requestId": "png" }));
        harness.reply(&continued, json!({}));
        let nothing = runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(50), session.next()).await
        });
        assert!(
            nothing.is_err(),
            "the binding got a request that no route matches"
        );

        // A request that a glob matches goes to the binding, and its answer is one command.
        harness.emit(paused_event("js", "http://a.test/app.js"));
        let request = runtime.block_on(session.next()).unwrap();
        assert_eq!(
            (request.id.as_str(), request.matched.as_slice()),
            ("js", &[1][..])
        );
        let answering = {
            let session = Arc::clone(&session);
            runtime.spawn(async move {
                session
                    .fulfill(
                        "js",
                        200,
                        &[("a".to_string(), "b".to_string())],
                        b"x",
                        Some("OK"),
                        None,
                    )
                    .await
            })
        };
        let fulfill = harness.next_command("Fetch.fulfillRequest");
        assert_eq!(fulfill["params"]["requestId"], "js");
        assert_eq!(fulfill["params"]["body"], "eA==");
        harness.reply(&fulfill, json!({}));
        runtime.block_on(answering).unwrap().unwrap();

        // New routes are a change of the table. The next command is the `Fetch.disable`.
        let routes = vec![glob(1, "**/*.js"), glob(2, "**/*.css")];
        runtime.block_on(session.set_routes(&routes)).unwrap();
        harness.emit(paused_event("css", "http://a.test/app.css"));
        let request = runtime.block_on(session.next()).unwrap();
        assert_eq!(request.matched, vec![2]);
        let closing = {
            let session = Arc::clone(&session);
            runtime.spawn(async move { session.close().await })
        };
        let disable = harness.next_command("Fetch.disable");
        harness.reply(&disable, json!({}));
        runtime.block_on(closing).unwrap().unwrap();
        assert!(runtime.block_on(session.next()).is_none());
    }

    #[test]
    fn a_route_without_a_glob_sends_each_request_to_the_binding() {
        let mut harness = RustwrightNavigationHarness::new(64);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let session = Arc::new(harness.page().route_session());
        let routes = vec![RouteSpec { id: 7, glob: None }];
        let setting = {
            let session = Arc::clone(&session);
            runtime.spawn(async move { session.set_routes(&routes).await })
        };
        harness.reply_next("Fetch.enable", json!({}));
        runtime.block_on(setting).unwrap().unwrap();
        harness.emit(paused_event("any", "http://a.test/x"));
        let request = runtime.block_on(session.next()).unwrap();
        assert_eq!(request.id, "any");
        assert!(request.matched.is_empty());
    }

    #[test]
    fn a_glob_that_does_not_compile_sends_no_command() {
        let harness = RustwrightNavigationHarness::new(64);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let session = harness.page().route_session();
        let routes = vec![RouteSpec {
            id: 1,
            glob: Some("**/{a".to_string()),
        }];
        let error = runtime.block_on(session.set_routes(&routes)).unwrap_err();
        assert!(error.to_string().contains("unmatched '{'"));
    }

    #[test]
    fn the_command_parameters_keep_the_shape_of_the_python_binding() {
        assert_eq!(
            fulfill_params("r", 200, json!([]), "Ym9keQ==", Some("OK")),
            json!({
                "requestId": "r",
                "responseCode": 200,
                "responseHeaders": [],
                "body": "Ym9keQ==",
                "responsePhrase": "OK"
            })
        );
        assert_eq!(
            continue_params(
                "r",
                Some("http://a/"),
                Some("PUT"),
                Some(json!([])),
                Some("eA==")
            ),
            json!({
                "requestId": "r",
                "url": "http://a/",
                "method": "PUT",
                "headers": [],
                "postData": "eA=="
            })
        );
        assert_eq!(
            continue_params("r", None, None, None, None),
            json!({ "requestId": "r" })
        );
        assert_eq!(
            fail_params("r", "Failed"),
            json!({ "requestId": "r", "errorReason": "Failed" })
        );
    }
}
