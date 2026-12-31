//! Page settings and the physical sessions that receive them. Frame ownership
//! and document lifetimes stay in PageFrameState and Documents.
use super::*;
use startup_timing::Phase;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SessionKind {
    #[default]
    Page,
    Existing,
    Popup,
    Frame,
    Private,
}

impl SessionKind {
    pub(super) fn is_frame(self) -> bool {
        self == Self::Frame
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SessionPhase {
    Attached,
    SettingUp,
    Ready,
    Failed,
    Ended,
}

#[derive(Clone, Debug)]
pub(super) struct SessionEntry {
    pub session_id: String,
    pub target_id: String,
    pub frame_id: String,
    pub kind: SessionKind,
    pub generation: u64,
    pub phase: SessionPhase,
    pub routable: bool,
    pub domain_enabled: bool,
    // Some until setup takes the snapshot. Each live change has its own receipt.
    pending: Option<Vec<PageCommand>>,
    detect_crash: bool,
    identifiers: ScriptIds,
    snapshot_revision: u64,
    acknowledged_revision: u64,
}

impl SessionEntry {
    pub(super) fn new(id: &str, target: &str, generation: u64, kind: SessionKind) -> Self {
        Self {
            session_id: id.into(),
            target_id: target.into(),
            frame_id: target.into(),
            kind,
            generation,
            phase: SessionPhase::Attached,
            routable: false,
            domain_enabled: false,
            pending: Some(vec![]),
            detect_crash: false,
            identifiers: Arc::default(),
            snapshot_revision: 0,
            acknowledged_revision: 0,
        }
    }

    fn pin(&self) -> FrameSessionPin {
        FrameSessionPin {
            session_id: self.session_id.clone(),
            generation: self.generation,
        }
    }
}

type ScriptIds = Arc<Mutex<HashMap<u64, Option<String>>>>;

#[derive(Debug, Default)]
pub(super) struct PageState {
    pub sessions: HashMap<String, SessionEntry>,
    submission: Arc<Mutex<()>>,
    pub context_submission: Arc<Mutex<()>>,
    pub scripts: Vec<PageCommand>,
    pub settings: Vec<PageCommand>,
    pub context_revision: u64,
    pub closing: Arc<AtomicBool>,
    pub retained: bool,
    pub headers: HashMap<String, String>,
    overrides: HashMap<String, String>,
}

impl PageState {
    pub(super) fn new(main: &str) -> Self {
        let mut page = Self::default();
        let mut entry = SessionEntry::new(main, main, 0, SessionKind::Page);
        entry.phase = SessionPhase::Ready;
        entry.pending = None;
        page.sessions.insert(main.into(), entry);
        page
    }

    pub(super) fn emulation(&self) -> (Option<(i64, i64, f64)>, bool) {
        let touch = self.settings.iter().any(|c| {
            c.method == "Emulation.setTouchEmulationEnabled" && c.params["enabled"] == true
        });
        (self.viewport(), touch)
    }

    fn viewport(&self) -> Option<(i64, i64, f64)> {
        let params = &self
            .settings
            .iter()
            .find(|c| c.method == "Emulation.setDeviceMetricsOverride")?
            .params;
        Some((
            params["width"].as_i64()?,
            params["height"].as_i64()?,
            params["deviceScaleFactor"].as_f64()?,
        ))
    }

    #[cfg(feature = "python")]
    pub fn referer(&self) -> Option<String> {
        self.overrides
            .iter()
            .chain(&self.headers)
            .find(|(key, _)| key.eq_ignore_ascii_case("referer"))
            .map(|(_, value)| value.clone())
    }

    pub fn resize(&self, width: i64, height: i64) -> PageCommand {
        let old = self
            .settings
            .iter()
            .find(|c| c.method == "Emulation.setDeviceMetricsOverride")
            .map(|c| &c.params);
        let scale = old
            .and_then(|p| p["deviceScaleFactor"].as_f64())
            .unwrap_or(1.0);
        let mobile = old.is_some_and(|p| p["mobile"] == true);
        PageCommand::metrics(width, height, scale, mobile, None)
    }

    pub(super) fn attach(
        &mut self,
        id: &str,
        target: &str,
        generation: u64,
        kind: SessionKind,
        connected: bool,
    ) -> SessionEntry {
        let mut entry = SessionEntry::new(id, target, generation, kind);
        entry.phase = SessionPhase::SettingUp;
        entry.detect_crash = kind == SessionKind::Existing && connected;
        self.sessions.insert(id.into(), entry.clone());
        entry
    }

    pub(super) fn clear(&mut self) {
        self.sessions.clear();
        self.settings.clear();
        self.scripts.clear();
        self.headers.clear();
        self.overrides.clear();
    }

    pub(super) fn set_fetch(&mut self, routes: bool, auth: bool) {
        self.settings
            .retain(|c| !matches!(c.method, "Fetch.enable" | "Network.setCacheDisabled"));
        if routes {
            self.settings.push(PageCommand::cache(true));
        }
        if auth || routes {
            self.settings.push(PageCommand::fetch(auth));
        }
    }

    pub(super) fn frames(&self) -> impl Iterator<Item = (&String, &String)> {
        self.sessions
            .values()
            .filter(|entry| entry.kind.is_frame())
            .map(|entry| (&entry.session_id, &entry.frame_id))
    }

    pub(super) fn register_frame(&mut self, id: &str, frame: &str, generation: u64) {
        self.sessions.insert(
            id.into(),
            SessionEntry::new(id, frame, generation, SessionKind::Frame),
        );
    }

    pub(super) fn root(&self, id: &str) -> Option<&String> {
        self.sessions
            .get(id)
            .filter(|entry| entry.kind.is_frame())
            .map(|entry| &entry.frame_id)
    }

    pub(super) fn routable(&self, id: &str) -> bool {
        self.sessions
            .get(id)
            .is_some_and(|s| s.routable && s.phase != SessionPhase::Ended)
    }

    pub(super) fn fail_frame(&mut self, id: &str, frame_id: &str) {
        if let Some(entry) = self
            .sessions
            .get_mut(id)
            .filter(|s| s.kind.is_frame() && s.frame_id == frame_id)
        {
            entry.phase = SessionPhase::Failed;
            entry.routable = false;
            entry.pending = None;
        }
    }

    pub(super) fn ready(&self, id: &str) -> bool {
        self.sessions
            .get(id)
            .is_some_and(|s| s.phase == SessionPhase::Ready)
    }

    pub(super) fn domain_enabled(&self, id: &str) -> bool {
        self.sessions.get(id).is_some_and(|s| s.domain_enabled)
    }

    #[cfg(test)]
    pub(super) fn started(&self, id: &str) -> bool {
        self.sessions
            .get(id)
            .is_some_and(|s| matches!(s.phase, SessionPhase::SettingUp | SessionPhase::Ready))
    }

    fn current(&self, pin: &FrameSessionPin) -> bool {
        self.sessions.get(&pin.session_id).is_some_and(|entry| {
            entry.generation == pin.generation && entry.phase != SessionPhase::Ended
        })
    }

    pub(super) fn mark_ready(&mut self, session: &SessionEntry) {
        if self.current(&session.pin()) {
            let entry = self.sessions.get_mut(&session.session_id).unwrap();
            entry.phase = SessionPhase::Ready;
            entry.routable = true;
        }
    }

    pub(super) fn remember(
        &mut self,
        mut command: PageCommand,
    ) -> (PageCommand, Option<PageCommand>) {
        command.rejection = Some(Arc::default());
        if command.rule == Rule::Remove {
            self.scripts.retain(|c| c.id != command.id);
            return (command, None);
        }
        if command.method == "Network.setExtraHTTPHeaders" {
            let headers =
                serde_json::from_value(command.params["headers"].take()).unwrap_or_default();
            if command.rule == Rule::PageHeaders {
                self.overrides = headers;
            } else {
                self.headers = headers;
            }
            let mut merged = self.headers.clone();
            merged.retain(|k, _| !self.overrides.keys().any(|key| key.eq_ignore_ascii_case(k)));
            merged.extend(self.overrides.clone());
            command.params["headers"] = json!(merged);
        }

        if command.rule == Rule::Script {
            command.rule = Rule::Register;
            self.scripts.push(command.clone());
            return (command, None);
        }
        let previous = self
            .settings
            .iter()
            .position(|c| c.method == command.method)
            .map(|i| self.settings.remove(i));
        if command.rule == Rule::MediaChange {
            let changes = &command.params;
            let mut params = previous
                .as_ref()
                .map(|c| c.params.clone())
                .unwrap_or_else(|| json!({"features":[]}));
            if let Some(media) = changes.get("media") {
                params["media"] = json!(media.as_str().unwrap_or_default());
            }
            let features = params["features"].as_array_mut().unwrap();
            for (key, name) in [
                ("color_scheme", "prefers-color-scheme"),
                ("reduced_motion", "prefers-reduced-motion"),
                ("forced_colors", "forced-colors"),
                ("contrast", "prefers-contrast"),
            ] {
                if let Some(value) = changes.get(key) {
                    features.retain(|f| f["name"] != name);
                    if !value.is_null() {
                        features.push(json!({"name":name, "value":value}));
                    }
                }
            }
            command.rule = Rule::Media;
            command.params = params;
        }
        if command.rule == Rule::Offline
            && command.params["offline"] == false
            && !previous.as_ref().is_some_and(|c| c.rule == Rule::Offline)
        {
            // An always-online page has no renderer override to clear on private sessions.
            command.rule = Rule::Required;
        }
        self.settings.push(command.clone());
        (command, previous)
    }

    #[cfg(any(feature = "python", test))]
    pub(super) fn attach_private(&mut self, client: &CdpClient, id: &str, owner: &str) {
        let Some(main) = self.sessions.get(owner) else {
            return;
        };
        let mut entry =
            SessionEntry::new(id, &main.target_id, main.generation, SessionKind::Private);
        entry.phase = SessionPhase::Ready;
        entry.pending = None;
        // The history dispatcher holds the transport gate. Write the initial snapshot
        // with private IDs before exposing the entry to setters.
        for &step in plan(entry.kind, false).iter().copied().flatten() {
            for cmd in self.commands(&entry, step) {
                page_history::send(client, Some(id), cmd.method, cmd.params);
            }
        }
        self.sessions.insert(id.into(), entry);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Required,
    Tree,
    Optional,
    Binding,
    Focus,
    Identity,
    Media,
    MainOnly,
    Script,
    Register,
    Remove,
    PageHeaders,
    MediaChange,
    Offline,
    AutoAttach,
}

#[derive(Clone, Debug)]
pub(super) struct PageCommand {
    pub method: &'static str,
    pub params: Value,
    rule: Rule,
    id: u64,
    clock: bool,
    identifiers: Option<ScriptIds>,
    applied: Option<watch::Sender<Option<Result<(), String>>>>,
    // All copies of one setter share this flag, even for identical values.
    rejection: Option<Arc<AtomicBool>>,
}

impl PageCommand {
    fn new(method: &'static str, params: Value, rule: Rule) -> Self {
        Self {
            method,
            params,
            rule,
            id: 0,
            clock: false,
            identifiers: None,
            applied: None,
            rejection: None,
        }
    }

    fn same_change(&self, other: &Self) -> bool {
        self.rejection
            .as_ref()
            .zip(other.rejection.as_ref())
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
    }

    fn cache(disabled: bool) -> Self {
        Self::new(
            "Network.setCacheDisabled",
            json!({"cacheDisabled":disabled}),
            Rule::Required,
        )
    }

    fn fetch(auth: bool) -> Self {
        Self::new(
            "Fetch.enable",
            json!({"handleAuthRequests":auth,"patterns":[{"urlPattern":"*"}]}),
            Rule::Required,
        )
    }

    pub(super) fn network() -> Self {
        Self::new("Network.enable", json!({}), Rule::Required)
    }

    pub(super) fn domains() -> [Self; 4] {
        [
            Self::new("Page.enable", json!({}), Rule::Required),
            Self::new("Page.getFrameTree", json!({}), Rule::Tree),
            Self::new(
                "Page.setLifecycleEventsEnabled",
                json!({"enabled":true}),
                Rule::Optional,
            ),
            Self::new("DOM.enable", json!({}), Rule::Required),
        ]
    }

    fn inspector() -> Self {
        // An already crashed tab may never answer the other domain commands.
        Self::new("Inspector.enable", json!({}), Rule::Optional)
    }

    #[cfg(feature = "python")]
    pub(super) fn binding_runtime() -> Self {
        // Only pages that expose a binding need V8 to install it in future contexts.
        Self::new("Runtime.enable", json!({}), Rule::Required)
    }

    #[cfg(feature = "python")]
    pub(super) fn user_binding(name: &str) -> Self {
        // Register and replay in the same order as the wrapper scripts.
        Self::new("Runtime.addBinding", json!({"name":name}), Rule::Script)
    }

    pub(super) fn binding() -> Self {
        Self::new(
            "Runtime.addBinding",
            json!({
                "name": ACTION_DISPATCH_BINDING_NAME,
                "executionContextName": FRAME_UTILITY_WORLD_NAME,
            }),
            Rule::Binding,
        )
    }

    fn focus() -> Self {
        Self::new(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled":true}),
            Rule::Focus,
        )
    }

    fn chooser() -> Self {
        Self::new(
            "Page.setInterceptFileChooserDialog",
            json!({"enabled":true}),
            Rule::Required,
        )
    }

    pub(super) fn auto_attach() -> Self {
        // Filtering out workers while pausing children can leave a worker
        // waiting without a session on which we can resume it.
        Self::new(
            "Target.setAutoAttach",
            json!({"autoAttach":true, "flatten":true, "waitForDebuggerOnStart":true}),
            Rule::AutoAttach,
        )
    }

    pub(super) fn identity(params: Value) -> Self {
        Self::new("Emulation.setUserAgentOverride", params, Rule::Identity)
    }

    pub(super) fn user_agent(agent: &str, language: Option<&str>, mobile: Option<bool>) -> Self {
        let mut params = json!({"userAgent":agent, "userAgentMetadata":stealth_user_agent_metadata(agent, mobile)});
        if let Some(language) = language {
            params["acceptLanguage"] = json!(language);
        }
        Self::identity(params)
    }

    pub(super) fn script(source: &str, immediate: bool) -> Self {
        let mut params = json!({"source":source});
        if immediate {
            params["runImmediately"] = json!(true);
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut script = Self::new(
            "Page.addScriptToEvaluateOnNewDocument",
            params,
            Rule::Script,
        );
        script.id = NEXT.fetch_add(1, Ordering::Relaxed);
        script
    }

    pub(super) fn clock_script(source: &str, immediate: bool) -> Self {
        let mut command = Self::script(source, immediate);
        command.clock = true;
        command
    }

    pub(super) fn for_new_documents(mut self) -> Self {
        self.rule = Rule::Script;
        self.rejection = None;
        if self.clock {
            self.params["runImmediately"] = json!(true);
        } else {
            self.params
                .as_object_mut()
                .unwrap()
                .remove("runImmediately");
        }
        self
    }

    pub fn script_id(&self) -> u64 {
        self.id
    }

    pub fn remove_script(id: u64) -> Self {
        let mut command = Self::new(
            "Page.removeScriptToEvaluateOnNewDocument",
            json!({}),
            Rule::Remove,
        );
        command.id = id;
        command
    }

    pub(super) fn metrics(
        width: i64,
        height: i64,
        scale: f64,
        mobile: bool,
        screen: Option<(i64, i64)>,
    ) -> Self {
        let (w, h) = screen.unwrap_or((width, height));
        let mut params = json!({"width":width,"height":height,"deviceScaleFactor":scale,"mobile":mobile,
            "screenOrientation":device_screen_orientation(w, h, mobile)});
        if screen.is_some() || (width > 0 && height > 0) {
            params["screenWidth"] = json!(w);
            params["screenHeight"] = json!(h);
        }
        Self::new("Emulation.setDeviceMetricsOverride", params, Rule::MainOnly)
    }

    pub(super) fn offline(offline: bool) -> Self {
        Self::new(
            "Network.emulateNetworkConditions",
            json!({
                "offline":offline, "latency":0, "downloadThroughput":-1, "uploadThroughput":-1,
            }),
            Rule::Offline,
        )
    }

    pub(super) fn headers(headers: HashMap<String, String>) -> Self {
        Self::new(
            "Network.setExtraHTTPHeaders",
            json!({"headers":headers}),
            Rule::Required,
        )
    }

    #[cfg(feature = "python")]
    pub fn page_headers(headers: HashMap<String, String>) -> Self {
        let mut command = Self::headers(headers);
        command.rule = Rule::PageHeaders;
        command
    }

    #[cfg(feature = "python")]
    pub fn media_change(changes: Value) -> Self {
        Self::new("Emulation.setEmulatedMedia", changes, Rule::MediaChange)
    }

    pub(super) fn media(media: Option<&str>, features: Value) -> Self {
        let mut params = json!({"features":features});
        if let Some(media) = media.filter(|m| *m != "no-preference") {
            params["media"] = json!(media);
        }
        Self::new("Emulation.setEmulatedMedia", params, Rule::Media)
    }

    fn for_session(&self, kind: SessionKind) -> Option<Self> {
        match (kind, self.rule) {
            // Chrome restores media type and identity from each session on a renderer swap.
            (SessionKind::Private, Rule::Media) => Some(Self::new(
                self.method,
                json!({"media":self.params["media"].as_str().unwrap_or_default()}),
                Rule::Optional,
            )),
            // Private agents restore navigator.onLine after navigation. They must
            // never own network emulation, which would end when the reader detaches.
            (SessionKind::Private, Rule::Offline) => Some(Self::new(
                "Network.overrideNetworkState",
                self.params.clone(),
                Rule::Optional,
            )),
            (SessionKind::Private, Rule::Identity) => {
                Some(Self::new(self.method, self.params.clone(), Rule::Optional))
            }
            (SessionKind::Private, _) => None,
            (kind, Rule::MainOnly) if kind.is_frame() => None,
            _ => Some(self.clone()),
        }
    }

    pub(super) fn enqueue(
        self,
        client: &CdpClient,
        id: &str,
        timeout: Duration,
    ) -> RwResult<QueuedCdpCommand> {
        client.enqueue(self.method, self.params, Some(id), timeout)
    }

    async fn wait(
        self,
        queued: RwResult<QueuedCdpCommand>,
        deadline: OperationDeadline,
        client: &CdpClient,
        session: &str,
    ) -> RwResult<()> {
        let result = queued?.wait_with_deadline(Some(deadline.at)).await;
        let result = match result {
            Ok(reply) => {
                if let (Some(ids), Some(identifier)) =
                    (&self.identifiers, reply["identifier"].as_str())
                {
                    // A removal can win the race with the registration reply.
                    let removed =
                        ids.lock().unwrap().insert(self.id, Some(identifier.into())) == Some(None);
                    if removed {
                        ids.lock().unwrap().remove(&self.id);
                        client
                            .send(
                                "Page.removeScriptToEvaluateOnNewDocument",
                                json!({"identifier":identifier}),
                                Some(session),
                                deadline.remaining()?,
                            )
                            .await?;
                    }
                }
                Ok(())
            }
            Err(e) if ended(&e) => Err(RwError::TargetClosed(TargetClosedKind::Target)),
            Err(RwError::Cdp { message, .. })
                if self.method == "Emulation.setLocaleOverride"
                    && message.contains("Another locale override is already in effect") =>
            {
                Ok(())
            }
            Err(RwError::Cdp { message, .. })
                if self.method == "Emulation.setTimezoneOverride"
                    && message.contains("Timezone override is already in effect") =>
            {
                Ok(())
            }
            Err(RwError::Cdp { message, .. })
                if self.method == "Emulation.setTimezoneOverride"
                    && message.contains("Invalid timezone") =>
            {
                Err(RwError::Message(format!(
                    "Invalid timezone ID: {}",
                    self.params["timezoneId"].as_str().unwrap_or_default()
                )))
            }
            Err(RwError::Cdp { method, message })
                if self.method == "Emulation.setDeviceMetricsOverride"
                    && message.starts_with("Width and height values must be positive") =>
            {
                Err(RwError::Cdp {
                    method,
                    message: message.replacen("Width", "Screen width", 1),
                })
            }
            Err(error) if self.rule == Rule::Binding => binding_result(Err(error)),
            Err(error) => Err(error),
        };
        if matches!(result, Err(RwError::Cdp { .. } | RwError::Message(_))) {
            if let Some(rejected) = self.rejection {
                rejected.store(true, Ordering::Release);
            }
        }
        if let Some(applied) = self.applied {
            applied.send_replace(Some(
                result.as_ref().map(|_| ()).map_err(ToString::to_string),
            ));
        }
        result
    }
}

impl PageCommand {
    pub(super) fn touch(enabled: bool, points: Option<u32>) -> Self {
        let mut params = json!({"enabled":enabled});
        if enabled {
            params["maxTouchPoints"] = json!(points.unwrap_or(1));
        }
        Self::new("Emulation.setTouchEmulationEnabled", params, Rule::Required)
    }

    pub(super) fn geolocation(position: Option<(f64, f64, f64)>) -> Self {
        let params = position.map_or_else(|| json!({}), |(latitude,longitude,accuracy)| json!({ "latitude":latitude, "longitude":longitude, "accuracy":accuracy }));
        Self::new("Emulation.setGeolocationOverride", params, Rule::MainOnly)
    }

    pub(super) fn locale(locale: &str) -> Self {
        Self::new(
            "Emulation.setLocaleOverride",
            json!({"locale":locale}),
            Rule::Required,
        )
    }

    pub(super) fn timezone(id: &str) -> Self {
        Self::new(
            "Emulation.setTimezoneOverride",
            json!({"timezoneId":id}),
            Rule::Required,
        )
    }

    pub(super) fn bypass_csp(enabled: bool) -> Self {
        Self::new(
            "Page.setBypassCSP",
            json!({"enabled":enabled}),
            Rule::Required,
        )
    }

    #[cfg(feature = "python")]
    pub(super) fn bypass_worker(enabled: bool) -> Self {
        Self::new(
            "Network.setBypassServiceWorker",
            json!({"bypass":enabled}),
            Rule::Required,
        )
    }

    pub(super) fn disable_script(disabled: bool) -> Self {
        Self::new(
            "Emulation.setScriptExecutionDisabled",
            json!({"value":disabled}),
            Rule::Required,
        )
    }

    pub(super) fn https(ignore: bool) -> Self {
        Self::new(
            "Security.setIgnoreCertificateErrors",
            json!({"ignore":ignore}),
            Rule::Required,
        )
    }
}

pub(super) fn ended(error: &RwError) -> bool {
    matches!(error, RwError::TargetClosed(_))
        || is_cdp_session_loss(error)
        || reply_says_target_is_gone(error)
        || matches!(error, RwError::Cdp { message, .. } if message.contains("Session closed") || message.contains("Target closed"))
}

pub(super) fn binding_result(result: RwResult<Value>) -> RwResult<()> {
    match result {
        Ok(_) => Ok(()),
        Err(RwError::Cdp { message, .. }) if message.contains("already exists") => Ok(()),
        Err(error @ RwError::Cdp { .. }) => Err(RwError::Message(format!(
            "Rustwright action dispatch binding registration failed: {error}"
        ))),
        Err(error) => Err(error),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    ArmFrame,
    Network,
    Domains,
    Binding,
    Controls,
    Settings,
    Scripts,
    Children,
}

impl Step {
    fn phase(self) -> Phase {
        match self {
            Self::Network | Self::Domains => Phase::PageDomains,
            Self::Binding | Self::Controls => Phase::PageOptionalAttach,
            Self::Settings | Self::Scripts => Phase::PageStealth,
            Self::ArmFrame | Self::Children => Phase::PageIframeAttach,
        }
    }
}

// Apply emulation before domain setup, bindings, focus or immediate scripts
// can create a script context. The initial blank window may already exist.
// Arm children before an init script can create one.
// Held pages, popups, remote frames and workers skip inapplicable steps.
// Network must see the first request. Resume goes last.
const INITIAL: &[Step] = &[
    Step::Network,
    Step::Settings,
    Step::Domains,
    Step::Children,
    Step::Binding,
    Step::Controls,
    Step::Scripts,
];

fn plan(kind: SessionKind, held: bool) -> &'static [&'static [Step]] {
    use Step::*;
    match kind {
        SessionKind::Page | SessionKind::Popup => &[INITIAL],
        SessionKind::Frame if held => &[INITIAL],
        // A running external tab must stop at the first rejected group.
        SessionKind::Existing => &[
            &[Domains, Network],
            &[Binding],
            &[Controls],
            &[Settings],
            &[Scripts],
            &[Children],
        ],
        SessionKind::Frame => &[
            &[ArmFrame],
            &[Domains, Network, Binding],
            &[Controls, Settings, Scripts],
        ],
        SessionKind::Private => &[&[Settings]],
    }
}

impl PageState {
    fn commands(&self, session: &SessionEntry, step: Step) -> Vec<PageCommand> {
        let pending = session.pending.as_deref().unwrap_or_default();
        match step {
            Step::Domains => Vec::from(PageCommand::domains()),
            Step::Network => {
                let mut commands = vec![PageCommand::network()];
                if session.detect_crash {
                    commands.push(PageCommand::inspector());
                }
                commands
            }
            Step::Binding => vec![PageCommand::binding()],
            Step::Controls => vec![PageCommand::focus(), PageCommand::chooser()],
            Step::Settings if session.kind == SessionKind::Private => {
                // A reader restores identity and media before renderer connectivity,
                // regardless of the order in which the page changed them.
                let mut settings: Vec<_> = self.settings.iter().collect();
                settings.sort_by_key(|cmd| match cmd.rule {
                    Rule::Identity => 0,
                    Rule::Media => 1,
                    _ => 2,
                });
                settings
                    .into_iter()
                    .filter_map(|cmd| cmd.for_session(session.kind))
                    .collect()
            }
            Step::Settings => self
                .settings
                .iter()
                .filter(|cmd| !pending.iter().any(|p| p.method == cmd.method))
                .filter_map(|cmd| {
                    // A replay on a later session cannot decide an earlier setter's result.
                    let mut replay = cmd.for_session(session.kind)?;
                    replay.rejection = None;
                    Some(replay)
                })
                .chain(pending.iter().filter(|c| c.rule != Rule::Register).cloned())
                .collect(),
            Step::Scripts => {
                let mut scripts = vec![PageCommand::script(stealth_init_script(), false)];
                for script in &self.scripts {
                    if let Some(pending) = pending.iter().find(|c| c.same_change(script)) {
                        scripts.push(pending.clone());
                    } else {
                        scripts.push(script.clone().for_new_documents());
                    }
                }
                scripts
            }
            Step::ArmFrame | Step::Children => vec![PageCommand::auto_attach()],
        }
    }
}

impl PageInner {
    // A session still waiting for its snapshot inherits the new settings in submit.
    pub(super) fn queue_fetch(&self, routes: bool, auth: bool) -> Vec<RwResult<QueuedCdpCommand>> {
        let submission = self.frame_state.lock().unwrap().page.submission.clone();
        let _order = submission.lock().unwrap();
        let sessions = {
            let mut state = self.frame_state.lock().unwrap();
            let page = &mut state.page;
            if page.closing.load(Ordering::Acquire)
                || self.lifecycle.is_closing_or_closed()
                || page
                    .settings
                    .iter()
                    .any(|c| c.method == "Network.setCacheDisabled")
                    == routes
            {
                return Vec::new();
            }
            page.set_fetch(routes, auth);
            page.sessions
                .values()
                .filter(|s| {
                    s.pending.is_none()
                        && s.kind != SessionKind::Private
                        && matches!(s.phase, SessionPhase::SettingUp | SessionPhase::Ready)
                })
                .map(|s| s.session_id.clone())
                .collect::<Vec<_>>()
        };
        let mut commands = Vec::new();
        for id in sessions {
            let enqueue = |cmd: PageCommand| {
                cmd.enqueue(
                    &self.browser.client,
                    &id,
                    BrowserInner::command_timeout(None),
                )
            };
            commands.push(enqueue(PageCommand::cache(routes)));
            if !auth {
                commands.push(enqueue(if routes {
                    PageCommand::fetch(false)
                } else {
                    PageCommand::new("Fetch.disable", json!({}), Rule::Required)
                }));
            }
        }
        commands
    }

    // A console listener can get the attachment before the debugger owner runs.
    // Whichever arrives first queues the prefix. Only the owner may resume.
    pub(super) fn queue_worker_setup(&self, session: &str, automatic: bool) {
        let submission = self.frame_state.lock().unwrap().page.submission.clone();
        let _order = submission.lock().unwrap();
        if automatic && !self.browser.state().pending_workers.remove(session) {
            return;
        }
        let mut settings = self
            .frame_state
            .lock()
            .unwrap()
            .page
            .settings
            .iter()
            .filter(|cmd| {
                cmd.method == "Network.setExtraHTTPHeaders"
                    || (cmd.rule == Rule::Identity
                        && cmd.params != self.browser.identity.user_agent_override)
            })
            .cloned()
            .collect::<Vec<_>>();
        let queue = |cmd: PageCommand| {
            let _ = cmd.enqueue(&self.browser.client, session, Duration::from_secs(1));
        };
        for step in INITIAL {
            match step {
                Step::Network => queue(PageCommand::network()),
                Step::Settings => settings.drain(..).for_each(queue),
                Step::Children if automatic => queue(PageCommand::auto_attach()),
                _ => {}
            }
        }
    }
}

fn live(owner: &Weak<PageInner>, session: &SessionEntry) -> RwResult<Arc<PageInner>> {
    owner
        .upgrade()
        .filter(|page| {
            !page.has_ended()
                && page
                    .frame_state
                    .lock()
                    .unwrap()
                    .page
                    .current(&session.pin())
        })
        .ok_or(RwError::TargetClosed(TargetClosedKind::Target))
}

type Receipt = (PageCommand, RwResult<QueuedCdpCommand>);

fn submit(
    page: &PageInner,
    session: &SessionEntry,
    steps: &[Step],
    timeout: Duration,
    hold: Option<&mut DebuggerHold>,
) -> RwResult<Vec<(Phase, Vec<Receipt>)>> {
    // Only submitters take this lock. Release frame state before enqueue takes the
    // transport gate. A setter either enters this snapshot or queues behind it.
    let (context, submission) = {
        let state = page.frame_state.lock().unwrap();
        (
            state.page.context_submission.clone(),
            state.page.submission.clone(),
        )
    };
    let _context = context.lock().unwrap();
    let _submission = submission.lock().unwrap();
    let commands = {
        let mut state = page.frame_state.lock().unwrap();
        if state.page.closing.load(Ordering::Acquire) {
            return Err(RwError::TargetClosed(TargetClosedKind::Context));
        }
        if !state.page.current(&session.pin()) {
            return Err(RwError::TargetClosed(TargetClosedKind::Target));
        }
        let entry = &state.page.sessions[&session.session_id];
        let commands = steps
            .iter()
            .map(|step| (step.phase(), state.page.commands(entry, *step)))
            .collect::<Vec<_>>();
        if steps.contains(&Step::Settings) {
            let revision = state.page.context_revision;
            let entry = state.page.sessions.get_mut(&session.session_id).unwrap();
            entry.snapshot_revision = revision;
            entry.pending = None;
        }
        commands
    };
    let mut pending: Vec<(Phase, Vec<Receipt>)> = vec![];
    let mut focus = None;
    for (phase, commands) in commands {
        if pending.last().is_none_or(|(last, _)| *last != phase) {
            pending.push((phase, vec![]));
        }
        for mut command in commands {
            if command.method == "Page.addScriptToEvaluateOnNewDocument" {
                command.identifiers = Some(session.identifiers.clone());
                if hold.is_some() {
                    command.params["runImmediately"] = json!(true);
                }
            }
            let queued =
                command
                    .clone()
                    .enqueue(&page.browser.client, &session.session_id, timeout);
            if command.rule == Rule::Focus {
                if session.kind.is_frame() {
                    focus = Some(FocusEmulationEnqueueReceipt {
                        session_id: session.session_id.clone(),
                        command: queued?,
                    });
                }
            } else if hold.is_some() || command.rule != Rule::Optional {
                pending.last_mut().unwrap().1.push((command, queued));
            }
        }
    }
    if let Some(hold) = hold {
        let resume = PageCommand::new("Runtime.runIfWaitingForDebugger", json!({}), Rule::Required);
        pending
            .last_mut()
            .unwrap()
            .1
            .push((resume, hold.resume(timeout)));
    }
    if let Some(receipt) = focus {
        page.frame_state
            .lock()
            .unwrap()
            .mark_iframe_session_routable(&session.frame_id, &session.pin(), &receipt);
        receipt.absorb_response();
    }
    Ok(pending)
}

// Later registrations include this frame in their own receipt set. Waiting for
// those, or occupying a setup permit while waiting for older ones, can deadlock.
pub(super) async fn wait_for_registrations(owner: &Weak<PageInner>, pin: &FrameSessionPin) {
    while let Some(page) = owner.upgrade() {
        let mut updates = {
            let state = page.frame_state.lock().unwrap();
            let Some(entry) = state.page.sessions.get(&pin.session_id) else {
                return;
            };
            let own = entry.pending.as_deref().unwrap_or_default();
            if !state
                .page
                .scripts
                .iter()
                .any(|c| c.rule == Rule::Register && !own.iter().any(|p| p.same_change(c)))
            {
                return;
            }
            state.subscribe_session_updates()
        };
        drop(page);
        if updates.changed().await.is_err() {
            return;
        }
    }
}

async fn collect_replies<F: Future<Output = RwResult<()>>>(
    replies: impl IntoIterator<Item = F>,
) -> RwResult<()> {
    let mut pending: FuturesUnordered<_> = replies.into_iter().collect();
    while let Some(reply) = pending.next().await {
        reply?;
    }
    Ok(())
}

pub(super) async fn initialize(
    owner: &Weak<PageInner>,
    session: &SessionEntry,
    deadline: OperationDeadline,
    mut hold: Option<&mut DebuggerHold>,
) -> RwResult<Option<QueuedCdpCommand>> {
    let mut tree = None;
    let groups = plan(session.kind, hold.is_some());
    if hold.is_some() && session.kind.is_frame() {
        let page = live(owner, session)?;
        if page
            .frame_state
            .lock()
            .unwrap()
            .claim_iframe_session_setup(&session.frame_id, &session.pin())
            != Some(true)
        {
            return Ok(None);
        }
    }
    for &steps in groups {
        let arm = steps == [Step::ArmFrame];
        let mut retry = arm;
        loop {
            let page = live(owner, session)?;
            let probe = (!session.kind.is_frame())
                .then(|| page.browser.startup_probe.clone())
                .flatten();
            // Reserve time for the one transient retry of recursive attachment.
            let limit = if retry {
                OperationDeadline::new(deadline.remaining()? / 2)
            } else {
                deadline
            };
            let client = page.browser.client.clone();
            let release = hold.take();
            let pending = submit(&page, session, steps, limit.remaining()?, release)?;
            drop(page);
            let mut waits = vec![];
            for (phase, receipts) in pending {
                let mut required = vec![];
                for (command, queued) in receipts {
                    if command.rule == Rule::Tree {
                        tree = Some(queued?);
                    } else {
                        required.push(command.wait(queued, limit, &client, &session.session_id));
                    }
                }
                waits.push(startup_timing::measure_phase_async(
                    probe.as_deref(),
                    phase,
                    Some(startup_timing::ParentPhase::PageCreate),
                    collect_replies(required),
                ));
            }
            match collect_replies(waits).await {
                Err(error) if retry && is_transient_attached_session_setup_error(&error) => {
                    retry = false
                }
                Err(error) => return Err(error),
                Ok(_) => break,
            }
        }
        if arm {
            let page = live(owner, session)?;
            let mut state = page.frame_state.lock().unwrap();
            if state.claim_iframe_session_setup(&session.frame_id, &session.pin()) != Some(true) {
                return Ok(None);
            }
        }
        if session.kind.is_frame() && steps.contains(&Step::Domains) {
            let page = live(owner, session)?;
            let mut state = page.frame_state.lock().unwrap();
            if state.page.current(&session.pin()) {
                state.mark_page_domain_enabled(&session.session_id);
            }
        }
    }
    if let Some(page) = owner.upgrade() {
        let mut frames = page.frame_state.lock().unwrap();
        if let Some(entry) = frames
            .page
            .sessions
            .get_mut(&session.session_id)
            .filter(|s| s.generation == session.generation)
        {
            entry.acknowledged_revision = entry.acknowledged_revision.max(entry.snapshot_revision);
        }
    }
    if let Some(tree) = &mut tree {
        tree.timeout = deadline.remaining()?;
    }
    Ok(tree)
}

// Only a definite rejection rolls back a value. A cancelled or timed-out
// command may already have reached Chrome.
struct Registration {
    owner: Arc<PageInner>,
    change: PageCommand,
    previous: Option<PageCommand>,
    previous_overrides: Option<HashMap<String, String>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let rejected = self
            .change
            .rejection
            .as_ref()
            .unwrap()
            .load(Ordering::Acquire);
        if !rejected && self.change.rule != Rule::Register {
            return;
        }
        let mut state = self.owner.frame_state.lock().unwrap();
        let page = &mut state.page;
        let same = |c: &PageCommand| c.same_change(&self.change);
        if rejected {
            for entry in page.sessions.values_mut() {
                if let Some(pending) = &mut entry.pending {
                    pending.retain(|c| !same(c));
                }
            }
        }
        if self.change.rule == Rule::Register {
            page.scripts.retain_mut(|c| {
                if !same(c) {
                    return true;
                }
                c.rule = Rule::Script;
                !rejected
            });
        } else if let Some(i) = page.settings.iter().position(same) {
            page.settings.remove(i);
            if let Some(headers) = self.previous_overrides.take() {
                page.overrides = headers;
            }
            page.settings.extend(self.previous.take());
        }
        state.notify_session_update();
    }
}

impl PageInner {
    fn queue_setting(
        self: &Arc<Self>,
        command: PageCommand,
        timeout: Duration,
        revision: Option<u64>,
    ) -> RwResult<(Vec<SettingReceipt>, Registration)> {
        let client = &self.browser.client;
        let registration;
        let submission = self.frame_state.lock().unwrap().page.submission.clone();
        let _submission = submission.lock().unwrap();
        let destinations = {
            let mut state = self.frame_state.lock().unwrap();
            if state.page.closing.load(Ordering::Acquire) {
                return Err(RwError::TargetClosed(TargetClosedKind::Context));
            }
            if !state.page.sessions.contains_key(&self.session_id) {
                return Err(RwError::TargetClosed(TargetClosedKind::Page));
            }
            if command.rule != Rule::MainOnly {
                state.check_frame_setups()?;
            }
            if let Some(revision) = revision {
                state.page.context_revision = revision;
            }
            let previous_overrides =
                (command.rule == Rule::PageHeaders).then(|| state.page.overrides.clone());
            let (command, previous) = state.page.remember(command);
            registration = Registration {
                owner: self.clone(),
                change: command.clone(),
                previous,
                previous_overrides,
            };
            state
                .page
                .sessions
                .values_mut()
                .filter(|s| s.phase != SessionPhase::Ended)
                .filter_map(|s| {
                    let mut cmd = command.for_session(s.kind)?;
                    // Mirror the private override before the page command. Private IDs
                    // keep these replies out of the page's pending commands and diagnostics.
                    #[cfg(any(feature = "python", test))]
                    if s.kind == SessionKind::Private {
                        page_history::send(client, Some(&s.session_id), cmd.method, cmd.params);
                        return None;
                    }
                    if cmd.rule == Rule::Remove {
                        if let Some(pending) = &mut s.pending {
                            pending.retain(|c| {
                                if c.id != cmd.id {
                                    return true;
                                }
                                if let Some(ack) = &c.applied {
                                    ack.send_replace(Some(Ok(())));
                                }
                                false
                            });
                            return None;
                        }
                        let mut ids = s.identifiers.lock().unwrap();
                        let Some(Some(identifier)) = ids.remove(&cmd.id) else {
                            ids.insert(cmd.id, None);
                            return None;
                        };
                        cmd.params["identifier"] = json!(identifier);
                    } else if cmd.rule == Rule::Register {
                        if cmd.clock && s.phase != SessionPhase::Ready {
                            cmd.params["runImmediately"] = json!(true);
                        }
                        cmd.identifiers = Some(s.identifiers.clone());
                    }
                    if let Some(pending) = s.pending.as_mut() {
                        cmd.applied = Some(watch::channel(None).0);
                        pending.push(cmd.clone());
                    }
                    Some((s.pin(), cmd))
                })
                .collect::<Vec<_>>()
        };
        let queued = destinations
            .into_iter()
            .map(|(pin, cmd)| {
                let receipt = match cmd.applied.clone() {
                    Some(ack) => SettingReply::Snapshot(ack.subscribe()),
                    None => {
                        let receipt = cmd.clone().enqueue(client, &pin.session_id, timeout);
                        SettingReply::Direct(cmd, receipt)
                    }
                };
                (pin, receipt)
            })
            .collect();
        Ok((queued, registration))
    }

    pub(super) async fn apply_setting(
        self: &Arc<Self>,
        command: PageCommand,
        timeout: Duration,
    ) -> RwResult<()> {
        let deadline = OperationDeadline::new(timeout);
        self.queue_change(command, deadline, None).await
    }

    pub(super) fn queue_change(
        self: &Arc<Self>,
        command: PageCommand,
        deadline: OperationDeadline,
        revision: Option<u64>,
    ) -> impl Future<Output = RwResult<()>> + Send + 'static {
        if self.frame_cache_is_behind_received_events() {
            reconcile_frame_cache_invalidations(self);
        }
        let work = {
            let order = (revision.is_none() && matches!(command.rule, Rule::Script | Rule::Remove))
                .then(|| {
                    self.frame_state
                        .lock()
                        .unwrap()
                        .page
                        .context_submission
                        .clone()
                });
            let _turn = order.as_ref().map(|gate| gate.lock().unwrap());
            deadline
                .remaining()
                .and_then(|timeout| self.queue_setting(command, timeout, revision))
        };
        let page = self.clone();
        async move {
            page.until_closed(async {
                let (queued, registration) = work?;
                let page = &page;
                let replies = queued.into_iter().map(|(pin, reply)| async move {
                    page.setting_reply(pin.clone(), reply, deadline).await?;
                    if let Some(revision) = revision {
                        let mut frames = page.frame_state.lock().unwrap();
                        if let Some(entry) = frames
                            .page
                            .sessions
                            .get_mut(&pin.session_id)
                            .filter(|s| s.generation == pin.generation)
                        {
                            entry.acknowledged_revision = entry.acknowledged_revision.max(revision);
                        }
                    }
                    Ok(())
                });
                // Preserve the other physical identifiers if one registration fails.
                if registration.change.rule == Rule::Register {
                    futures_util::future::join_all(replies)
                        .await
                        .into_iter()
                        .collect()
                } else {
                    collect_replies(replies).await
                }
            })
            .await
        }
    }

    async fn setting_reply(
        &self,
        pin: FrameSessionPin,
        reply: SettingReply,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        let wait = async {
            match reply {
                SettingReply::Direct(cmd, queued) => {
                    cmd.wait(queued, deadline, &self.browser.client, &pin.session_id)
                        .await
                }
                SettingReply::Snapshot(mut ack) => {
                    let result =
                        tokio::time::timeout_at(deadline.at, ack.wait_for(Option::is_some))
                            .await
                            .map_err(|_| RwError::Timeout(duration_millis_u64(deadline.timeout)))?
                            .map_err(|_| RwError::TargetClosed(TargetClosedKind::Target))?;
                    result.as_ref().unwrap().clone().map_err(RwError::Message)
                }
            }
        };
        if pin.session_id == self.session_id {
            return wait.await;
        }
        tokio::pin!(wait);
        let mut updates = self.frame_state.lock().unwrap().subscribe_session_updates();
        loop {
            {
                let state = self.frame_state.lock().unwrap();
                if !state.page.current(&pin) {
                    return Ok(());
                }
                if let Some(error) = state.session_error(&pin.session_id) {
                    return Err(error);
                }
            }
            tokio::select! {
                _ = updates.changed() => (),
                result = &mut wait => return match result {
                    Err(RwError::TargetClosed(_)) => Ok(()),
                    Err(_) if !self.frame_state.lock().unwrap().page.current(&pin) => Ok(()),
                    other => other,
                },
            }
        }
    }
}

type SettingReceipt = (FrameSessionPin, SettingReply);

enum SettingReply {
    Direct(PageCommand, RwResult<QueuedCdpCommand>),
    Snapshot(watch::Receiver<Option<Result<(), String>>>),
}

#[cfg(test)]
#[test]
fn session_plans_preserve_scope_order_and_barriers() {
    use SessionKind::*;
    let identity = BrowserIdentity {
        user_agent_override: stealth_identity_override("HeadlessChrome/120.0"),
        ..Default::default()
    };
    for kind in [Page, Existing, Popup, Frame, Private] {
        let mut state = PageState::new("root");
        state
            .settings
            .push(PageCommand::identity(identity.user_agent_override.clone()));
        if kind == Page {
            state
                .settings
                .push(PageCommand::metrics(1280, 720, 1.0, false, None));
        }
        let main = state.attach("root", "target", 1, kind, true);
        assert!(!state
            .settings
            .iter()
            .any(|c| c.method == "Network.setExtraHTTPHeaders"));
        let (online, _) = state.remember(PageCommand::offline(false));
        assert!(online.for_session(Private).is_none());
        let (offline, previous) = state.remember(PageCommand::offline(true));
        assert!(previous.unwrap().same_change(&online));
        let private = offline.for_session(Private).unwrap();
        assert_eq!(private.method, "Network.overrideNetworkState");
        assert_eq!(private.params, offline.params);
        state.remember(PageCommand::offline(false));
        #[cfg(feature = "python")]
        state.remember(PageCommand::https(true));
        state.remember(PageCommand::media(Some("print"), json!([])));
        state.remember(PageCommand::script("first()", true));
        let session = match kind {
            Page | Existing | Popup => main,
            _ => SessionEntry::new("session", "target", 1, kind),
        };
        let commands: Vec<_> = plan(kind, false)
            .iter()
            .enumerate()
            .flat_map(|(group, steps)| {
                steps
                    .iter()
                    .flat_map(|&step| state.commands(&session, step))
                    .map(move |cmd| (group, cmd))
            })
            .collect();
        let groups = |rule| {
            commands
                .iter()
                .filter_map(|(i, c)| (c.rule == rule).then_some(*i))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            commands
                .iter()
                .any(|(_, cmd)| cmd.method == "Inspector.enable"),
            kind == Existing
        );
        #[cfg(feature = "python")]
        assert_eq!(
            commands
                .iter()
                .any(|(_, c)| c.method == "Security.setIgnoreCertificateErrors"),
            kind != Private
        );
        assert_eq!(groups(Rule::Identity).len(), usize::from(kind != Private));
        assert_eq!(groups(Rule::Media).len(), usize::from(kind != Private));
        assert_eq!(groups(Rule::MainOnly).len(), usize::from(kind == Page));
        let offline: Vec<_> = commands
            .iter()
            .filter(|(_, c)| c.method == "Network.emulateNetworkConditions")
            .collect();
        if kind == Private {
            assert_eq!(commands.len(), 3);
            assert_eq!(groups(Rule::Optional).len(), 3);
            assert!(offline.is_empty());
            let cleared = &commands
                .iter()
                .find(|(_, c)| c.method == "Network.overrideNetworkState")
                .unwrap()
                .1;
            assert_eq!(cleared.params, PageCommand::offline(false).params);
            continue;
        }
        assert_eq!(offline.len(), 1);
        assert_eq!(offline[0].1.params["offline"], false);
        assert_eq!(groups(Rule::Tree).len(), 1);
        assert_eq!(groups(Rule::Script).len(), 2);
        assert!(commands
            .iter()
            .filter(|(_, c)| c.rule == Rule::Script)
            .all(|(_, c)| c.params.get("runImmediately").is_none()));
        assert!(commands.iter().all(|(_, c)| c.method != "Runtime.evaluate"));
        assert_eq!(groups(Rule::AutoAttach).len(), 1);
        match kind {
            Page | Popup => assert_eq!(plan(kind, false).len(), 1),
            Existing => {
                assert!(groups(Rule::Binding)[0] < groups(Rule::Focus)[0]);
                assert!(groups(Rule::Focus)[0] < groups(Rule::Identity)[0]);
                assert!(groups(Rule::Identity)[0] < groups(Rule::Script)[0]);
            }
            Frame => {
                assert!(groups(Rule::AutoAttach)[0] < groups(Rule::Binding)[0]);
                assert!(groups(Rule::Binding)[0] < groups(Rule::Focus)[0]);
            }
            Private => unreachable!(),
        }
    }
    assert!(PageCommand::script("later()", false)
        .params
        .get("runImmediately")
        .is_none());
}
