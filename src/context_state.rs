//! Context defaults and enrollment. Only the page session table emits settings.
use super::*;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub(super) struct Size {
    pub width: i64,
    pub height: i64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub(super) struct Position {
    latitude: f64,
    longitude: f64,
    #[serde(default)]
    accuracy: f64,
}

// Pages use a map. API requests also need the original order on the wire.
fn ordered_headers<'de, D: Deserializer<'de>>(de: D) -> Result<http::Headers, D::Error> {
    struct Fields;
    impl<'de> Visitor<'de> for Fields {
        type Value = http::Headers;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a header map")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut headers = Vec::new();
            while let Some(field) = map.next_entry()? {
                headers.push(field);
            }
            Ok(headers)
        }
    }
    de.deserialize_map(Fields)
}

#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(super) struct BrowserContextOptions {
    pub proxy: Option<ProxyOptions>,
    pub viewport: Option<Size>,
    screen: Option<Size>,
    device_scale_factor: Option<f64>,
    is_mobile: bool,
    has_touch: bool,
    user_agent: Option<String>,
    locale: Option<String>,
    timezone_id: Option<String>,
    #[serde(deserialize_with = "ordered_headers")]
    pub extra_http_headers: http::Headers,
    http_credentials: Option<api_request::Credentials>,
    geolocation: Option<Position>,
    offline: bool,
    java_script_enabled: Option<bool>,
    bypass_csp: bool,
    ignore_https_errors: bool,
    color_scheme: Option<String>,
    reduced_motion: Option<String>,
    forced_colors: Option<String>,
    contrast: Option<String>,
}

impl BrowserContextOptions {
    fn location(&self) -> PageCommand {
        PageCommand::geolocation(
            self.geolocation
                .map(|p| (p.latitude, p.longitude, p.accuracy)),
        )
    }

    fn settings(&self, identity: &BrowserIdentity, popup: Option<Size>) -> Vec<PageCommand> {
        let mut plan = Vec::new();
        if self.has_touch {
            plan.push(PageCommand::touch(true, None));
        }
        let agent = self.user_agent.as_deref().filter(|s| !s.is_empty());
        let locale = self.locale.as_deref().filter(|s| !s.is_empty());
        if agent.is_some() || locale.is_some() || self.is_mobile {
            let default = identity.user_agent_override["userAgent"]
                .as_str()
                .unwrap_or_default();
            plan.push(PageCommand::user_agent(
                agent.unwrap_or(default),
                locale,
                Some(self.is_mobile),
            ));
        } else if !identity.user_agent_override.is_null() {
            plan.push(PageCommand::identity(identity.user_agent_override.clone()));
        }
        if let Some(locale) = locale {
            plan.push(PageCommand::locale(locale));
        }
        if let Some(zone) = self.timezone_id.as_deref().filter(|s| !s.is_empty()) {
            plan.push(PageCommand::timezone(zone));
        }
        if let Some(size) = self.viewport {
            let Size { width, height } = popup.unwrap_or(size);
            plan.push(PageCommand::metrics(
                width,
                height,
                self.device_scale_factor.unwrap_or(1.0),
                self.is_mobile,
                popup.or(self.screen).map(|s| (s.width, s.height)),
            ));
        }
        let features: Vec<_> = [
            ("prefers-color-scheme", &self.color_scheme),
            ("prefers-reduced-motion", &self.reduced_motion),
            ("forced-colors", &self.forced_colors),
            ("prefers-contrast", &self.contrast),
        ]
        .into_iter()
        .filter_map(|(name, v)| {
            v.as_ref()
                .map(|value| json!({ "name":name, "value":value }))
        })
        .collect();
        if !features.is_empty() {
            plan.push(PageCommand::media(None, json!(features)));
        }
        if self.geolocation.is_some() {
            plan.push(self.location());
        }
        if self.offline {
            plan.push(PageCommand::offline(true));
        }
        if self.bypass_csp {
            plan.push(PageCommand::bypass_csp(true));
        }
        if self.java_script_enabled == Some(false) {
            plan.push(PageCommand::disable_script(true));
        }
        if self.ignore_https_errors {
            plan.push(PageCommand::https(true));
        }
        if !self.extra_http_headers.is_empty() {
            plan.push(PageCommand::headers(
                self.extra_http_headers.iter().cloned().collect(),
            ));
        }
        plan
    }

    #[cfg(feature = "python")]
    fn auth(&self) -> Option<Auth> {
        let http = self
            .http_credentials
            .as_ref()
            .filter(|_| {
                !self
                    .extra_http_headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            })
            .map(|c| (c.username.clone(), c.password.clone(), c.origin.clone()));
        let proxy = self
            .proxy
            .as_ref()
            .filter(|p| p.username.is_some() || p.password.is_some())
            .map(|p| {
                (
                    p.username.clone().unwrap_or_default(),
                    p.password.clone().unwrap_or_default(),
                )
            });
        (http.is_some() || proxy.is_some()).then_some((http, proxy))
    }
}

#[cfg(feature = "python")]
pub(super) type Auth = (
    Option<(String, String, Option<String>)>,
    Option<(String, String)>,
);

#[cfg(feature = "python")]
pub(super) struct PendingAuth(pub Auth, pub broadcast::Receiver<Value>);

#[cfg(feature = "python")]
impl std::fmt::Debug for PendingAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingAuth")
    }
}

#[derive(Default)]
pub(super) struct ContextState {
    network_key: std::sync::OnceLock<u64>,
    pub options: BrowserContextOptions,
    pub closing: Arc<AtomicBool>,
    pub dialogs: Arc<AtomicUsize>,
    pub pages: HashMap<String, Weak<PageInner>>,
    pub clock: Option<Arc<tokio::sync::Mutex<Option<clock::ClockPlan>>>>,
    pub clock_update: Option<watch::Receiver<()>>,
    pub scripts: Vec<PageCommand>,
    pub revision: u64,
    pub submission: Arc<Mutex<()>>,
    #[cfg(feature = "python")]
    grants: HashMap<String, Vec<String>>,
    #[cfg(feature = "python")]
    permission_tail: Option<watch::Receiver<()>>,
}

pub(super) enum Change {
    Offline(bool),
    #[cfg(feature = "python")]
    Headers(http::Headers),
    #[cfg(feature = "python")]
    Geolocation(Option<Position>),
    #[cfg(feature = "python")]
    Script(PageCommand),
    #[cfg(feature = "python")]
    Remove(u64),
}

impl Change {
    fn is_removal(&self) -> bool {
        match self {
            #[cfg(feature = "python")]
            Self::Remove(_) => true,
            _ => false,
        }
    }
}

impl ContextState {
    pub(super) fn network_key(&self, client: &CdpClient) -> u64 {
        *self.network_key.get_or_init(|| client.delivery.object())
    }

    pub fn new(options: BrowserContextOptions) -> Self {
        Self {
            options,
            ..Self::default()
        }
    }

    pub fn enroll(
        &mut self,
        page: &Arc<PageInner>,
        kind: SessionKind,
        popup: Option<Size>,
    ) -> page_state::SessionEntry {
        self.pages
            .insert(page.session_id.clone(), Arc::downgrade(page));
        let mut frames = page.frame_state.lock().unwrap();
        let state = &mut frames.page;
        state.settings = self.options.settings(&page.browser.identity, popup);
        state.headers = self.options.extra_http_headers.iter().cloned().collect();
        state.scripts.clone_from(&self.scripts);
        state.context_revision = self.revision;
        state.closing = self.closing.clone();
        state.context_submission = self.submission.clone();
        #[cfg(feature = "python")]
        if let Some(auth) = self.options.auth() {
            state.auth = Some(PendingAuth(auth, page.browser.client.subscribe()));
            state.settings.push(PageCommand::auth());
        }
        state.attach(
            &page.session_id,
            &page.target_id,
            page.registry_generation,
            kind,
            !page.browser.owned,
        )
    }

    fn update(&mut self, change: Change) -> (PageCommand, Option<Change>) {
        self.revision += 1;
        match change {
            Change::Offline(value) => {
                let prior = std::mem::replace(&mut self.options.offline, value);
                (PageCommand::offline(value), Some(Change::Offline(prior)))
            }
            #[cfg(feature = "python")]
            Change::Headers(headers) => {
                let prior =
                    std::mem::replace(&mut self.options.extra_http_headers, headers.clone());
                (
                    PageCommand::headers(headers.into_iter().collect()),
                    Some(Change::Headers(prior)),
                )
            }
            #[cfg(feature = "python")]
            Change::Geolocation(position) => {
                let prior = std::mem::replace(&mut self.options.geolocation, position);
                // Clearing sends an unavailable position to live pages. New targets use Chromium defaults.
                (self.options.location(), Some(Change::Geolocation(prior)))
            }
            #[cfg(feature = "python")]
            Change::Script(script) => {
                self.scripts.push(script.clone());
                let id = script.script_id();
                (script, Some(Change::Remove(id)))
            }
            #[cfg(feature = "python")]
            Change::Remove(id) => {
                self.scripts.retain(|s| s.script_id() != id);
                (PageCommand::remove_script(id), None)
            }
        }
    }
}

impl ContextInner {
    pub(super) fn request_options(&self) -> RwResult<api_request::Options> {
        self.with_state(|state| {
            let o = &state.options;
            let agent = o
                .user_agent
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| self.browser.identity.user_agent_override["userAgent"].as_str());
            api_request::Options {
                headers: o.extra_http_headers.clone(),
                credentials: o.http_credentials.clone().into_iter().collect(),
                user_agent: agent.map(str::to_owned),
                proxy: o.proxy.clone(),
                ignore_https_errors: o.ignore_https_errors,
                ..Default::default()
            }
        })
    }

    fn with_state<T>(&self, f: impl FnOnce(&mut ContextState) -> T) -> RwResult<T> {
        self.browser
            .state()
            .contexts
            .get_mut(&self.context_id)
            .map(f)
            .ok_or(RwError::TargetClosed(TargetClosedKind::Context))
    }

    #[cfg(feature = "python")]
    pub async fn permissions(
        &self,
        grant: Option<(String, Vec<String>)>,
        timeout: Duration,
    ) -> RwResult<()> {
        // Chromium replaces the whole grant for an origin. Serialize the read,
        // possible fallback and commit without holding the state lock.
        let (_turn, tail) = watch::channel(());
        let prior = self.with_state(|c| c.permission_tail.replace(tail))?;
        if let Some(mut wait) = prior {
            let _ = wait.changed().await;
        }
        let mut params = json!({});
        if let Some(id) = &self.context_id {
            params["browserContextId"] = json!(id);
        }
        let client = &self.browser.client;
        let Some((origin, requested)) = grant else {
            client
                .send("Browser.resetPermissions", params, None, timeout)
                .await?;
            return self.with_state(|c| c.grants.clear());
        };
        let mut grants = self.with_state(|c| c.grants.get(&origin).cloned().unwrap_or_default())?;
        for item in requested {
            if !grants.contains(&item) {
                grants.push(item);
            }
        }
        if !origin.is_empty() {
            params["origin"] = json!(origin);
        }
        let values = json!(grants);
        params["permissions"] = map_chromium_permissions(&values, false)?;
        let deadline = OperationDeadline::new(timeout);
        if let Err(error) = client
            .send("Browser.grantPermissions", params.clone(), None, timeout)
            .await
        {
            let fallback = map_chromium_permissions(&values, true)?;
            if params["permissions"] == fallback {
                return Err(error);
            }
            params["permissions"] = fallback;
            client
                .send(
                    "Browser.grantPermissions",
                    params,
                    None,
                    deadline.remaining()?,
                )
                .await?;
        }
        self.with_state(|c| {
            c.grants.insert(origin, grants);
        })
    }

    pub async fn change(&self, change: Change, timeout: Duration) -> RwResult<()> {
        let gate = self.with_state(|c| c.submission.clone())?;
        let deadline = OperationDeadline::new(timeout);
        let mut pending = change;
        let mut rollback: Option<(u64, RwError)> = None;
        loop {
            let (revision, undo, queued) = {
                // Serialize submissions, never replies. The reader only takes runtime state.
                let _order = gate.lock().unwrap();
                let result = self.with_state(|context| {
                    if let Some((failed, _)) = &rollback {
                        if *failed != context.revision && !pending.is_removal() {
                            return None;
                        }
                    }
                    let (command, undo) = context.update(pending);
                    let live = context
                        .pages
                        .values()
                        .filter_map(Weak::upgrade)
                        .collect::<Vec<_>>();
                    Some((context.revision, command, undo, live))
                });
                let (revision, command, undo, live) = match result {
                    Ok(Some(batch)) => batch,
                    Err(error) => return Err(rollback.map_or(error, |(_, original)| original)),
                    Ok(None) => {
                        return Err(rollback
                            .expect("only a superseded rollback skips submission")
                            .1)
                    }
                };
                let queued = live
                    .iter()
                    .filter(|p| !p.has_ended())
                    .map(|page| page.queue_change(command.clone(), deadline, Some(revision)))
                    .collect::<Vec<_>>();
                (revision, undo, queued)
            };
            let result = futures_util::future::join_all(queued)
                .await
                .into_iter()
                .try_for_each(|result| match result {
                    Err(error) if page_state::ended(&error) => Ok(()),
                    other => other,
                });
            if let Some((_, error)) = rollback {
                return Err(error);
            }
            match (result, undo) {
                (Err(error @ (RwError::Cdp { .. } | RwError::Message(_))), Some(undo)) => {
                    pending = undo;
                    rollback = Some((revision, error));
                }
                (result, _) => return result,
            }
        }
    }
}

// The task owns the page. Neither the browser nor the context holds a strong
// reference back to it. Undelivered creations still belong to their drop guard.
impl PageInner {
    pub fn retain_until_closed(self: &Arc<Self>) {
        if std::mem::replace(&mut self.frame_state.lock().unwrap().page.retained, true) {
            return;
        }
        let mut owner = self.browser.state().owner_gone.clone();
        let page = self.clone();
        self.browser.runtime.spawn(async move {
            let mut alive = page.browser.client.alive_tx.subscribe();
            let mut lifecycle = page.lifecycle.changed.subscribe();
            while page.browser.client.is_connected() && !page.has_ended() {
                let Ok(change) = page.document_change() else {
                    break;
                };
                tokio::select! {
                    _ = owner.changed() => break,
                    _ = alive.changed() => break,
                    _ = lifecycle.changed() => (),
                    _ = change => (),
                }
            }
            let mut state = page.browser.state();
            if let Some(context) = state.contexts.get_mut(&page.context_id) {
                context.pages.remove(&page.session_id);
            }
        });
    }
}

pub(super) fn window_size(features: &Value) -> Option<Size> {
    let dimension = |prefix: &str| {
        features
            .as_array()?
            .iter()
            .find_map(|v| v.as_str()?.strip_prefix(prefix)?.parse::<i64>().ok())
            .filter(|v| *v > 0)
    };
    Some(Size {
        width: dimension("width=")?,
        height: dimension("height=")?,
    })
}
