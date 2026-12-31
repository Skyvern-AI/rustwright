use napi::bindgen_prelude::{
    Array, Buffer, Env, FnArgs, Function, JsObjectValue, Null, Object, ToNapiValue, Unknown,
};
use napi::{Error, Result, Status};
use napi_derive::napi;
use rustwright_core as rw;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The separator between the kind of an error and its message.
///
/// A napi error has a status and a message, and the promise of an async function keeps only
/// the default statuses. So each error of this addon has its kind in front of its message:
/// the kind, U+0001, the message. `index.cjs` reads the kind and removes it. The addon adds
/// the kind to every error that it makes, so text from a page cannot set the kind.
const ERROR_KIND_SEPARATOR: char = '\u{1}';

fn tagged_error(kind: &str, message: impl ToString) -> Error {
    Error::new(
        Status::GenericFailure,
        format!("{kind}{ERROR_KIND_SEPARATOR}{}", message.to_string()),
    )
}

/// An error that is not a failure of the engine, for example options that do not parse.
fn napi_error(error: impl ToString) -> Error {
    tagged_error("error", error)
}

/// An error of the engine. A timeout has the kind `timeout:<milliseconds>`, and the message
/// after that kind is the detail of the timeout. A timeout without a detail has an empty
/// message. Navigation errors already contain their call log and need only the JS method name.
fn engine_error(error: rw::RwError) -> Error {
    match error {
        rw::RwError::Timeout(milliseconds)
        | rw::RwError::Connection(rw::ConnectionError::Timeout {
            ms: milliseconds, ..
        }) => tagged_error(&format!("timeout:{milliseconds}"), ""),
        rw::RwError::Navigation { message, cause, .. } => {
            let kind = if matches!(
                *cause,
                rw::RwError::Timeout(_) | rw::RwError::WaitTimeout(..)
            ) {
                "navigation_timeout"
            } else {
                "navigation"
            };
            tagged_error(kind, message)
        }
        other => tagged_error("error", other),
    }
}

/// An error of a call that has a time limit of its own, for example a click. The engine gives
/// a timeout in more than one form: with the time of one of its steps, or as a report of the
/// state that still blocked an element. Playwright reports the limit of the call. This
/// package does the same, and a report of the engine becomes the detail of the timeout.
fn limited_call_error(error: rw::RwError, limit: Duration) -> Error {
    let kind = format!("timeout:{}", limit.as_millis());
    match error {
        rw::RwError::Timeout(_) => tagged_error(&kind, ""),
        rw::RwError::Actionability(_) | rw::RwError::ActionTimeout(_) => {
            tagged_error(&kind, &error)
        }
        other => engine_error(other),
    }
}

async fn run_blocking<T, F>(operation: F) -> Result<rw::RwResult<T>>
where
    T: Send + 'static,
    F: FnOnce() -> rw::RwResult<T> + Send + 'static,
{
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|error| napi_error(format!("Rustwright worker task failed: {error}")))
}

async fn blocking<T, F>(operation: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> rw::RwResult<T> + Send + 'static,
{
    run_blocking(operation).await?.map_err(engine_error)
}

/// Runs a call that has the action timeout of its page: the `timeout` option, or the default
/// of the page or of its context. The limit is resolved one time here. The engine gets it as
/// the timeout of the call, and a timeout error names it.
async fn with_action_limit<T, F>(
    page: &rw::RustwrightPage,
    timeout: Option<f64>,
    operation: F,
) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(rw::RustwrightPage, Option<f64>) -> rw::RwResult<T> + Send + 'static,
{
    let page = page.clone();
    let limit = page.action_timeout(timeout);
    let limit_ms = limit.as_millis() as f64;
    run_blocking(move || operation(page, Some(limit_ms)))
        .await?
        .map_err(|error| limited_call_error(error, limit))
}

fn to_unknown<'env, T: ToNapiValue>(env: &'env Env, value: T) -> Result<Unknown<'env>> {
    value.into_unknown(env)
}

struct WireMaterializer<'env, 'graph> {
    env: &'env Env,
    graph: &'graph rw::WireGraph,
    values: Vec<Option<Unknown<'env>>>,
}

impl<'env, 'graph> WireMaterializer<'env, 'graph> {
    fn new(env: &'env Env, graph: &'graph rw::WireGraph) -> Self {
        Self {
            env,
            graph,
            values: vec![None; graph.nodes().len()],
        }
    }

    fn first_pass(&mut self) -> Result<()> {
        for (index, kind) in self.graph.nodes().iter().enumerate() {
            let value = match kind {
                rw::WireNodeKind::Null => to_unknown(self.env, Null)?,
                rw::WireNodeKind::Bool(value) => to_unknown(self.env, *value)?,
                rw::WireNodeKind::Number(rw::WireNumber::Signed(value)) => {
                    to_unknown(self.env, *value as f64)?
                }
                rw::WireNodeKind::Number(rw::WireNumber::Unsigned(value)) => {
                    to_unknown(self.env, *value as f64)?
                }
                rw::WireNodeKind::Number(rw::WireNumber::Float(value)) => {
                    to_unknown(self.env, *value)?
                }
                rw::WireNodeKind::String(value) => {
                    to_unknown(self.env, self.env.create_string(value.clone())?)?
                }
                rw::WireNodeKind::Array(items) => self
                    .env
                    .create_array(items.len() as u32)?
                    .into_unknown(self.env)?,
                rw::WireNodeKind::Object(_) => Object::new(self.env)?.into_unknown(self.env)?,
                rw::WireNodeKind::Leaf(leaf) => leaf_to_unknown(self.env, leaf)?,
            };
            self.values[index] = Some(value);
        }
        Ok(())
    }

    fn value(&self, id: rw::WireNodeId) -> Result<Unknown<'env>> {
        self.values
            .get(id.index())
            .and_then(|value| value.as_ref())
            .copied()
            .ok_or_else(|| napi_error(format!("wire graph node {} has no value", id.index())))
    }

    fn second_pass(&mut self) -> Result<()> {
        for (index, kind) in self.graph.nodes().iter().enumerate() {
            let value = self
                .values
                .get(index)
                .and_then(|value| value.as_ref())
                .copied()
                .ok_or_else(|| napi_error(format!("wire graph node {index} has no value")))?;
            match kind {
                rw::WireNodeKind::Array(items) => {
                    // SAFETY: first_pass creates an Array at this dense graph index.
                    let mut array = unsafe { value.cast::<Array>()? };
                    for (item_index, child) in items.iter().enumerate() {
                        array.set(item_index as u32, self.value(*child)?)?;
                    }
                }
                rw::WireNodeKind::Object(entries) => {
                    // SAFETY: first_pass creates an Object at this dense graph index.
                    let mut object = unsafe { value.cast::<Object>()? };
                    let mut properties = Vec::with_capacity(entries.len());
                    for (key, child) in entries {
                        let child = self.value(*child)?;
                        properties.push(
                            napi::Property::new()
                                .with_name(self.env, key)?
                                .with_value(&child),
                        );
                    }
                    object.define_properties(&properties)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn materialize(&mut self) -> Result<Unknown<'env>> {
        self.first_pass()?;
        self.second_pass()?;
        self.value(self.graph.root())
    }
}
fn unserializable_wrapper<'env>(env: &'env Env, value: &str) -> Result<Unknown<'env>> {
    let mut object = Object::new(env)?;
    let value = to_unknown(env, env.create_string(value)?)?;
    let property = napi::Property::new()
        .with_name(env, "__rustwright_cdp_unserializable_value__")?
        .with_value(&value);
    object.define_properties(&[property])?;
    object.into_unknown(env)
}

fn bigint_to_unknown<'env>(env: &'env Env, value: &str) -> Result<Unknown<'env>> {
    let payload = value.strip_suffix('n').unwrap_or(value).to_string();
    let constructor: Function<String, Unknown> =
        env.get_global()?.get_named_property_unchecked("BigInt")?;
    constructor.call(payload)
}

fn leaf_to_unknown<'env>(env: &'env Env, leaf: &rw::WireLeaf) -> Result<Unknown<'env>> {
    match leaf {
        rw::WireLeaf::Unserializable(value) => match value.as_str() {
            "NaN" => to_unknown(env, f64::NAN),
            "Infinity" => to_unknown(env, f64::INFINITY),
            "-Infinity" => to_unknown(env, f64::NEG_INFINITY),
            "-0" => to_unknown(env, -0.0_f64),
            value if value.ends_with('n') => bigint_to_unknown(env, value),
            value => unserializable_wrapper(env, value),
        },
        rw::WireLeaf::BigInt(value) => bigint_to_unknown(env, value),
        rw::WireLeaf::Date(value) => {
            let constructor: Function<String, Unknown> =
                env.get_global()?.get_named_property_unchecked("Date")?;
            constructor.new_instance(value.clone())
        }
        rw::WireLeaf::RegExp { pattern, flags } => {
            let constructor: Function<FnArgs<(String, String)>, Unknown> =
                env.get_global()?.get_named_property_unchecked("RegExp")?;
            constructor.new_instance(FnArgs::from((pattern.clone(), flags.clone())))
        }
        rw::WireLeaf::Url(value) => {
            let constructor: Function<String, Unknown> =
                env.get_global()?.get_named_property_unchecked("URL")?;
            constructor.new_instance(value.clone())
        }
        rw::WireLeaf::Error {
            name,
            message,
            stack,
        } => {
            let constructor: Function<String, Unknown> =
                env.get_global()?.get_named_property_unchecked("Error")?;
            let value = constructor.new_instance(message.clone())?;
            // SAFETY: the Error constructor returns an object for every message.
            let mut object = unsafe { value.cast::<Object>()? };
            object.set("name", if name.is_empty() { "Error" } else { name })?;
            object.set("stack", stack.clone())?;
            Ok(value)
        }
        rw::WireLeaf::Undefined | rw::WireLeaf::Symbol | rw::WireLeaf::Function => {
            to_unknown(env, ())
        }
    }
}

#[napi(js_name = "decodeWire")]
pub fn decode_wire<'env>(env: &'env Env, wire_json: String) -> Result<Unknown<'env>> {
    let graph = rw::parse_wire_graph(&wire_json).map_err(napi_error)?;
    WireMaterializer::new(env, &graph).materialize()
}

#[napi(js_name = "chromiumExecutablePath")]
pub async fn chromium_executable_path() -> Result<Option<String>> {
    Ok(rw::rustwright_chromium_executable_path())
}

#[napi(js_name = "launchChromium")]
pub async fn launch_chromium(options_json: String) -> Result<Browser> {
    let inner = blocking(move || rw::rustwright_launch_chromium(&options_json)).await?;
    Ok(Browser { inner })
}

#[derive(Default)]
#[napi]
pub struct RemoteConnect {
    cancel: rw::CancelToken,
}

#[napi]
impl RemoteConnect {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self {
            cancel: rw::CancelToken::new(),
        }
    }

    #[napi]
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    #[napi]
    pub async fn connect(&self, endpoint: String, options: String) -> Result<Browser> {
        let options =
            serde_json::from_str(&options).map_err(|_| napi_error("Invalid connection options"))?;
        let inner = rw::rustwright_connect_async(endpoint, options, Some(self.cancel.clone()))
            .await
            .map_err(engine_error)?;
        Ok(Browser { inner })
    }
}

#[napi]
pub struct Disconnect {
    alive: tokio::sync::watch::Receiver<bool>,
}

#[napi]
impl Disconnect {
    #[napi]
    pub async fn wait(&self) -> Result<()> {
        let mut alive = self.alive.clone();
        let _ = alive.wait_for(|connected| !*connected).await;
        Ok(())
    }
}

#[napi(js_name = "connectOverCdp")]
pub async fn connect_over_cdp(
    endpoint: String,
    timeout: Option<f64>,
    headers_json: Option<String>,
) -> Result<Browser> {
    let inner = blocking(move || {
        rw::rustwright_connect_over_cdp_json(&endpoint, timeout, headers_json.as_deref())
    })
    .await?;
    Ok(Browser { inner })
}

#[napi]
pub struct Browser {
    inner: rw::RustwrightBrowser,
}

#[napi]
impl Browser {
    #[napi]
    pub fn disconnect_signal(&self) -> Disconnect {
        Disconnect {
            alive: self.inner.connection_signal(),
        }
    }

    #[napi]
    pub async fn close(&self) -> Result<()> {
        let browser = self.inner.clone();
        blocking(move || browser.close()).await
    }

    #[napi]
    pub fn version(&self) -> Result<String> {
        self.inner.version().map_err(engine_error)
    }

    #[napi(js_name = "wsEndpoint")]
    pub fn ws_endpoint(&self) -> String {
        self.inner.ws_endpoint()
    }

    #[napi(js_name = "isConnected")]
    pub fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }

    #[napi(js_name = "newContext")]
    pub async fn new_context(&self, options_json: Option<String>) -> Result<BrowserContext> {
        let browser = self.inner.clone();
        let inner = blocking(move || browser.new_context(options_json.as_deref())).await?;
        Ok(BrowserContext { inner })
    }

    #[napi(js_name = "defaultContext")]
    pub fn default_context(&self) -> BrowserContext {
        BrowserContext {
            inner: self.inner.default_context(),
        }
    }
}

#[napi]
pub struct BrowserContext {
    inner: rw::RustwrightBrowserContext,
}

#[napi]
impl BrowserContext {
    #[napi(js_name = "newPage")]
    pub async fn new_page(&self, background: Option<bool>) -> Result<Page> {
        let context = self.inner.clone();
        let inner =
            blocking(move || context.new_page_with_background(background.unwrap_or(false))).await?;
        Ok(Page { inner })
    }

    #[napi]
    pub async fn pages(&self, timeout: Option<f64>) -> Result<Vec<Page>> {
        let context = self.inner.clone();
        let pages = blocking(move || context.pages(timeout)).await?;
        Ok(pages.into_iter().map(|inner| Page { inner }).collect())
    }

    #[napi]
    pub async fn cookies(&self, urls: Vec<String>) -> Result<String> {
        let context = self.inner.clone();
        blocking(move || context.cookies(&urls)).await
    }

    #[napi(js_name = "cookiesForClear")]
    pub async fn cookies_for_clear(&self) -> Result<String> {
        let context = self.inner.clone();
        blocking(move || context.cookies_for_clear()).await
    }

    #[napi(js_name = "addCookies")]
    pub async fn add_cookies(&self, cookies_json: String) -> Result<()> {
        let context = self.inner.clone();
        blocking(move || context.add_cookies(&cookies_json)).await
    }

    #[napi(js_name = "clearCookies")]
    pub async fn clear_cookies(&self) -> Result<()> {
        let context = self.inner.clone();
        blocking(move || context.clear_cookies()).await
    }

    #[napi(js_name = "clockApply")]
    pub async fn clock_apply(
        &self,
        method: String,
        number: Option<String>,
        text: Option<String>,
    ) -> Result<()> {
        let context = self.inner.clone();
        blocking(move || {
            context.clock_apply(rw::ClockOp::parse(
                &method,
                number.as_deref(),
                text.as_deref(),
            )?)
        })
        .await
    }

    #[napi(js_name = "setOffline")]
    pub async fn set_offline(&self, offline: bool) -> Result<()> {
        let context = self.inner.clone();
        blocking(move || context.set_offline(offline)).await
    }

    #[napi]
    pub async fn close(&self, timeout: Option<f64>) -> Result<()> {
        let context = self.inner.clone();
        blocking(move || context.close(timeout)).await
    }
}

#[napi]
pub struct Page {
    inner: rw::RustwrightPage,
}

#[derive(Default, serde::Deserialize)]
struct ScreenshotOptions {
    quality: Option<String>,
    #[serde(flatten)]
    options: rw::ScreenshotOptions,
}

#[napi]
impl Page {
    #[napi(js_name = "targetId")]
    pub fn target_id(&self) -> String {
        self.inner.target_id()
    }

    #[napi(js_name = "setDefaultTimeout")]
    pub fn set_default_timeout(&self, timeout: f64) {
        self.inner
            .set_default_timeout((!timeout.is_nan()).then_some(timeout));
    }

    #[napi(js_name = "setDefaultNavigationTimeout")]
    pub fn set_default_navigation_timeout(&self, timeout: f64) {
        self.inner
            .set_default_navigation_timeout((!timeout.is_nan()).then_some(timeout));
    }

    #[napi(js_name = "setContextDefaultTimeout")]
    pub fn set_context_default_timeout(&self, timeout: f64) {
        self.inner
            .set_context_default_timeout((!timeout.is_nan()).then_some(timeout));
    }

    #[napi(js_name = "setContextDefaultNavigationTimeout")]
    pub fn set_context_default_navigation_timeout(&self, timeout: f64) {
        self.inner
            .set_context_default_navigation_timeout((!timeout.is_nan()).then_some(timeout));
    }

    #[napi]
    pub async fn goto(
        &self,
        url: String,
        wait_until: Option<String>,
        timeout: Option<f64>,
        referer: Option<String>,
    ) -> Result<String> {
        let page = self.inner.clone();
        blocking(move || page.goto(&url, wait_until.as_deref(), timeout, referer.as_deref())).await
    }

    /// The URL of the main frame, from the navigation events that the engine received.
    #[napi]
    pub fn url(&self) -> String {
        self.inner.url()
    }

    /// The time limit of a navigation call in milliseconds: the given value, or the default
    /// of the page or of its context. A call with no limit gives 24 hours.
    #[napi(js_name = "navigationTimeout")]
    pub fn navigation_timeout(&self, timeout: Option<f64>) -> f64 {
        self.inner.navigation_timeout(timeout).as_millis() as f64
    }

    #[napi]
    pub async fn reload(&self, wait_until: Option<String>, timeout: Option<f64>) -> Result<String> {
        let page = self.inner.clone();
        blocking(move || {
            let limit = page.navigation_timeout(timeout);
            page.reload_observed(wait_until.as_deref(), limit)
                .map(|navigation| navigation.response_json)
        })
        .await
    }

    #[napi(js_name = "goBack")]
    pub async fn go_back(
        &self,
        wait_until: Option<String>,
        timeout: Option<f64>,
    ) -> Result<String> {
        let page = self.inner.clone();
        blocking(move || page.go_back(wait_until.as_deref(), page.navigation_timeout(timeout)))
            .await
    }

    #[napi(js_name = "goForward")]
    pub async fn go_forward(
        &self,
        wait_until: Option<String>,
        timeout: Option<f64>,
    ) -> Result<String> {
        let page = self.inner.clone();
        blocking(move || page.go_forward(wait_until.as_deref(), page.navigation_timeout(timeout)))
            .await
    }

    #[napi(js_name = "waitForLoadState")]
    pub async fn wait_for_load_state(
        &self,
        state: Option<String>,
        timeout: Option<f64>,
    ) -> Result<()> {
        let page = self.inner.clone();
        blocking(move || {
            let limit = page.navigation_timeout(timeout);
            page.wait_for_load_state(state.as_deref().unwrap_or("load"), limit)
        })
        .await
    }

    /// Starts to record the navigations of the main frame. `waitForURL()` reads them.
    #[napi(js_name = "watchNavigations")]
    pub fn watch_navigations(
        &self,
        timeout: Option<f64>,
        state: Option<String>,
        pattern: Option<String>,
    ) -> Result<NavigationWatcher> {
        let limit = self.inner.navigation_timeout(timeout);
        let watch = self
            .inner
            .watch_url(limit, state.as_deref().unwrap_or("load"), pattern)
            .map_err(engine_error)?;
        Ok(NavigationWatcher {
            inner: Mutex::new(Some(Arc::new(watch))),
        })
    }

    #[napi]
    pub async fn click(&self, selector: String, timeout: Option<f64>) -> Result<()> {
        with_action_limit(&self.inner, timeout, move |page, timeout| {
            page.click(&selector, timeout)
        })
        .await
    }

    #[napi]
    pub async fn fill(&self, selector: String, value: String, timeout: Option<f64>) -> Result<()> {
        with_action_limit(&self.inner, timeout, move |page, timeout| {
            page.fill(&selector, &value, timeout)
        })
        .await
    }

    #[napi(js_name = "cachedFrameTree")]
    pub fn cached_frame_tree(&self) -> String {
        self.inner.cached_frame_tree()
    }

    #[napi]
    pub async fn webmcp(
        &self,
        frame_id: Option<String>,
        name: Option<String>,
        input_json: Option<String>,
        timeout: Option<f64>,
    ) -> Result<String> {
        with_action_limit(&self.inner, timeout, move |page, timeout| {
            page.webmcp(
                frame_id.as_deref(),
                name.as_deref(),
                input_json.as_deref(),
                timeout,
            )
        })
        .await
    }

    #[napi]
    pub async fn content(&self, include_shadow: Option<bool>) -> Result<String> {
        let page = self.inner.clone();
        blocking(move || page.content(include_shadow.unwrap_or(false))).await
    }

    #[napi]
    pub async fn title(&self, timeout: Option<f64>) -> Result<String> {
        with_action_limit(&self.inner, timeout, |page, timeout| page.title(timeout)).await
    }

    #[napi(js_name = "textContent")]
    pub async fn text_content(
        &self,
        selector: String,
        timeout: Option<f64>,
    ) -> Result<Option<String>> {
        with_action_limit(&self.inner, timeout, move |page, timeout| {
            page.text_content(&selector, timeout)
        })
        .await
    }

    #[napi]
    pub async fn evaluate(
        &self,
        expression: String,
        arg_json: Option<String>,
        timeout: Option<f64>,
    ) -> Result<String> {
        with_action_limit(&self.inner, timeout, move |page, timeout| {
            page.evaluate(&expression, arg_json.as_deref(), timeout)
        })
        .await
    }

    #[napi]
    pub async fn screenshot(&self, options_json: Option<String>) -> Result<Buffer> {
        let options = match options_json {
            Some(value) if !value.trim().is_empty() => {
                serde_json::from_str::<ScreenshotOptions>(&value).map_err(napi_error)?
            }
            _ => ScreenshotOptions::default(),
        };
        let page = self.inner.clone();
        let limit = page.action_timeout(options.options.timeout);
        let bytes = run_blocking(move || {
            page.screenshot_with_quality(options.options, options.quality.as_deref(), None)
        })
        .await?
        .map_err(|err| match err {
            rw::RwError::InvalidInput(message) => napi_error(message),
            other => limited_call_error(other, limit),
        })?;
        Ok(bytes.into())
    }

    #[napi]
    pub async fn close(&self, timeout: Option<f64>, run_before_unload: Option<bool>) -> Result<()> {
        let page = self.inner.clone();
        blocking(move || page.close(timeout, run_before_unload.unwrap_or(false))).await
    }
}

/// The navigations of the main frame of one page, from the call of `watchNavigations()` to
/// the call of `close()`.
#[napi]
pub struct NavigationWatcher {
    inner: Mutex<Option<Arc<rw::RustwrightDocumentWatch>>>,
}

#[napi]
impl NavigationWatcher {
    #[napi]
    pub fn current(&self) -> Result<String> {
        let guard = self.inner.lock().unwrap();
        let watch = guard.as_ref().ok_or_else(|| napi_error("watch closed"))?;
        Ok(watch.current_url())
    }

    #[napi]
    pub async fn next(&self) -> Result<String> {
        let watch = self.inner.lock().unwrap().clone();
        let watch = watch.ok_or_else(|| napi_error("watch closed"))?;
        blocking(move || watch.next_url()).await
    }

    #[napi(js_name = "waitForState")]
    pub async fn wait_for_state(&self, state: Option<String>) -> Result<()> {
        let watch = self.inner.lock().unwrap().clone();
        let watch = watch.ok_or_else(|| napi_error("watch closed"))?;
        blocking(move || watch.wait_for_state(state.as_deref().unwrap_or("load"))).await
    }

    /// Stops the recording. The engine then drops the navigations that nobody read.
    #[napi]
    pub fn close(&self) {
        self.inner.lock().unwrap().take();
    }
}
