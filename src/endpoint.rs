use super::*;
use reqwest::{header::HeaderMap, Client, Response, StatusCode, Url};
use std::io::ErrorKind;
use tokio_tungstenite::tungstenite::handshake::{client::generate_key, derive_accept_key};
use tokio_tungstenite::tungstenite::protocol::Role;

pub(super) const DEFAULT_USER_AGENT: &str = concat!("Rustwright/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Error)]
pub enum ConnectionError {
    #[error("Unexpected status {status} when connecting to {address}.\nThis does not look like a DevTools server, try connecting via ws://.")]
    DiscoveryStatus { address: String, status: u16 },
    #[error("Invalid JSON at {address} (line {line}, column {column})")]
    InvalidJson {
        address: String,
        line: usize,
        column: usize,
    },
    #[error("{cause} at {address}")]
    Discovery {
        address: String,
        cause: &'static str,
    },
    #[error("WebSocket error: {address} {status}{body}\nCall log:\n  - <ws unexpected response> {address} {status}")]
    Upgrade {
        address: String,
        status: StatusCode,
        body: String,
    },
    #[error("WebSocket error: {cause}\nCall log:\n  - <ws connecting> {address}\n  - <ws error> {cause}")]
    Transport {
        address: String,
        step: ConnectionStep,
        cause: &'static str,
    },
    #[error("WebSocket closed during startup at {address}\nBrowser logs:\n\n{reason}\n")]
    Closed { address: String, reason: String },
    #[error("Timeout {ms}ms exceeded.")]
    Timeout {
        step: ConnectionStep,
        address: String,
        ms: u64,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum ConnectionStep {
    Discovery,
    NameLookup,
    Tcp,
    Tls,
    Upgrade,
    FirstReply,
}

fn invalid() -> RwError {
    RwError::InvalidInput("Invalid URL".into())
}

fn sensitive(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some() || url.query().is_some()
}

fn address(url: &Url) -> String {
    let mut url = url.clone();
    let _ = url.set_password(None);
    let _ = url.set_username("");
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

fn transport(url: &Url, step: ConnectionStep, cause: &'static str) -> RwError {
    ConnectionError::Transport {
        address: address(url),
        step,
        cause,
    }
    .into()
}

fn request_error(url: &Url, error: reqwest::Error) -> RwError {
    use ConnectionStep::*;
    // Inspect the cause chain, but never print it. It can contain complete URLs.
    let mut source = std::error::Error::source(&error);
    while let Some(err) = source {
        let kind = err
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind);
        let text = err.to_string().to_ascii_lowercase();
        if kind == Some(ErrorKind::ConnectionRefused) {
            return transport(url, Tcp, "connect ECONNREFUSED");
        }
        if text.contains("dns error") || text.contains("lookup address") {
            return transport(url, NameLookup, "getaddrinfo ENOTFOUND");
        }
        if text.contains("certificate") || text.contains("tls") || text.contains("invalid peer") {
            return transport(url, Tls, "TLS handshake failed");
        }
        source = err.source();
    }
    if error.is_connect() {
        transport(url, Tcp, "TCP connection failed")
    } else if matches!(url.scheme(), "ws" | "wss") {
        transport(url, Upgrade, "WebSocket Upgrade failed")
    } else {
        transport(url, Discovery, "HTTP discovery request failed")
    }
}

// Do not quote peer text if the peer could be echoing credentials.
fn peer_text(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty()
        || text.contains(['<', '>'])
        || text.contains("://")
        || text.starts_with(['{', '['])
    {
        return None;
    }
    Some(text.chars().filter(|c| !c.is_control()).take(200).collect())
}

#[derive(Clone, Default)]
#[cfg_attr(feature = "python", pyclass(name = "_CdpEnvironment"))]
pub(super) struct Environment {
    http: Option<String>,
    https: Option<String>,
    bypass: String,
    insecure: bool,
    ca_files: Vec<PathBuf>,
    profile: Option<PathBuf>,
    config: Option<PathBuf>,
    #[cfg(feature = "test-support")]
    pub(super) test_ca: Option<String>,
}

#[cfg(feature = "python")]
#[pymethods]
impl Environment {
    #[new]
    fn new() -> Self {
        Self::capture()
    }
}

fn setting(key: &str) -> Option<String> {
    env::var(key).ok().filter(|s| !s.is_empty())
}

impl Environment {
    pub(super) fn capture() -> Self {
        let proxy = |key: &str| setting(&key.to_ascii_lowercase()).or_else(|| setting(key));
        let config = if cfg!(target_os = "windows") {
            setting("LOCALAPPDATA").map(PathBuf::from)
        } else if cfg!(target_os = "macos") {
            home_dir().map(|home| home.join("Library/Application Support"))
        } else {
            setting("CHROME_CONFIG_HOME")
                .or_else(|| setting("XDG_CONFIG_HOME"))
                .map(PathBuf::from)
                .or_else(|| home_dir().map(|home| home.join(".config")))
        };
        Self {
            http: proxy("HTTP_PROXY").or_else(|| proxy("ALL_PROXY")),
            https: proxy("HTTPS_PROXY").or_else(|| proxy("ALL_PROXY")),
            bypass: proxy("NO_PROXY").unwrap_or_default().to_ascii_lowercase(),
            insecure: setting("NODE_TLS_REJECT_UNAUTHORIZED").as_deref() == Some("0"),
            ca_files: ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"]
                .into_iter()
                .filter_map(setting)
                .map(PathBuf::from)
                .collect(),
            profile: setting("CHROME_USER_DATA_DIR").map(PathBuf::from),
            config,
            #[cfg(feature = "test-support")]
            test_ca: None,
        }
    }

    fn profile_dir(&self, channel: &str) -> Option<PathBuf> {
        if cfg!(target_os = "linux") && self.profile.is_some() {
            return self.profile.clone();
        }
        let (linux, mac, windows) = match channel {
            "chrome" | "chrome-stable" => ("google-chrome", "Google/Chrome", "Google/Chrome"),
            "chrome-beta" => (
                "google-chrome-beta",
                "Google/Chrome Beta",
                "Google/Chrome Beta",
            ),
            "chrome-dev" => (
                "google-chrome-unstable",
                "Google/Chrome Dev",
                "Google/Chrome Dev",
            ),
            "chrome-canary" => (
                "google-chrome-canary",
                "Google/Chrome Canary",
                "Google/Chrome SxS",
            ),
            "msedge" | "msedge-stable" => ("microsoft-edge", "Microsoft Edge", "Microsoft/Edge"),
            "msedge-beta" => (
                "microsoft-edge-beta",
                "Microsoft Edge Beta",
                "Microsoft/Edge Beta",
            ),
            "msedge-dev" => (
                "microsoft-edge-dev",
                "Microsoft Edge Dev",
                "Microsoft/Edge Dev",
            ),
            "msedge-canary" => (
                "microsoft-edge-canary",
                "Microsoft Edge Canary",
                "Microsoft/Edge SxS",
            ),
            "chromium" | "cr" => ("chromium", "Chromium", "Chromium"),
            _ => return None,
        };
        let root = self.config.as_ref()?;
        Some(if cfg!(target_os = "windows") {
            root.join(windows).join("User Data")
        } else if cfg!(target_os = "macos") {
            root.join(mac)
        } else {
            root.join(linux)
        })
    }

    fn proxy(&self, url: &Url) -> Option<&str> {
        let host = url.host_str()?;
        let port = url.port_or_known_default()?;
        for entry in self
            .bypass
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
        {
            let mut pattern = entry;
            if let Some((name, number)) = entry.rsplit_once(':') {
                if let Ok(required) = number.parse::<u16>() {
                    if required != 0 && required != port {
                        continue;
                    }
                    pattern = name;
                }
            }
            if pattern.starts_with(['*', '.']) {
                if host.ends_with(pattern.strip_prefix('*').unwrap_or(pattern)) {
                    return None;
                }
            } else if host == pattern {
                return None;
            }
        }
        if matches!(url.scheme(), "https" | "wss") {
            self.https.as_deref()
        } else {
            self.http.as_deref()
        }
    }
}

pub(super) fn proxy_url(server: &str) -> RwResult<Url> {
    let server = server.trim();
    let supplied = server.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    });
    if supplied {
        Url::parse(server)
    } else {
        Url::parse(&format!("http://{server}"))
    }
    .map_err(|_| RwError::Message("Invalid URL".into()))
}

pub(super) fn active_port(profile: &Path, launch: bool) -> std::io::Result<String> {
    let mut contents = String::new();
    let path = profile.join("DevToolsActivePort");
    if !fs::metadata(&path)?.is_file() {
        return Err(std::io::Error::from(ErrorKind::InvalidData));
    }
    let file = fs::File::open(path)?;
    file.take(4097).read_to_string(&mut contents)?;
    let mut lines = contents.lines().map(str::trim);
    let port = lines
        .next()
        .and_then(|line| line.parse::<u16>().ok())
        .unwrap_or(0);
    let mut path = lines.next().unwrap_or_default();
    if !launch && path.is_empty() {
        path = "/devtools/browser";
    }
    if port == 0
        || path.is_empty()
        || contents.len() > 4096
        || path.contains(char::is_whitespace)
        || (!launch
            && (!path.starts_with('/') || path.starts_with("//") || path.contains(['#', '\\'])))
    {
        return Err(std::io::Error::from(ErrorKind::InvalidData));
    }
    let host = if launch { "127.0.0.1" } else { "localhost" };
    Ok(format!(
        "ws://{host}:{port}/{}",
        path.trim_start_matches('/')
    ))
}

fn parse(input: &str) -> RwResult<Url> {
    let mut url = if !channel_binary_names(input).is_empty() {
        Url::parse(&format!("remote-debugging://{input}"))
    } else if input.contains("://") {
        Url::parse(input)
    } else {
        return Err(invalid());
    }
    .map_err(|_| invalid())?;
    url.set_fragment(None);
    match url.scheme() {
        "ws" | "wss" => {}
        "http" | "https" => {
            let path = url.path().trim_end_matches('/');
            let base = path
                .strip_suffix("/json/version")
                .or_else(|| path.strip_suffix("/json"))
                .unwrap_or(path);
            url.set_path(&format!("{base}/json/version/"));
        }
        "remote-debugging" => {
            if channel_binary_names(url.host_str().unwrap_or_default()).is_empty() {
                return Err(RwError::InvalidInput(
                    "Unknown browser channel. Use a channel such as chrome or msedge.".into(),
                ));
            }
            if !matches!(url.path(), "" | "/")
                || !url.username().is_empty()
                || url.password().is_some()
                || url.port().is_some()
            {
                return Err(RwError::InvalidInput(
                    "Remote debugging connects to all profiles of the browser.".into(),
                ));
            }
            if url.query_pairs().any(|(name, _)| name != "userDataDir")
                || url.query_pairs().count() > 1
            {
                return Err(RwError::InvalidInput(
                    "The only parameter of remote-debugging:// is userDataDir.".into(),
                ));
            }
        }
        _ => return Err(RwError::InvalidInput(
            "CDP endpoint must use ws, wss, http, https, remote-debugging, or a Chromium channel"
                .into(),
        )),
    }
    Ok(url)
}

async fn channel_url(url: &Url, env: &Environment) -> RwResult<Url> {
    let channel = url.host_str().ok_or_else(invalid)?;
    let profile = url
        .query_pairs()
        .next()
        .filter(|(_, path)| !path.is_empty())
        .map(|(_, path)| PathBuf::from(path.as_ref()))
        .or_else(|| env.profile_dir(channel))
        .ok_or_else(|| {
            RwError::InvalidInput(format!(
                "{channel} has no default user data directory. Supply userDataDir."
            ))
        })?;
    let result = tokio::task::spawn_blocking(move || active_port(&profile, false)).await;
    match result {
        Ok(Ok(ws)) => Url::parse(&ws).map_err(|_| invalid()),
        result => {
            let cause = match result {
                Ok(Err(e)) if e.kind() == ErrorKind::InvalidData => {
                    "invalid DevToolsActivePort file"
                }
                Ok(Err(e)) if e.kind() == ErrorKind::NotFound => {
                    "DevToolsActivePort file not found"
                }
                _ => "could not read DevToolsActivePort",
            };
            Err(RwError::InvalidInput(format!(
                "Could not connect to {channel}: {cause}."
            )))
        }
    }
}

pub(super) struct Dialer {
    pub(super) env: Environment,
    headers: HeaderMap,
    allow_text: bool,
    private_discovery: Option<String>,
}

impl Dialer {
    pub(super) fn new(env: Environment, pairs: Vec<(String, String)>) -> RwResult<Self> {
        let allow_text = pairs.is_empty();
        let mut headers = HeaderMap::new();
        headers.insert("user-agent", HeaderValue::from_static(DEFAULT_USER_AGENT));
        for (name, value) in pairs {
            let bad =
                || RwError::InvalidInput("CDP headers contain an invalid name or value".into());
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).map_err(|_| bad())?,
                HeaderValue::from_str(&value).map_err(|_| bad())?,
            );
        }
        Ok(Self {
            env,
            headers,
            allow_text,
            private_discovery: None,
        })
    }

    async fn get(&mut self, url: &Url, key: Option<&str>) -> RwResult<Response> {
        let mut target = url.clone();
        let tls = matches!(url.scheme(), "https" | "wss");
        target
            .set_scheme(if tls { "https" } else { "http" })
            .map_err(|_| invalid())?;
        self.allow_text &= !sensitive(url);
        let mut builder = Client::builder()
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none());
        if let Some(server) = self.env.proxy(url) {
            let proxy = proxy_url(server).map_err(|_| invalid())?;
            self.allow_text &= !sensitive(&proxy);
            builder = builder.proxy(reqwest::Proxy::all(proxy).map_err(|_| invalid())?);
        }
        if tls {
            let bad_ca = || transport(url, ConnectionStep::Tls, "Invalid TLS certificate bundle");
            builder = builder.danger_accept_invalid_certs(self.env.insecure);
            for path in &self.env.ca_files {
                let path = path.clone();
                let pem = tokio::task::spawn_blocking(move || fs::read(path))
                    .await
                    .map_err(|_| bad_ca())?
                    .map_err(|_| bad_ca())?;
                for cert in reqwest::Certificate::from_pem_bundle(&pem).map_err(|_| bad_ca())? {
                    builder = builder.add_root_certificate(cert);
                }
            }
            #[cfg(feature = "test-support")]
            if let Some(pem) = &self.env.test_ca {
                builder = builder.add_root_certificate(
                    reqwest::Certificate::from_pem(pem.as_bytes()).map_err(|_| bad_ca())?,
                );
            }
        }
        let client = builder.build().map_err(|e| request_error(url, e))?;
        let mut headers = self.headers.clone();
        if let Some(key) = key {
            headers.insert("connection", HeaderValue::from_static("Upgrade"));
            headers.insert("upgrade", HeaderValue::from_static("websocket"));
            headers.insert("sec-websocket-version", HeaderValue::from_static("13"));
            headers.insert(
                "sec-websocket-key",
                HeaderValue::from_str(key).map_err(|_| invalid())?,
            );
        }
        #[cfg(feature = "test-support")]
        {
            CONNECT_DNS_RESOLUTION_COUNT.fetch_add(1, Ordering::SeqCst);
            if key.is_some() {
                CONNECT_WEBSOCKET_CONNECTOR_COUNT.fetch_add(1, Ordering::SeqCst);
            } else {
                CONNECT_DISCOVERY_REQUEST_COUNT.fetch_add(1, Ordering::SeqCst);
            }
        }
        client
            .get(target)
            .headers(headers)
            .send()
            .await
            .map_err(|e| request_error(url, e))
    }

    async fn discover(&mut self, url: &Url) -> RwResult<Url> {
        let response = self.get(url, None).await?;
        if response.status() != StatusCode::OK {
            return Err(ConnectionError::DiscoveryStatus {
                address: address(url),
                status: response.status().as_u16(),
            }
            .into());
        }
        let bytes = response.bytes().await.map_err(|e| request_error(url, e))?;
        let failure = match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(object)) => {
                return object
                    .get("webSocketDebuggerUrl")
                    .and_then(Value::as_str)
                    .and_then(|s| parse(s).ok())
                    .filter(|ws| matches!(ws.scheme(), "ws" | "wss"))
                    .ok_or_else(|| {
                        ConnectionError::Discovery {
                            address: address(url),
                            cause: "Invalid URL",
                        }
                        .into()
                    });
            }
            Ok(_) => ConnectionError::Discovery {
                address: address(url),
                cause: "Expected a JSON object",
            },
            Err(error) => ConnectionError::InvalidJson {
                address: address(url),
                line: error.line(),
                column: error.column(),
            },
        };
        let mut probe = url.clone();
        probe.set_path(
            url.path()
                .trim_end_matches('/')
                .strip_suffix("/version")
                .unwrap_or("/json"),
        );
        if let Ok(reply) = self.get(&probe, None).await {
            if reply.status() == StatusCode::OK {
                if let Ok(value) = reply.json::<Value>().await {
                    if value["wsEndpointPath"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                    {
                        return Err(RwError::UnsupportedRemoteProtocol(
                            RemoteProtocolEvidence::PlaywrightHttpDiscovery,
                        ));
                    }
                }
            }
        }
        Err(failure.into())
    }

    pub(super) async fn resolve(&mut self, input: &str) -> RwResult<(Url, bool)> {
        let url = parse(input)?;
        let resolved = match url.scheme() {
            "remote-debugging" => channel_url(&url, &self.env).await?,
            "http" | "https" => {
                let ws = self.discover(&url).await?;
                if !self.allow_text {
                    self.private_discovery = Some(address(&url));
                }
                ws
            }
            _ => return Ok((url, true)),
        };
        Ok((resolved, false))
    }

    // A discovery server can copy a request secret into the advertised host or path.
    pub(super) fn public_error(&self, mut error: RwError) -> RwError {
        if let (Some(base), RwError::Connection(cause)) = (&self.private_discovery, &mut error) {
            match cause {
                ConnectionError::Transport { address, .. }
                | ConnectionError::Upgrade { address, .. }
                | ConnectionError::Timeout { address, .. }
                | ConnectionError::Closed { address, .. } => address.clone_from(base),
                _ => {}
            }
        }
        error
    }

    pub(super) async fn upgrade(
        &mut self,
        url: &Url,
        direct: bool,
        close: oneshot::Sender<String>,
    ) -> RwResult<Arc<CdpClient>> {
        let key = generate_key();
        let mut response = self.get(url, Some(&key)).await?;
        let status = response.status();
        if status != StatusCode::SWITCHING_PROTOCOLS {
            let mut body = String::new();
            let plain = response.headers().get("content-type").is_none_or(|v| {
                v.to_str().is_ok_and(|s| {
                    s.split(';')
                        .next()
                        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/plain"))
                })
            });
            if self.allow_text && plain && response.content_length() != Some(0) {
                let mut bytes = Vec::new();
                while let Ok(Some(chunk)) = response.chunk().await {
                    bytes.extend_from_slice(&chunk[..chunk.len().min(1024 - bytes.len())]);
                    if bytes.len() == 1024 {
                        break;
                    }
                }
                if let Some(text) = std::str::from_utf8(&bytes).ok().and_then(peer_text) {
                    body = format!("\n{text}");
                }
            }
            return Err(ConnectionError::Upgrade {
                address: address(url),
                status,
                body,
            }
            .into());
        }
        let headers = response.headers();
        let token = |name: &str, expected: &str| {
            headers
                .get_all(name)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .any(|v| {
                    v.split(',')
                        .any(|s| s.trim().eq_ignore_ascii_case(expected))
                })
        };
        if !token("upgrade", "websocket")
            || !token("connection", "upgrade")
            || !headers
                .get("sec-websocket-accept")
                .is_some_and(|v| v.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes())
            || headers.contains_key("sec-websocket-extensions")
            || headers.contains_key("sec-websocket-protocol")
        {
            return Err(transport(
                url,
                ConnectionStep::Upgrade,
                "Invalid WebSocket Upgrade response",
            ));
        }
        let io = response
            .upgrade()
            .await
            .map_err(|e| request_error(url, e))?;
        let stream = tokio_tungstenite::WebSocketStream::from_raw_socket(
            io,
            Role::Client,
            Some(websocket_config()),
        )
        .await;
        CdpClient::from_websocket_stream(stream, direct, Some((close, self.allow_text))).await
    }
}

pub(super) async fn launch_endpoint(url: &str, timeout: Duration) -> RwResult<String> {
    let mut local = Dialer {
        env: Environment::default(),
        headers: HeaderMap::new(),
        allow_text: false,
        private_discovery: None,
    };
    let url = Url::parse(url).map_err(|_| invalid())?;
    let ws = tokio::time::timeout(timeout, local.discover(&url))
        .await
        .map_err(|_| RwError::Timeout(duration_millis_u64(timeout)))??;
    Ok(ws.into())
}

pub(super) fn budget(ms: Option<f64>) -> Duration {
    if ms == Some(0.0) {
        Duration::ZERO
    } else {
        BrowserInner::command_timeout(ms)
    }
}

pub(super) async fn during<T>(
    deadline: Option<OperationDeadline>,
    input: &str,
    step: ConnectionStep,
    operation: impl Future<Output = RwResult<T>>,
) -> RwResult<T> {
    let Some(deadline) = deadline else {
        return operation.await;
    };
    let expired = || timeout(input, step, deadline.timeout);
    deadline.remaining().map_err(|_| expired())?;
    tokio::time::timeout_at(deadline.at, operation)
        .await
        .map_err(|_| expired())?
}

fn timeout(input: &str, step: ConnectionStep, budget: Duration) -> RwError {
    ConnectionError::Timeout {
        step,
        address: Url::parse(input)
            .map(|url| address(&url))
            .unwrap_or_default(),
        ms: duration_millis_u64(budget),
    }
    .into()
}

pub(super) fn setup_error(
    url: &Url,
    error: RwError,
    budget: Duration,
    close: &mut oneshot::Receiver<String>,
) -> RwError {
    match error {
        RwError::Cancelled | RwError::RemoteProtocolSuspected(_) => error,
        RwError::Timeout(_) => timeout(url.as_str(), ConnectionStep::FirstReply, budget),
        _ => match close.try_recv() {
            Ok(reason) => match peer_text(&reason) {
                Some(reason) => ConnectionError::Closed {
                    address: address(url),
                    reason,
                }
                .into(),
                None => transport(
                    url,
                    ConnectionStep::FirstReply,
                    "WebSocket closed during startup",
                ),
            },
            Err(_) => transport(
                url,
                ConnectionStep::FirstReply,
                "Failed to receive a valid CDP reply",
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for (input, expected) in [
            ("ws://example.org", Some("ws://example.org/")),
            ("wss://example.org?a=1#omit", Some("wss://example.org/?a=1")),
            (
                "ws://[::1]:9222/a%2Fb?x=%2B",
                Some("ws://[::1]:9222/a%2Fb?x=%2B"),
            ),
            (
                "https://example.org",
                Some("https://example.org/json/version/"),
            ),
            (
                "http://host/base/?a=1#omit",
                Some("http://host/base/json/version/?a=1"),
            ),
            (
                "http://host/base/json",
                Some("http://host/base/json/version/"),
            ),
            (
                "http://host/base/json/",
                Some("http://host/base/json/version/"),
            ),
            (
                "http://host/base/json/version",
                Some("http://host/base/json/version/"),
            ),
            (
                "http://host/base/json/version/",
                Some("http://host/base/json/version/"),
            ),
            ("chrome", Some("remote-debugging://chrome")),
            ("msedge-dev", Some("remote-debugging://msedge-dev")),
            (
                "remote-debugging://chromium?userDataDir=a%20b",
                Some("remote-debugging://chromium?userDataDir=a%20b"),
            ),
            ("remote-debugging://unknown", None),
            ("remote-debugging://chrome/Default", None),
            ("remote-debugging://chrome?bad=1", None),
            ("extension://chromium", None),
            ("file:///invalid", None),
            ("ws://", None),
            ("ws:missing-host", None),
        ] {
            assert_eq!(
                parse(input).ok().as_ref().map(Url::as_str),
                expected,
                "{input}"
            );
        }
        let url = parse("ws://[::1]:9222/path?key=omit#fragment").unwrap();
        assert_eq!(address(&url), "ws://[::1]:9222/path");
        assert_eq!(peer_text(&"a".repeat(240)).unwrap().len(), 200);
        assert!(peer_text("<html>error</html>").is_none());
        assert!(peer_text(r#"{"error":"detail"}"#).is_none());
        let env = Environment {
            http: Some("proxy".into()),
            bypass: "localhost,.test,*.example.org:9222,[::1]".into(),
            ..Environment::default()
        };
        for (host, proxied) in [
            ("localhost", false),
            ("sub.localhost", true),
            ("[::1]", false),
            ("browser.test", false),
            ("a.example.org:9222", false),
            ("a.example.org:9223", true),
        ] {
            let url = parse(&format!("http://{host}")).unwrap();
            assert_eq!(env.proxy(&url).is_some(), proxied, "{host}");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("DevToolsActivePort");
        for (contents, expected) in [
            (
                "9222\n/devtools/browser/x\n",
                Some("ws://localhost:9222/devtools/browser/x"),
            ),
            ("9222", Some("ws://localhost:9222/devtools/browser")),
            ("", None),
            ("0", None),
            ("70000", None),
            ("bad", None),
            ("9222\nbad-path", None),
        ] {
            fs::write(&path, contents).unwrap();
            assert_eq!(active_port(dir.path(), false).ok().as_deref(), expected);
        }
    }

    #[tokio::test]
    async fn initial_close_reports_plain_text_and_cancellation_drops_the_socket() {
        use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};
        for (cancel, private) in [(false, false), (false, true), (true, false)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let query = if private { "?key=private-marker" } else { "" };
            let url = format!("ws://{}/ws{query}", listener.local_addr().unwrap());
            let token = CancelToken::new();
            let signal = token.clone();
            let client = tokio::task::spawn_blocking(move || {
                connect_browser_over_cdp(
                    &url,
                    vec![],
                    Duration::from_secs(2),
                    Some(token),
                    Environment::default(),
                    false,
                )
                .err()
                .unwrap()
            });
            let (stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket.next().await.unwrap().unwrap();
            if cancel {
                signal.cancel();
                assert!(matches!(client.await.unwrap(), RwError::Cancelled));
                while let Some(Ok(message)) =
                    tokio::time::timeout(Duration::from_secs(2), socket.next())
                        .await
                        .unwrap()
                {
                    if message.is_close() {
                        break;
                    }
                }
            } else {
                socket
                    .close(Some(CloseFrame {
                        code: CloseCode::from(4123_u16),
                        reason: if private {
                            "private-marker"
                        } else {
                            "Oh\r\n my!"
                        }
                        .into(),
                    }))
                    .await
                    .unwrap();
                let message = client.await.unwrap().to_string();
                assert!(!message.contains("private-marker"));
                assert!(message.contains("WebSocket closed during startup"));
                assert_eq!(message.contains("Browser logs:\n\nOh my!\n"), !private);
            }
        }
    }
}
