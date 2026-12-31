use super::*;
use tokio::runtime::Runtime;
use url::Url;

// The listener and its per-connection leases are built on this interface.
#[allow(dead_code)]
pub(crate) mod relay;

const WIRE_VERSION: u32 = 1;
const HELLO: &str = "Rustwright.hello";
const CONTROL_LIMIT: usize = 64 * 1024;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ManagedConnectOptions {
    pub headers: BTreeMap<String, String>,
    pub timeout: Option<f64>,
    pub slow_mo: Option<f64>,
    pub expose_network: Option<String>,
    pub launch_options: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Session {
    pub wire_version: u32,
    pub package_version: String,
    pub engine: String,
    pub services: Vec<String>,
    pub browser_version: String,
    pub mode: String,
    #[serde(skip)]
    pub slow_mo: Option<Duration>,
    #[serde(skip)]
    pub native_context: Arc<tokio::sync::OnceCell<String>>,
}

pub(super) fn closed_error(error: RwError) -> RwError {
    match error {
        RwError::Disconnected => RwError::TargetClosed(TargetClosedKind::Browser),
        other => other,
    }
}

pub(super) fn is_control(packet: &Value) -> bool {
    packet["method"]
        .as_str()
        .is_some_and(|m| m.starts_with("Rustwright."))
        || packet["id"].is_string()
}

// The server must apply this filter independently with its own unsafe flag.
pub(super) fn launch_options(value: Option<Value>, allow_unsafe: bool) -> RwResult<Value> {
    let mut value = value.unwrap_or_else(|| json!({}));
    let map = value
        .as_object_mut()
        .ok_or_else(|| RwError::InvalidInput("launch_options must be an object".into()))?;
    map.retain(|key, value| {
        !value.is_null()
            && (matches!(
                key.as_str(),
                "channel" | "headless" | "timeout" | "proxy" | "slowMo"
            ) || allow_unsafe
                && matches!(
                    key.as_str(),
                    "args"
                        | "ignoreDefaultArgs"
                        | "ignoreAllDefaultArgs"
                        | "chromiumSandbox"
                        | "executablePath"
                ))
    });
    if let Some(proxy) = map.get_mut("proxy").and_then(Value::as_object_mut) {
        proxy
            .retain(|key, _| matches!(key.as_str(), "server" | "username" | "password" | "bypass"));
    }
    if let Some(Value::Bool(all)) = map.get("ignoreDefaultArgs").cloned() {
        map.remove("ignoreDefaultArgs");
        map.insert("ignoreAllDefaultArgs".into(), json!(all));
    }
    Ok(value)
}

fn header_json(value: &Value) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for c in value.to_string().encode_utf16() {
        if c < 128 {
            out.push(c as u8 as char);
        } else {
            let _ = write!(out, "\\u{c:04x}");
        }
    }
    out
}

fn parse_hello(text: &str) -> RwResult<Session> {
    let invalid = || RwError::Message("Invalid Rustwright.hello response".into());
    if text.len() > CONTROL_LIMIT {
        return Err(invalid());
    }
    let mut reply: Value = serde_json::from_str(text).map_err(|_| invalid())?;
    if reply.pointer("/error/error/message").is_some() || reply.get("guid").is_some() {
        return Err(RwError::Message(
            "This endpoint speaks the Playwright wire protocol. Use a Rustwright server or connect_over_cdp() with a raw Chromium endpoint.".into(),
        ));
    }
    if reply["id"] != HELLO {
        return Err(invalid());
    }
    let version = reply
        .pointer("/result/wireVersion")
        .or_else(|| reply.pointer("/error/data/wireVersion"))
        .and_then(Value::as_u64)
        .ok_or_else(invalid)?;
    if version != u64::from(WIRE_VERSION) {
        return Err(RwError::Message(format!(
            "Incompatible Rustwright wire versions (client {WIRE_VERSION}, server {version})"
        )));
    }
    if reply.get("error").is_some() {
        return Err(RwError::Message(
            "Rustwright server refused the connection".into(),
        ));
    }
    let session: Session = serde_json::from_value(reply["result"].take()).map_err(|_| invalid())?;
    if session.wire_version != WIRE_VERSION
        || session.engine != "chromium"
        || session.browser_version.is_empty()
        || session.package_version.is_empty()
        || !matches!(session.mode.as_str(), "run-server" | "launch-server")
        || session.services.iter().any(String::is_empty)
    {
        return Err(invalid());
    }
    Ok(session)
}

async fn hello(
    stream: &mut tokio_tungstenite::WebSocketStream<http::Socket>,
    request: String,
    url: &Url,
    allow_text: bool,
) -> RwResult<Session> {
    let lost = || {
        endpoint::transport(
            url,
            ConnectionStep::FirstReply,
            "WebSocket closed during startup",
        )
    };
    stream
        .send(Message::Text(request.into()))
        .await
        .map_err(|_| lost())?;
    loop {
        match stream.next().await {
            Some(Ok(Message::Text(text))) => return parse_hello(&text),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Close(frame))) => {
                let reason = frame
                    .filter(|_| allow_text)
                    .and_then(|f| endpoint::peer_text(&f.reason));
                return Err(match reason {
                    Some(reason) => ConnectionError::Closed {
                        address: endpoint::address(url),
                        reason,
                    }
                    .into(),
                    None => lost(),
                });
            }
            _ => return Err(lost()),
        }
    }
}

// A child process cannot use or drop the thread pool it inherited across fork.
fn runtime() -> RwResult<&'static Runtime> {
    static CURRENT: Mutex<Option<(u32, &'static Runtime)>> = Mutex::new(None);
    let mut slot = CURRENT.lock().unwrap();
    let pid = std::process::id();
    if let Some((owner, rt)) = *slot {
        if owner == pid {
            return Ok(rt);
        }
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let rt: &'static Runtime = Box::leak(Box::new(rt));
    *slot = Some((pid, rt));
    Ok(rt)
}

struct Connecting(Option<Arc<CdpClient>>);

impl Drop for Connecting {
    fn drop(&mut self) {
        if let Some(client) = self.0.take() {
            client.close();
        }
    }
}

async fn establish(
    endpoint: String,
    options: ManagedConnectOptions,
    env: endpoint::Environment,
) -> RwResult<Arc<BrowserInner>> {
    #[cfg(feature = "test-support")]
    let env = {
        let mut env = env;
        if let Some(options) = take_connect_test_options() {
            env.test_ca = options.tls_ca_pem;
        }
        env
    };
    let timeout = endpoint::budget(options.timeout);
    let deadline =
        (!timeout.is_zero() && timeout != Duration::MAX).then(|| OperationDeadline::new(timeout));
    let url = endpoint::parse(&endpoint)?;
    if !matches!(url.scheme(), "ws" | "wss") {
        return Err(RwError::InvalidInput(
            "connect() requires a ws:// or wss:// endpoint".into(),
        ));
    }
    let mut dialer = endpoint::Dialer::new(env, options.headers.into_iter().collect())?;
    dialer.default_header("x-playwright-browser", "chromium")?;
    if let Some(network) = &options.expose_network {
        dialer.default_header("x-playwright-proxy", network)?;
        dialer.allow_text = false;
    }
    let supplied = options.launch_options.is_some();
    let launch = launch_options(options.launch_options, true)?;
    if supplied {
        dialer.default_header("x-playwright-launch-options", &header_json(&launch))?;
        dialer.allow_text &= launch
            .as_object()
            .unwrap()
            .keys()
            .all(|k| matches!(k.as_str(), "headless" | "channel" | "timeout" | "slowMo"));
    }
    let request = json!({
        "id": HELLO, "method": HELLO,
        "params": {
            "wireVersion": WIRE_VERSION, "packageVersion": env!("CARGO_PKG_VERSION"),
            "engine": "chromium", "launchOptions": launch, "exposeNetwork": options.expose_network,
        }
    })
    .to_string();
    if request.len() > CONTROL_LIMIT {
        return Err(RwError::InvalidInput(
            "Rustwright.hello is too large".into(),
        ));
    }
    let mut stream = endpoint::during(
        deadline,
        &endpoint,
        ConnectionStep::Upgrade,
        dialer.websocket(&url),
    )
    .await?;
    let mut session = endpoint::during(
        deadline,
        &endpoint,
        ConnectionStep::FirstReply,
        hello(&mut stream, request, &url, dialer.allow_text),
    )
    .await?;
    session.slow_mo = native_input_delay(options.slow_mo);
    let (tx, mut rx) = oneshot::channel();
    let client = CdpClient::socket::<_, true>(stream, false, Some((tx, dialer.allow_text)));
    let mut guard = Connecting(Some(client.clone()));
    let targets = client.attached_targets();
    let (mut identity, keyboard_platform) = endpoint::during(
        deadline,
        &endpoint,
        ConnectionStep::FirstReply,
        setup_browser(&client, Duration::MAX),
    )
    .await
    .map_err(|e| match e {
        RwError::Connection(_) => e,
        _ => endpoint::setup_error(&url, e, timeout, &mut rx),
    })?;
    identity.version.clone_from(&session.browser_version);
    client.runtime_state.lock().unwrap().remote = Some(Box::new(session));
    #[cfg(feature = "python")]
    let _ = client.delivery.managed_calls.set(watch::channel(()).0);
    if !client.is_connected() {
        return Err(endpoint::setup_error(
            &url,
            RwError::Disconnected,
            timeout,
            &mut rx,
        ));
    }
    let browser = Arc::new(BrowserInner {
        runtime: OwnedRuntime::Shared(runtime()?),
        client,
        startup_probe: None,
        process: Mutex::new(None),
        profile_dir: Mutex::new(None),
        owned: false,
        ws_endpoint: endpoint::address(&url),
        identity,
        keyboard_platform,
        single_process_fallback: false,
        lifecycle: Arc::new(CloseLifecycle::new()),
        attached_pages: AttachedPageRegistry::default(),
        next_native_network_index: AtomicU64::new(1),
    });
    process_attachments(&browser, targets);
    guard.0 = None;
    Ok(browser)
}

/// Drop this future or cancel its token to end a pending connection.
pub async fn rustwright_connect_async(
    endpoint: String,
    options: ManagedConnectOptions,
    cancel: Option<CancelToken>,
) -> RwResult<RustwrightBrowser> {
    let task = runtime()?.spawn(cancelable(
        cancel,
        establish(endpoint, options, endpoint::Environment::capture()),
    ));
    let _guard = SpawnedTaskAbortGuard(task.abort_handle());
    task.await
        .map_err(|_| RwError::Disconnected)?
        .map(RustwrightBrowser::from_inner)
}

pub fn rustwright_connect(
    endpoint: &str,
    options: ManagedConnectOptions,
    cancel: Option<&CancelToken>,
) -> RwResult<RustwrightBrowser> {
    runtime()?
        .block_on(cancelable(
            cancel.cloned(),
            establish(endpoint.into(), options, endpoint::Environment::capture()),
        ))
        .map(RustwrightBrowser::from_inner)
}

#[cfg(feature = "python")]
#[pyfunction]
fn connect(
    py: Python<'_>,
    endpoint: String,
    options: &str,
    environment: PyRef<'_, endpoint::Environment>,
) -> PyResult<PyBrowser> {
    let options = serde_json::from_str(options).map_err(|e| py_err(RwError::Json(e)))?;
    let env = (*environment).clone();
    let rt = runtime().map_err(py_err)?;
    py.detach(move || {
        delivery::hand_over(None);
        rt.block_on(establish(endpoint, options, env))
    })
    .map(PyBrowser::from_inner)
    .map_err(py_err)
}

#[cfg(feature = "python")]
#[pyfunction]
fn connect_async(
    py: Python<'_>,
    endpoint: String,
    options: &str,
    environment: PyRef<'_, endpoint::Environment>,
) -> PyResult<Py<PyAny>> {
    let options = serde_json::from_str(options).map_err(|e| py_err(RwError::Json(e)))?;
    python_future_on(
        py,
        None,
        runtime().map_err(py_err)?.handle().clone(),
        establish(endpoint, options, (*environment).clone()),
        |py, inner| Ok(Py::new(py, PyBrowser::from_inner(inner))?.into_any()),
    )
}

#[cfg(feature = "python")]
pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(connect, module)?)?;
    module.add_function(wrap_pyfunction!(connect_async, module)?)?;
    Ok(())
}

impl RustwrightBrowser {
    // The C and Rust facades put browser.new_page calls in one default
    // context. Never give a managed client Chrome's physical default.
    pub(super) fn managed_context(
        &self,
        create: bool,
        cancel: Option<&CancelToken>,
    ) -> RwResult<Option<String>> {
        if !matches!(&self.inner.runtime, OwnedRuntime::Shared(_)) {
            return Ok(None);
        }
        let slot = self
            .inner
            .state()
            .remote
            .as_ref()
            .ok_or(RwError::Disconnected)?
            .native_context
            .clone();
        if !create {
            return Ok(slot.get().cloned());
        }
        self.inner.block_on_raw(cancelable(cancel.cloned(), async {
            let id = slot
                .get_or_try_init(|| async {
                    let context = tokio::spawn(create_browser_context_inner(
                        self.inner.clone(),
                        BrowserContextOptions::default(),
                    ))
                    .await
                    .map_err(|_| RwError::Disconnected)??;
                    let id = context.context_id.clone().ok_or(RwError::Disconnected)?;
                    context.mark_delivered();
                    Ok::<_, RwError>(id)
                })
                .await?;
            Ok(Some(id.clone()))
        }))
    }

    /// A receiver observes transport loss without keeping the browser alive.
    pub fn connection_signal(&self) -> watch::Receiver<bool> {
        self.inner.client.alive_tx.subscribe()
    }
}

impl BrowserInner {
    #[cfg(feature = "python")]
    pub(super) fn block_on_event<T>(&self, work: impl Future<Output = RwResult<T>>) -> RwResult<T> {
        if !matches!(&self.runtime, OwnedRuntime::Shared(_)) {
            return self.block_on_raw(work);
        }
        let mut alive = self.client.alive_tx.subscribe();
        self.block_on_raw(async {
            tokio::select! {
                biased;
                result = work => result,
                _ = alive.wait_for(|live| !*live) => Err(RwError::Disconnected),
            }
        })
        .map_err(closed_error)
    }

    // Python and Node pace page actions in their bindings. The native
    // default context belongs to the C and Rust page facades.
    pub(super) fn block_on_action<T>(
        &self,
        work: impl Future<Output = RwResult<T>>,
    ) -> RwResult<T> {
        let result = self.block_on_raw(work);
        if matches!(&self.runtime, OwnedRuntime::Shared(_))
            && !matches!(result, Err(RwError::Cancelled))
        {
            let native = self
                .state()
                .remote
                .as_ref()
                .is_some_and(|s| s.native_context.get().is_some() && s.slow_mo.is_some());
            if native {
                self.block_on_raw(self.pace())?;
            }
        }
        result
    }

    pub(super) async fn pace(&self) -> RwResult<()> {
        if matches!(&self.runtime, OwnedRuntime::Shared(_)) {
            let delay = self.state().remote.as_ref().and_then(|s| s.slow_mo);
            if let Some(delay) = delay {
                let mut alive = self.client.alive_tx.subscribe();
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = alive.wait_for(|live| !*live) => return Err(RwError::Disconnected),
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation_rejects_wrong_protocol_and_filters_launch_fields() {
        let bad = json!({"id": HELLO,"error":{"error":{"message":"closed"}}});
        assert!(parse_hello(&bad.to_string())
            .unwrap_err()
            .to_string()
            .contains("connect_over_cdp"));
        let wrong = json!({"id": HELLO,"result":{"wireVersion":42}});
        let error = parse_hello(&wrong.to_string()).unwrap_err().to_string();
        assert!(error.contains("client 1") && error.contains("server 42"));
        assert!(parse_hello("{}").is_err());
        assert!(parse_hello("{").is_err());
        let launch = json!({"headless":false,"channel":"café","args":["x"],"env":{},"artifactsDir":"ignored"});
        let safe = launch_options(Some(launch.clone()), false).unwrap();
        assert_eq!(safe, json!({"headless":false,"channel":"café"}));
        let unsafe_options = launch_options(Some(launch), true).unwrap();
        assert_eq!(unsafe_options["args"], json!(["x"]));
        assert!(unsafe_options.get("artifactsDir").is_none());
        assert!(header_json(&safe).is_ascii());
        assert_eq!(
            serde_json::from_str::<Value>(&header_json(&safe)).unwrap(),
            safe
        );
    }

    #[tokio::test]
    async fn hello_is_first_and_cancellation_drops_the_socket() {
        for cancel in [true, false] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}/", listener.local_addr().unwrap());
            let token = CancelToken::new();
            let task = tokio::spawn(cancelable(
                Some(token.clone()),
                establish(
                    url,
                    ManagedConnectOptions {
                        timeout: Some(2000.0),
                        ..Default::default()
                    },
                    endpoint::Environment::default(),
                ),
            ));
            let (io, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut ws = tokio_tungstenite::accept_async(io).await.unwrap();
            let first = ws.next().await.unwrap().unwrap().into_text().unwrap();
            let packet: Value = serde_json::from_str(&first).unwrap();
            assert_eq!(packet["method"], HELLO);
            assert_eq!(packet["params"]["wireVersion"], WIRE_VERSION);
            if cancel {
                token.cancel();
                assert!(matches!(task.await.unwrap(), Err(RwError::Cancelled)));
            } else {
                let response = json!({"id":HELLO,"result":{
                    "wireVersion":WIRE_VERSION, "packageVersion":"0.1", "services":[],
                    "engine":"chromium", "mode":"launch-server", "browserVersion":"160"
                }});
                ws.send(Message::Text(response.to_string().into()))
                    .await
                    .unwrap();
                let command = ws.next().await.unwrap().unwrap().into_text().unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&command).unwrap()["method"],
                    "Target.setAutoAttach"
                );
                task.abort();
                let _ = task.await;
            }
            while let Some(Ok(frame)) = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .unwrap()
            {
                if frame.is_close() {
                    break;
                }
            }
        }
    }
}
