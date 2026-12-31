use super::*;
use crate::{
    cookies::request as cookies,
    http::{basic, values, Client},
    CancelToken, ContextInner, OperationDeadline,
};
use rustls::{
    AlertDescription::NoRenegotiation, Error as TlsError,
    PeerMisbehaved::TooManyRenegotiationRequests,
};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

#[derive(Clone, Debug, serde::Deserialize, PartialEq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
    pub origin: Option<String>,
    pub send: Option<String>,
}

#[derive(Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct Options {
    pub base_url: Option<String>,
    pub user_agent: Option<String>,
    pub headers: Headers,
    pub credentials: Vec<Credentials>,
    pub proxy: Option<ProxyOptions>,
    pub ignore_https_errors: bool,
    pub fail_on_status_code: bool,
    pub max_redirects: Option<usize>,
    pub timeout_ms: Option<f64>,
}

pub type ProxySelector = Arc<dyn Fn(&Url) -> Option<ProxyOptions> + Send + Sync>;

pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub query: RequestQuery,
    pub body: RequestBody,
    pub timeout_ms: Option<f64>,
    pub ignore_https_errors: Option<bool>,
    pub fail_on_status_code: Option<bool>,
    pub max_redirects: Option<usize>,
    pub max_retries: usize,
    pub fallback_proxy: Option<ProxySelector>,
}

#[derive(Clone)]
pub struct Hop {
    pub method: String,
    pub url: String,
    pub request_headers: Headers,
    pub request_size: usize,
    /// Decoded bytes. Redirect and login responses stop at the head.
    pub response_size: Option<usize>,
    pub status: u16,
    pub reason: String,
    pub version: u8,
    pub headers: Headers,
    pub meta: Metadata,
}

pub struct Response {
    pub hop: Hop,
    pub log: Vec<String>,
    pub(super) data: Arc<Body>,
}

impl Response {
    pub fn body(&self) -> Option<Arc<Vec<u8>>> {
        self.data.body()
    }
    pub fn dispose(&self) {
        self.data.dispose();
    }
}

pub(super) struct Body {
    bytes: Mutex<Option<Arc<Vec<u8>>>>,
    owner: Weak<Mutex<State>>,
}

impl Body {
    pub(super) fn body(&self) -> Option<Arc<Vec<u8>>> {
        self.bytes.lock().unwrap().clone()
    }
    pub(super) fn dispose(&self) {
        if self.bytes.lock().unwrap().take().is_none() {
            return;
        }
        if let Some(owner) = self.owner.upgrade() {
            let key = self as *const Self as usize;
            owner.lock().unwrap().responses.remove(&key);
        }
    }
}
impl Drop for Body {
    fn drop(&mut self) {
        self.dispose();
    }
}

struct State {
    client: Option<Arc<Client>>,
    reason: Option<String>,
    responses: HashMap<usize, Weak<Body>>,
}

pub type Listener = Arc<dyn Fn(&Hop) + Send + Sync>;

/// One cookie store, TLS session cache and idle pool per API context.
/// Dropping the fetch future cancels an exchange without returning its socket.
pub struct RequestContext {
    options: Options,
    state: Arc<Mutex<State>>,
    closed: CancelToken,
    pub(super) jar: Arc<Mutex<cookies::CookieJar>>,
    pub(super) browser: Option<Arc<ContextInner>>,
    /// Called synchronously after each hop. The headers may contain sensitive values.
    pub listener: Option<Listener>,
}

impl RequestContext {
    pub fn new(options: Options, trust: Trust, identities: Vec<Identity>) -> Self {
        let client = Client::new(trust, identities, None, false);
        Self {
            options,
            state: Arc::new(Mutex::new(State {
                client: Some(Arc::new(client)),
                reason: None,
                responses: HashMap::new(),
            })),
            closed: CancelToken::new(),
            jar: Arc::default(),
            browser: None,
            listener: None,
        }
    }

    pub fn for_browser(
        context: &crate::RustwrightBrowserContext,
        options: Options,
        trust: Trust,
        identities: Vec<Identity>,
    ) -> Self {
        let mut engine = Self::new(options, trust, identities);
        engine.browser = Some(context.inner.clone());
        engine
    }

    pub fn dispose(&self, reason: Option<String>) {
        let mut state = self.state.lock().unwrap();
        let Some(client) = state.client.take() else {
            return;
        };
        state.reason = reason.filter(|s| !s.is_empty());
        self.closed.cancel();
        let responses = std::mem::take(&mut state.responses);
        drop(state);
        client.clear();
        for response in responses.into_values().filter_map(|r| r.upgrade()) {
            response.dispose();
        }
    }

    fn ended(state: &State) -> RwError {
        RwError::ClosedWithReason(
            state
                .reason
                .clone()
                .unwrap_or_else(|| "Request context disposed.".into()),
        )
    }

    async fn disconnected(&self) {
        if let Some(context) = &self.browser {
            let mut alive = context.browser.client.alive_tx.subscribe();
            let mut context_end = context.lifecycle.changed.subscribe();
            let mut browser_end = context.browser.lifecycle.changed.subscribe();
            if !context.lifecycle.is_closing_or_closed()
                && !context.browser.lifecycle.is_closing_or_closed()
            {
                tokio::select! {
                    _ = alive.wait_for(|v| !*v) => (),
                    _ = context_end.changed() => (),
                    _ = browser_end.changed() => (),
                }
            }
        } else {
            std::future::pending::<()>().await;
        }
    }

    pub async fn fetch(&self, request: Request) -> RwResult<Response> {
        let client = {
            let state = self.state.lock().unwrap();
            state.client.clone().ok_or_else(|| Self::ended(&state))?
        };
        let ms = request
            .timeout_ms
            .or(self.options.timeout_ms)
            .unwrap_or(30000.);
        if ms < 0. {
            return Err(RwError::Timeout(0));
        }
        let deadline = (ms != 0.).then(|| {
            OperationDeadline::new(Duration::try_from_secs_f64(ms / 1000.).unwrap_or_default())
        });
        let timeout = async {
            if let Some(limit) = deadline {
                tokio::time::sleep_until(limit.at).await;
            }
        };
        let response = tokio::select! {
            biased;
            _ = self.closed.cancelled() => return Err(Self::ended(&self.state.lock().unwrap())),
            _ = self.disconnected() => return Err(Self::ended(&self.state.lock().unwrap())),
            _ = timeout, if deadline.is_some() => return Err(RwError::Timeout(ms as u64)),
            result = self.execute(&client, request, deadline) => result?,
        };
        let mut state = self.state.lock().unwrap();
        if state.client.is_none() {
            return Err(Self::ended(&state));
        }
        state.responses.insert(
            Arc::as_ptr(&response.data) as usize,
            Arc::downgrade(&response.data),
        );
        Ok(response)
    }

    async fn execute(
        &self,
        client: &Client,
        r: Request,
        deadline: Option<OperationDeadline>,
    ) -> RwResult<Response> {
        let options = &self.options;
        let mut defaults = match &self.browser {
            Some(ctx) => ctx.request_options()?,
            None => options.clone(),
        };
        let ua = defaults
            .user_agent
            .take()
            .unwrap_or_else(|| crate::endpoint::DEFAULT_USER_AGENT.into());
        let mut fields = std::mem::take(&mut defaults.headers);
        fields.extend(r.headers);
        let url = request_url(options.base_url.as_deref(), &r.url, r.query)?;
        let auth = defaults
            .credentials(&url)
            .filter(|c| c.send.as_deref() == Some("always"))
            .map(|c| basic(&c.username, &c.password));
        let files = matches!(r.body, RequestBody::Multipart(_));
        let build = move || prepare_request(url, ua, fields, r.body, auth);
        let mut prepared = if files {
            tokio::task::spawn_blocking(build)
                .await
                .map_err(io::Error::other)??
        } else {
            build()?
        };
        let method = r.method.to_ascii_uppercase();
        let limits = Limits {
            deadline,
            fallback_proxy: r.fallback_proxy,
            redirects: r.max_redirects.or(options.max_redirects).unwrap_or(20),
            insecure: options.ignore_https_errors
                || defaults.ignore_https_errors
                || r.ignore_https_errors.unwrap_or(false),
            fail: r.fail_on_status_code.unwrap_or(options.fail_on_status_code),
            defaults,
        };
        let mut log = Vec::new();
        let mut delay = 250u64;
        for attempt in 0..=r.max_retries {
            match self
                .attempt(client, &method, &mut prepared, &limits, &mut log)
                .await
            {
                Ok((hop, body)) => {
                    return Ok(Response {
                        hop,
                        log,
                        data: Arc::new(Body {
                            bytes: Mutex::new(Some(Arc::new(body))),
                            owner: Arc::downgrade(&self.state),
                        }),
                    })
                }
                Err(RwError::Io(e))
                    if e.kind() == io::ErrorKind::ConnectionReset && attempt < r.max_retries =>
                {
                    log.push(format!(
                        "  Received ECONNRESET, will retry after {delay}ms."
                    ));
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    delay = delay.saturating_mul(2);
                }
                Err(RwError::Io(e)) => {
                    let cause = e.get_ref().and_then(|err| err.downcast_ref::<TlsError>());
                    let message = match cause {
                        Some(
                            TlsError::AlertReceived(NoRenegotiation)
                            | TlsError::PeerMisbehaved(TooManyRenegotiationRequests),
                        ) => "TLS 1.2 renegotiation is not supported".into(),
                        _ if e.kind() == io::ErrorKind::ConnectionReset && attempt > 0 => {
                            format!("Failed after {} attempt(s): {e}", attempt + 1)
                        }
                        _ => e.to_string(),
                    };
                    return Err(io::Error::new(e.kind(), failure(message, &log)).into());
                }
                Err(RwError::Message(message)) => {
                    return Err(RwError::Message(failure(message, &log)))
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }

    async fn attempt(
        &self,
        client: &Client,
        method: &str,
        original: &mut PreparedRequest,
        limits: &Limits,
        log: &mut Vec<String>,
    ) -> RwResult<(Hop, Vec<u8>)> {
        let mut url = original.url.clone();
        let mut method = method.to_string();
        let mut headers = original.headers.clone();
        let mut body = original.body.as_deref().unwrap_or_default();
        let mut redirects = 0;
        loop {
            let mut outgoing = headers.clone();
            if values(&outgoing, "cookie").next().is_none() {
                if let Some(cookie) = self.cookies(&url, &[]).await? {
                    outgoing.push(("cookie".into(), cookie));
                }
            }
            crate::http::url_auth(&url, &mut outgoing)?;
            let mut safe = url.clone();
            let _ = safe.set_username("");
            let _ = safe.set_password(None);
            log.push(format!("→ {method} {safe}"));
            log_headers(log, &outgoing);
            let fallback = limits
                .fallback_proxy
                .as_ref()
                .and_then(|select| select(&url));
            let proxy = limits.defaults.proxy.as_ref().or(fallback.as_ref());
            let mut reply = client
                .send_via(&url, &method, &mut outgoing, body, limits.insecure, proxy)
                .await?;
            let head = &reply.head;
            let status = head.status;
            log.push(format!("← {status} {}", head.reason));
            log_headers(log, &head.headers);
            let mut next = None;
            let mut login = None;
            if !reply.proxy_error {
                let cookies: Vec<_> = values(&head.headers, "set-cookie")
                    .map(str::to_owned)
                    .collect();
                if !cookies.is_empty() {
                    self.cookies(&url, &cookies).await?;
                }
                if status == 401
                    && values(&outgoing, "authorization").next().is_none()
                    && values(&head.headers, "www-authenticate").any(|v| {
                        v.split_ascii_whitespace()
                            .next()
                            .is_some_and(|s| s.eq_ignore_ascii_case("basic"))
                    })
                {
                    login = limits
                        .defaults
                        .credentials(&url)
                        .map(|c| basic(&c.username, &c.password));
                }
                if limits.redirects != 0 && matches!(status, 301 | 302 | 303 | 307 | 308) {
                    if redirects == limits.redirects {
                        return Err(RwError::Message("Max redirect count exceeded".into()));
                    }
                    if let Some(location) = values(&head.headers, "location")
                        .next()
                        .filter(|v| !v.is_empty())
                    {
                        let raw: Vec<_> = location.chars().map(|c| c as u8).collect();
                        next = Some(resolve_url(
                            Some(&url),
                            &String::from_utf8_lossy(&raw),
                            true,
                        )?);
                    }
                }
            }
            // Redirect and challenge bodies need not terminate. Drop their socket.
            let result = if next.is_none() && login.is_none() {
                Some(reply.body().await?)
            } else {
                reply.meta.finish();
                None
            };
            let hop = Hop {
                method: method.clone(),
                url: url.to_string(),
                request_headers: outgoing,
                request_size: body.len(),
                response_size: result.as_ref().map(Vec::len),
                status,
                reason: reply.head.reason.clone(),
                version: reply.head.version,
                headers: reply.head.headers.clone(),
                meta: reply.meta.clone(),
            };
            if let Some(listener) = &self.listener {
                listener(&hop);
            }
            if let Some(bytes) = result {
                if let Some(deadline) = limits.deadline {
                    deadline.remaining()?;
                }
                reply.release(client);
                if limits.fail && !(200..400).contains(&status) {
                    return Err(status_error(&hop, &bytes));
                }
                return Ok((hop, bytes));
            }
            if let Some(auth) = login {
                set_header(&mut headers, "authorization".into(), auth.clone());
                if original.url.origin() == url.origin() {
                    set_header(&mut original.headers, "authorization".into(), auth);
                }
            } else if let Some(target) = next {
                redirects += 1;
                if redirect(
                    &mut headers,
                    &mut method,
                    status,
                    url.origin() != target.origin(),
                ) {
                    body = &[];
                }
                url = target;
            }
        }
    }

    async fn cookies(&self, url: &Url, headers: &[String]) -> RwResult<Option<String>> {
        if headers.is_empty() {
            return match &self.browser {
                Some(ctx) => {
                    let result =
                        storage(ctx, &self.closed, "Storage.getCookies", json!({})).await?;
                    cookies::header(
                        result["cookies"].as_array().into_iter().flatten(),
                        url.as_str(),
                    )
                }
                None => cookies::header(self.jar.lock().unwrap().iter(), url.as_str()),
            };
        }
        let batch = cookies::response_cookies(url.as_str(), headers)?;
        if let Some(ctx) = &self.browser {
            if !batch.is_empty() && !store(ctx, &self.closed, &batch).await? {
                for c in &batch {
                    store(ctx, &self.closed, std::slice::from_ref(c)).await?;
                }
            }
        } else {
            let mut jar = self.jar.lock().unwrap();
            for cookie in batch {
                jar.insert(cookie);
            }
        }
        Ok(None)
    }
}

async fn storage(
    ctx: &ContextInner,
    cancel: &CancelToken,
    name: &str,
    mut params: Value,
) -> RwResult<Value> {
    if let Some(id) = &ctx.context_id {
        params["browserContextId"] = json!(id);
    }
    struct Pending(Arc<crate::CdpWriteState>);
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0.abandon();
        }
    }
    let guard = Pending(Arc::new(crate::CdpWriteState {
        cancelled: Some(cancel.atomic_flag()),
        ..crate::CdpWriteState::new()
    }));
    ctx.browser
        .client
        .enqueue_with_state(name, params, None, Duration::MAX, Some(&guard.0), None)?
        .wait()
        .await
}

async fn store(ctx: &ContextInner, cancel: &CancelToken, cookies: &[Value]) -> RwResult<bool> {
    let params = json!({"cookies":cookies});
    match storage(ctx, cancel, "Storage.setCookies", params).await {
        Err(RwError::Cdp { .. }) => Ok(false),
        result => result.map(|_| true),
    }
}

impl Options {
    fn credentials(&self, url: &Url) -> Option<&Credentials> {
        self.credentials
            .iter()
            .find(|c| c.origin.as_ref().is_none_or(|o| same_origin(o, url)))
    }
}

struct Limits {
    defaults: Options,
    deadline: Option<OperationDeadline>,
    fallback_proxy: Option<ProxySelector>,
    redirects: usize,
    insecure: bool,
    fail: bool,
}

fn redirect(headers: &mut Headers, method: &mut String, status: u16, cross: bool) -> bool {
    let drop_body = matches!(status, 301 | 302) && method == "POST"
        || status == 303 && !matches!(method.as_str(), "GET" | "HEAD");
    if drop_body {
        *method = "GET".into();
    }
    headers.retain(|(n, _)| match n.to_ascii_lowercase().as_str() {
        "host" | "cookie" => false,
        "authorization" | "proxy-authorization" => !cross,
        "content-type" | "content-encoding" | "content-language" | "content-length"
        | "content-location" => !drop_body,
        _ => true,
    });
    drop_body
}

fn failure(message: String, log: &[String]) -> String {
    format!("{message}\nCall log:\n  - {}", log.join("\n  - "))
}

fn log_headers(log: &mut Vec<String>, headers: &Headers) {
    for (name, value) in headers {
        let key = name.to_ascii_lowercase();
        let text = match key.as_str() {
            "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key" => {
                "[redacted]"
            }
            "location" if value.contains('@') => "[redacted]",
            _ => value,
        };
        log.push(format!("  {key}: {text}"));
    }
}

fn status_error(h: &Hop, body: &[u8]) -> RwError {
    let mut message = format!("{} {}", h.status, h.reason).trim_end().to_owned();
    if !body.is_empty() {
        let text = String::from_utf8_lossy(&body[..body.len().min(4004)]);
        let units: Vec<_> = text.encode_utf16().take(1001).collect();
        message.push_str("\nResponse text:\n");
        if units.len() > 1000 {
            message.push_str(&String::from_utf16_lossy(&units[..997]));
            message.push_str("...");
        } else {
            message.push_str(&text);
        }
    }
    RwError::Message(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redirect_policy() {
        let options = Options {
            credentials: vec![Credentials {
                username: String::new(),
                password: String::new(),
                origin: Some("https://example.org:443".into()),
                send: None,
            }],
            ..Default::default()
        };
        for (url, valid) in [
            ("https://example.org/path", true),
            ("http://example.org/", false),
            ("https://other.test/", false),
        ] {
            assert_eq!(
                options.credentials(&Url::parse(url).unwrap()).is_some(),
                valid
            );
        }
        for (status, verb, drop) in [
            (301, "POST", true),
            (302, "PUT", false),
            (303, "PATCH", true),
            (303, "HEAD", false),
            (307, "POST", false),
            (308, "POST", false),
        ] {
            for cross in [true, false] {
                let mut headers: Headers = [
                    "Cookie",
                    "Host",
                    "Authorization",
                    "Content-Type",
                    "Content-Length",
                    "X-Test",
                ]
                .map(|n| (n.into(), "v".into()))
                .into();
                let mut method = verb.to_owned();
                assert_eq!(redirect(&mut headers, &mut method, status, cross), drop);
                for (key, keep) in [
                    ("authorization", !cross),
                    ("host", false),
                    ("cookie", false),
                    ("content-length", !drop),
                    ("content-type", !drop),
                    ("x-test", true),
                ] {
                    assert_eq!(values(&headers, key).next().is_some(), keep);
                }
                assert_eq!(method, if drop { "GET" } else { verb });
            }
        }
    }
}
