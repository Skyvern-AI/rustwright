use super::*;
use crate::call_log::assertion::{Detail, Root};
use crate::call_log::{CallLog, Event};

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum ExpectedText {
    Literal(String),
    Regex { pattern: String, flags: String },
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum Texts {
    One(ExpectedText),
    Many(Vec<ExpectedText>),
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum LocatorMatcher {
    Aria {
        expected: String,
    },
    Visible,
    Hidden,
    Attached,
    Detached,
    Enabled,
    Disabled,
    Editable,
    Readonly,
    Empty,
    Focused,
    Checked {
        checked: Option<bool>,
        indeterminate: bool,
    },
    Viewport {
        ratio: f64,
    },
    Count {
        expected: Option<f64>,
    },
    Text {
        expected: Texts,
        contains: bool,
        inner: bool,
        ignore_case: Option<bool>,
    },
    Class {
        expected: Texts,
        contains: bool,
    },
    Attribute {
        name: String,
        expected: ExpectedText,
        ignore_case: Option<bool>,
    },
    Id {
        expected: ExpectedText,
    },
    Css {
        name: String,
        expected: ExpectedText,
    },
    Value {
        expected: ExpectedText,
    },
    Values {
        expected: Vec<ExpectedText>,
    },
    Property {
        path: Vec<String>,
        expected: Value,
    },
    ReadProperty {
        path: Vec<String>,
        attempt: usize,
    },
    Accessible {
        field: Accessible,
        expected: ExpectedText,
        ignore_case: Option<bool>,
    },
    Role {
        expected: String,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Accessible {
    Name,
    Description,
    Error,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum PageMatcher {
    Aria {
        expected: String,
    },
    Title {
        expected: ExpectedText,
    },
    Url {
        expected: ExpectedText,
        ignore_case: Option<bool>,
    },
}

impl LocatorMatcher {
    fn strict(&self) -> bool {
        !matches!(
            self,
            Self::Count { .. }
                | Self::Text {
                    expected: Texts::Many(_),
                    ..
                }
                | Self::Class {
                    expected: Texts::Many(_),
                    ..
                }
        )
    }

    fn accepts_missing(&self, negated: bool) -> bool {
        match self {
            Self::Hidden | Self::Detached => !negated,
            Self::Visible | Self::Attached | Self::Viewport { .. } => negated,
            _ => false,
        }
    }
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Problem {
    Strict,
    Selector,
    Invalid,
    Missing,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Observation {
    count: usize,
    #[serde(default)]
    previews: Vec<String>,
    // Keep the codec envelope intact, including undefined, null and shared references.
    value: Option<String>,
    #[serde(default)]
    snapshot: Option<String>,
    #[serde(default)]
    shallow: bool,
    root: Option<Box<Root>>,
    #[serde(default)]
    display: Option<String>,
    problem: Option<Problem>,
    message: Option<String>,
}

#[derive(Default)]
pub(super) struct ExpectResult {
    pub(super) matches: bool,
    timed_out: bool,
    reason: Option<RwError>,
    events: VecDeque<(Observation, usize)>,
    log: CallLog<'static>,
    snapshot: Option<String>,
    deadline: Option<OperationDeadline>,
}

impl ExpectResult {
    fn record(&mut self, mut observation: Observation, collection: bool, aria: bool) {
        self.snapshot = observation.snapshot.take();
        if observation.problem.is_none() {
            // ARIA comparison runs here. Its wire has the tree, not a second HTML preview.
            if collection || aria {
                self.log.detail(Detail::Count(observation.count));
            } else if let Some(root) = observation.root.take() {
                self.log.detail(Detail::Document(root));
            } else if let Some(node) = observation.previews.first() {
                self.log.push(Event::Resolved(node.clone()));
            }
            if let Some(raw) = observation.value.as_deref() {
                if let Some(display) = &observation.display {
                    self.log.unexpected(display, false);
                } else if !aria && raw.starts_with(r#"{"__rustwright_cdp_object__":"#) {
                    self.log.unexpected("[object Object]", false);
                } else if !aria && raw.starts_with(r#"{"__rustwright_cdp_undefined__":"#) {
                    self.log.unexpected("undefined", false);
                } else if aria
                    || (!raw.starts_with(r#"{"__rustwright_cdp_array__":"#)
                        && !raw.starts_with('['))
                {
                    self.log.unexpected(raw, !aria && raw.starts_with('"'));
                }
            }
        }
        if let Some((last, repeats)) = self.events.back_mut() {
            if last == &observation {
                *repeats += 1;
                return;
            }
        }
        // Unlimited waits can observe a different value on every attempt.
        if self.events.len() == 20 {
            self.events.pop_front();
        }
        self.events.push_back((observation, 1));
    }
}

fn timeout(ms: f64) -> RwResult<Option<OperationDeadline>> {
    if ms == 0.0 {
        return Ok(None);
    }
    let invalid = || RwError::InvalidInput("invalid assertion timeout".into());
    let timeout = Duration::try_from_secs_f64(ms / 1000.0).map_err(|_| invalid())?;
    let at = tokio::time::Instant::now()
        .checked_add(timeout)
        .ok_or_else(invalid)?;
    Ok(Some(OperationDeadline { at, timeout }))
}

fn delays(limit: Option<Duration>) -> impl Iterator<Item = Duration> {
    let steps = [0, 20, 50, 100, 100, 500].map(Duration::from_millis);
    let n = steps.partition_point(|delay| limit.is_none_or(|t| *delay <= t / 5));
    steps
        .into_iter()
        .take(n)
        .chain(std::iter::repeat(steps[n - 1]))
}

struct PendingRead(Arc<CdpWriteState>);

impl Drop for PendingRead {
    fn drop(&mut self) {
        self.0.abandon();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Read {
    Compare,
    WithSnapshot,
    SnapshotOnly,
}

struct Request<'a> {
    selector: Option<Arc<Value>>,
    frame: Option<&'a str>,
    matcher: Value,
    aria: Option<aria::Template>,
    cancel: Option<CancelToken>,
    strict: bool,
    negated: bool,
    accepts_missing: bool,
    property: bool,
    property_attempt: Option<usize>,
    visibility: bool,
}

#[cfg(test)]
pub(super) async fn expect_locator(
    page: &Arc<PageInner>,
    selector: &Compiled,
    frame: Option<&str>,
    matcher: LocatorMatcher,
    negated: bool,
    ms: f64,
    cancel: Option<CancelToken>,
) -> RwResult<ExpectResult> {
    locator_request(selector, frame, matcher, negated, cancel)?
        .run(page, timeout(ms)?, None)
        .await
}

fn locator_request<'a>(
    selector: &Compiled,
    frame: Option<&'a str>,
    matcher: LocatorMatcher,
    negated: bool,
    cancel: Option<CancelToken>,
) -> RwResult<Request<'a>> {
    Ok(Request {
        selector: Some(selector::lowered(selector.wire(matcher.strict()))?),
        frame,
        matcher: serde_json::to_value(&matcher)?,
        aria: None,
        cancel,
        strict: matcher.strict(),
        negated,
        accepts_missing: matcher.accepts_missing(negated),
        property: matches!(
            matcher,
            LocatorMatcher::Property { .. } | LocatorMatcher::ReadProperty { .. }
        ),
        property_attempt: match &matcher {
            LocatorMatcher::ReadProperty { attempt, .. } => Some(*attempt),
            _ => None,
        },
        visibility: matches!(matcher, LocatorMatcher::Visible | LocatorMatcher::Hidden),
    })
}

pub(super) async fn expect_page(
    page: &Arc<PageInner>,
    matcher: PageMatcher,
    negated: bool,
    ms: f64,
    cancel: Option<CancelToken>,
) -> RwResult<ExpectResult> {
    let selector = matches!(matcher, PageMatcher::Aria { .. })
        .then(|| Arc::new(json!({"kind":"css","selector":"body"})));
    Request {
        selector,
        aria: None,
        cancel,
        frame: None,
        matcher: serde_json::to_value(matcher)?,
        strict: true,
        negated,
        accepts_missing: false,
        property: false,
        property_attempt: None,
        visibility: false,
    }
    .run(page, timeout(ms)?, None)
    .await
}

impl Request<'_> {
    async fn run(
        mut self,
        page: &Arc<PageInner>,
        deadline: Option<OperationDeadline>,
        prior: Option<ExpectResult>,
    ) -> RwResult<ExpectResult> {
        let mut result = prior.unwrap_or_else(|| ExpectResult {
            deadline,
            matches: self.negated,
            log: CallLog::for_assertion(deadline.is_some()),
            ..Default::default()
        });
        let deadline = result.deadline;
        if self.matcher["kind"] == "aria" {
            match aria::Template::prepare(
                self.matcher["expected"].as_str().unwrap_or_default(),
                deadline,
                self.cancel.as_ref(),
            ) {
                Ok(template) => {
                    self.matcher = json!({"kind":"aria","sources":template.probes()});
                    self.aria = Some(template);
                }
                Err(error) => {
                    result.reason = Some(RwError::Message(error));
                    return Ok(result);
                }
            }
        }
        let operation = self.poll(page, deadline, &mut result);
        let end = page.until_frame_end(self.frame, operation).await;
        if let Err(error) = end {
            let error = locator_wait_terminal_error(page).unwrap_or(error);
            match error {
                RwError::Timeout(_) if deadline.is_some_and(|d| d.remaining().is_err()) => {
                    result.timed_out = true
                }
                RwError::Closed
                | RwError::TargetClosed(_)
                | RwError::Disconnected
                | RwError::PageCrashed
                | RwError::FrameDetached
                | RwError::JavaScript(_)
                | RwError::StrictViolation(_)
                | RwError::InvalidSelector(_) => result.reason = Some(error),
                _ => return Err(error),
            }
        }
        if result.timed_out
            && self.diagnostic()
            && result.snapshot.is_none()
            && locator_wait_terminal_error(page).is_none()
        {
            result.snapshot = self.snapshot(page).await;
        }
        Ok(result)
    }

    fn diagnostic(&self) -> bool {
        self.strict && self.aria.is_none()
    }

    async fn snapshot(&self, page: &Arc<PageInner>) -> Option<String> {
        let limit = OperationDeadline::new(Duration::from_millis(500));
        let read = self.attempt(page, limit, Read::SnapshotOnly);
        let observed = tokio::time::timeout_at(limit.at, page.until_frame_end(self.frame, read))
            .await
            .ok()?
            .ok()?;
        observed?.snapshot
    }

    async fn navigation(
        page: &PageInner,
        deadline: Option<OperationDeadline>,
        log: &mut CallLog<'static>,
    ) -> RwResult<()> {
        let mut waiting = false;
        let mut prior_document = None;
        loop {
            let change = {
                let mut events = page.browser.client.event_log.lock().unwrap();
                let docs = events.documents.page(&page.session_id)?;
                let pending = docs.navigation_pending_since(&docs.main_frame, 0);
                if !waiting && pending {
                    log.detail(Detail::Navigation(docs.pending_navigation_url(), true));
                    prior_document = docs.pin_documents(&docs.main_frame, &page.session_id).ok();
                    waiting = true;
                }
                if !pending {
                    if waiting && prior_document.is_none_or(|same| !same(docs)) {
                        if let Some(url) = docs.frame_url(&docs.main_frame) {
                            log.detail(Detail::Navigation(Some(url.clone()), false));
                        }
                    }
                    return Ok(());
                }
                docs.changed.clone().notified_owned()
            };
            if let Some(d) = deadline {
                tokio::time::timeout_at(d.at, change)
                    .await
                    .map_err(|_| locator_wait_timeout(d.timeout))?;
            } else {
                change.await;
            }
        }
    }

    async fn poll(
        &self,
        page: &Arc<PageInner>,
        deadline: Option<OperationDeadline>,
        result: &mut ExpectResult,
    ) -> RwResult<()> {
        // A value compared in Python resumes at the next delay, without a second free read.
        let attempt = self.property_attempt.unwrap_or_default();
        let mut first = attempt == 0;
        let mut schedule = delays(deadline.map(|d| d.timeout))
            .skip(attempt.saturating_sub(1).min(5))
            .peekable();
        loop {
            // The first read and unlimited waits retain only CDP's transport limit.
            let budget = if first { None } else { deadline };
            let attempt = async {
                if !first {
                    let delay = schedule.next().unwrap();
                    if delay.is_zero() {
                        tokio::task::yield_now().await;
                    } else {
                        tokio::time::sleep(delay).await;
                    }
                }
                Self::navigation(page, deadline, &mut result.log).await?;
                let next = *schedule.peek().unwrap();
                let final_poll = self.diagnostic()
                    && self.property_attempt.is_none()
                    && deadline.is_some_and(|d| {
                        d.at.saturating_duration_since(tokio::time::Instant::now()) <= next
                    });
                let read = if final_poll {
                    Read::WithSnapshot
                } else {
                    Read::Compare
                };
                let transport = budget
                    .unwrap_or_else(|| OperationDeadline::new(BrowserInner::command_timeout(None)));
                transport.remaining()?;
                self.attempt(page, transport, read).await
            };
            let outcome = match budget {
                Some(d) => tokio::time::timeout_at(d.at, attempt)
                    .await
                    .map_err(|_| locator_wait_timeout(d.timeout))?,
                None => attempt.await,
            };
            first = false;
            match outcome {
                Ok(None) => {
                    result.matches = !self.negated;
                    return Ok(());
                }
                Ok(Some(observation)) => {
                    let fatal = observation.problem.is_some()
                        && observation.problem != Some(Problem::Missing);
                    let read = self.property_attempt.is_some() && observation.value.is_some();
                    if self.aria.is_some() {
                        result.events.clear();
                    }
                    result.record(observation, !self.strict, self.aria.is_some());
                    if fatal || read {
                        return Ok(());
                    }
                }
                Err(RwError::FrameNotReady(_) | RwError::AttachmentLost { .. }) => (),
                Err(RwError::Timeout(_)) if self.property_attempt.is_none() => (),
                Err(error) if EvaluationKind::EngineRead.can_retry(&error) => (),
                Err(error) if rejected_call(&error).is_some() => (),
                Err(error) if stale_evaluation_object(&error) => (),
                Err(error @ RwError::Cdp { .. }) if page_state::ended(&error) => {
                    if self.frame.is_none()
                        && self
                            .selector
                            .as_ref()
                            .is_none_or(|spec| spec["kind"] != "frame")
                    {
                        return Err(RwError::TargetClosed(TargetClosedKind::Page));
                    }
                }
                Err(error) => return Err(error),
            }
            if let Some(d) = deadline {
                d.remaining()?;
            }
        }
    }

    async fn attempt(
        &self,
        page: &Arc<PageInner>,
        deadline: OperationDeadline,
        read: Read,
    ) -> RwResult<Option<Observation>> {
        let client = &page.browser.client;
        let mut route = page.resolve_frame(self.frame, deadline, false).await?;
        let mut spec = self.selector.clone();
        let mut visible = true;
        if let Some(query) = spec.as_ref().filter(|q| aria::contains_ref(q)) {
            route = aria::resolve_from(
                page,
                Arc::clone(query),
                self.frame,
                deadline,
                (self.visibility || read != Read::Compare).then_some(&mut visible),
            )
            .await?;
            spec = Some(selector::lowered(&route.locator_json)?);
        }
        while let Some(owner) = spec.as_ref().filter(|s| s["kind"] == "frame") {
            let next = resolve_next_oopif_frame(
                page.clone(),
                &route.session_id,
                route.frame_id.as_deref(),
                owner,
                deadline,
                true,
                (self.visibility || read != Read::Compare).then_some(&mut visible),
            )
            .await
            .map_err(|error| match error {
                // The detached owner belongs to a selector path. Resolve its replacement.
                RwError::FrameDetached => RwError::FrameOwnershipChanged,
                other => other,
            })?;
            let Some((session, (frame, inner))) = next else {
                // A completed owner lookup missed. Compare collections against an empty list.
                spec = Some(Arc::new(Value::Null));
                break;
            };
            route.session_id = session;
            route.frame_id = frame;
            spec = Some(Arc::new(inner));
        }
        let frame = route
            .frame_id
            .as_deref()
            .ok_or(RwError::FrameOwnershipChanged)?;
        let session = &route.session_id;
        page.check_route(session)?;
        let unchanged = client
            .event_log
            .lock()
            .unwrap()
            .documents
            .page(&page.session_id)?
            .pin_documents(frame, session)?;
        let property = self.property && read != Read::SnapshotOnly;
        let local = property
            && if session == &page.session_id {
                page.main_frame_id.lock().unwrap().as_deref() != Some(frame)
            } else {
                let state = page.frame_state.lock().unwrap();
                state.page.root(session).is_none_or(|root| root != frame)
            };
        let world = if property {
            if local {
                client
                    .worlds()
                    .lock()
                    .unwrap()
                    .frame(session, frame, WorldKind::Main)
            } else {
                client.root_world(session, Some(frame))
            }
        } else {
            utility_context(client, session, frame, deadline).await?.0
        };
        let reply = async {
            let codec = world_codec(client, &world, local.then_some(frame), None, deadline).await?;
            let check = || {
                if page.frame_cache_is_behind_received_events() {
                    reconcile_frame_cache_invalidations(page);
                }
                page.check_route(session)?;
                if world.state.lock().unwrap().gone {
                    return Err(world.end_error());
                }
                let mut log = client.event_log.lock().unwrap();
                if !unchanged(log.documents.page(&page.session_id)?) {
                    return Err(RwError::FrameOwnershipChanged);
                }
                Ok(())
            };
            check()?;
            let page_read = spec.is_none();
            let snapshot = read != Read::Compare;
            let runtime = if self.aria.is_some() || snapshot {
                full_locator_template(true).runtime()
            } else {
                full_locator_runtime()
            };
            let mut guard = LocatorCommandGuard {
                realm: &world,
                object_id: &codec,
                installed: if read == Read::SnapshotOnly {
                    0
                } else {
                    1 << (ARIA_LOCATOR_KIND + if page_read { 2 } else { 1 })
                },
                succeeded: false,
            };
            let installed = world.state.lock().unwrap().confirmed_locator_kinds;
            let index = runtime.bit.trailing_zeros();
            let extended;
            let (declaration, mut args) = if read == Read::SnapshotOnly {
                (
                    snapshot_script(),
                    json!([
                        {"value":spec.as_deref()}, {"value":self.matcher["kind"]},
                        {"value":visible}, {"value":index}
                    ]),
                )
            } else {
                let declaration =
                    comparison_script(page_read, property, installed & guard.installed == 0);
                let probe = 1 << (ARIA_LOCATOR_KIND + 3);
                let probes = self.matcher["sources"].as_array();
                let declaration = if installed & probe == 0 && probes.is_some_and(|a| !a.is_empty())
                {
                    guard.installed |= probe;
                    extended = format!(
                        "function(){{this.ariaProbe??=({});return ({declaration}).apply(this,arguments)}}",
                        aria::PROBE
                    );
                    extended.as_str()
                } else if snapshot {
                    // Only the last candidate carries the reader and its callback.
                    extended =
                        declaration.replace("...arguments)", &format!("...arguments,{CAPTURE})"));
                    extended.as_str()
                } else {
                    declaration
                };
                let mut args = if let Some(spec) = &spec {
                    json!([
                        {"value":spec.as_ref()}, {"value":self.matcher}, {"value":self.strict},
                        {"value":self.negated}, {"value":visible}, {"value":index}
                    ])
                } else if snapshot {
                    json!([{"value":self.matcher}, {"value":self.negated}, {"value":index}])
                } else {
                    json!([{"value": self.matcher}, {"value": self.negated}])
                };
                if snapshot && self.accepts_missing {
                    args[1]["value"]["acceptsMissing"] = true.into();
                }
                (declaration, args)
            };
            let mut temp = TemporaryObjects::new(client, session);
            let mut bound;
            let declaration = if property && aria::has_ref(&route.locator_json) {
                bound = declaration.to_owned();
                let values = args.as_array_mut().ok_or(RwError::EvaluationNotDispatched)?;
                aria::bind(&mut temp, &world, &route, values, &mut bound, deadline).await?;
                bound.as_str()
            } else {
                declaration
            };
            let pending = PendingRead(Arc::new(CdpWriteState::new()));
            let (mut reply, _) = send_serialized_evaluate(
                client,
                &world,
                &codec,
                declaration,
                (!page_read || snapshot).then_some(runtime),
                deadline,
                args,
                true,
                false,
                None,
                Some(&pending.0),
            )
            .await?;
            let remote = check_evaluation_reply(client, session, &reply, ExceptionStack::Codec);
            check()?;
            remote?;
            guard.succeeded = true;
            Ok(reply["result"]["value"].take())
        }
        .await;
        let value = match reply {
            Err(RwError::FrameOwnershipChanged) => return Err(RwError::FrameOwnershipChanged),
            Err(error)
                if rejected_call(&error).is_some()
                    || stale_evaluation_object(&error)
                    || EvaluationKind::EngineRead.can_retry(&error) =>
            {
                client.worlds().lock().unwrap().retire(&world);
                return Err(RwError::EvaluationNotDispatched);
            }
            reply => reply?,
        };
        if let Some(template) = self.aria.as_ref().filter(|_| value.get("wire").is_some()) {
            return Ok(template
                .compare(value, self.negated, deadline, self.cancel.as_ref())?
                .map(|raw| Observation {
                    count: 1,
                    previews: Vec::new(),
                    value: Some(raw),
                    snapshot: None,
                    shallow: false,
                    root: None,
                    display: None,
                    problem: None,
                    message: None,
                }));
        }
        match value {
            Value::Bool(true) => Ok(None),
            Value::Bool(false) if self.accepts_missing => Ok(None),
            Value::Bool(false) => Ok(Some(Observation {
                count: 0,
                previews: Vec::new(),
                value: None,
                snapshot: None,
                shallow: false,
                root: None,
                display: None,
                problem: Some(Problem::Missing),
                message: Some("element(s) not found".into()),
            })),
            failure => {
                let mut observation: Observation = serde_json::from_value(failure)?;
                if observation.problem == Some(Problem::Missing) {
                    observation.message = Some("element(s) not found".into());
                }
                if let Some(wire) = observation.snapshot.take() {
                    observation.snapshot =
                        aria::diagnostic(&wire, observation.shallow.then_some(1), deadline).ok();
                }
                Ok(Some(observation))
            }
        }
    }
}

// Install the comparison on the same private holder as the selector runtime.
fn full_locator_runtime() -> &'static LocatorRuntime {
    static FULL: std::sync::OnceLock<&LocatorRuntime> = std::sync::OnceLock::new();
    FULL.get_or_init(|| full_locator_template(false).runtime())
}

// These internal fragments use explicit semicolons and whole-line comments.
fn compact(source: &str) -> String {
    source
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("//"))
        .collect()
}

fn snapshot_script() -> &'static str {
    static SCRIPT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SCRIPT.get_or_init(|| format!(
        "function(spec,kind,frameVisible,index){{const capture={CAPTURE};const api=this.locators[index](document);const nodes=spec?api.all(spec):[];if(nodes.length>1)return {{count:0}};const el=nodes[0];return capture({{count:0}},el,kind,frameVisible,api)}}"
    ))
}

fn comparison_script(page: bool, property: bool, install: bool) -> &'static str {
    static PAGE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    static LOCATOR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    // Main and utility worlds have separate holders. Only the main world reads JS properties.
    static PROPERTY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    match (page, install) {
        (true, false) => "function(){return this.page(...arguments)}",
        (false, false) => "function(){return this.compare(...arguments)}",
        (true, true) => PAGE.get_or_init(|| format!(
            "function(){{this.page??=(()=>{{{}{}{}return {}}})();return this.page(...arguments)}}",
            compact(aria::rules::NORMALIZE), compact(REGEX_FOR), compact(EXPECTED_TEXT), compact(PAGE_COMPARE)
        )),
        (false, true) => (if property { &PROPERTY } else { &LOCATOR }).get_or_init(|| format!(
            "function(){{this.compare??=(()=>{{{}{}return {}}})();return this.compare(...arguments)}}",
            if property { String::new() } else { compact(EXPECTED_TEXT) },
            compact(actions::PREVIEW),
            compact(COMPARE) + &compact(if property { PROPERTY_COMPARE } else { LOCATOR_COMPARE })
        )),
    }
}

const CAPTURE: &str = r#"
  (out, el, kind, frameVisible, api) => {
    try {
      const target = el && frameVisible && api.visible(el);
      const root = target ? el : document.body;
      if (root) {
        out.shallow = !!target && kind !== 'text';
        out.snapshot = api.ariaSnapshot(root, false, false);
      }
    } catch {}
    return out;
  }
"#;

const EXPECTED_TEXT: &str = r#"
  const textMatcher = (want, options, normalize, regexFor) => {
    const {kind, contains, ignore_case} = options;
    if (typeof want !== 'string') {
      const re = want.pattern && regexFor(want, ignore_case);
      return got => !!re && re.test(got);
    }
    const literal = text => {
      if (kind === 'text' || kind === 'title' || kind === 'accessible') text = normalize(text);
      return ignore_case ? text.toLocaleLowerCase() : text;
    };
    const right = literal(want);
    return got => contains ? literal(got).includes(right) : literal(got) === right;
  };
"#;

const PAGE_COMPARE: &str = r#"function(m, negated, index, capture) {
  const el=document.documentElement;
  if (!el) return false;
  const v=m.kind==='title'?document.title:document.location.href;
  if (textMatcher(m.expected,m,normalize,regexFor)(v)!==negated) return true;
  const out={count:1,value:this.serialize(v),root:[el.localName,Array.from(el.attributes,a=>[a.name,a.value]),!!el.firstChild]};
  return capture?capture(out,null,m.kind,true,this.locators[index](document)):out;
}"#;

const COMPARE: &str = r#"function(spec, m, strict, negated, frameVisible, runtime, capture) {
  const api = this.locators[runtime](document);
  const {all, visible, checkInfo, stateTarget, disabledState, editability, locatorRoleOf,
    accessibleName, accessibleDescription, accessibleError, selectorText, normalize, regexFor, ariaSnapshot} =
    api;
  let nodes;
  try {
    nodes = spec ? all(spec) : [];
  } catch (error) {
    if (error.name !== 'InvalidSelectorError' && error.name !== 'StrictModeViolationError') throw error;
    return {count:0, problem:error.name === 'InvalidSelectorError' ? 'selector' : 'strict', message:error.message};
  }
  const count = nodes.length, el = nodes[0];
  const failure = (problem, message) => {
    const previews = [], limit = strict ? 10 : 1;
    for (let i = 0; i < count && i < limit; ++i) previews[i] = preview(nodes[i]);
    return {count, problem, message, previews};
  };
  if (strict && count > 1) return failure('strict');
  if (strict && !count)
    return capture && !m.acceptsMissing ? capture(failure('missing'), null, m.kind, frameVisible, api) : false;
  const invalid = message => failure('invalid', message);
  const observed = actual => {
    const out = {...failure(), value:this.serialize(actual)};
    if (kind === 'property' && !this.isArray(actual)) {
      if (actual === undefined || typeof actual === 'symbol' || typeof actual === 'function') out.display = 'undefined';
      else if (typeof actual === 'bigint' || typeof actual === 'number') out.display = String(actual);
      else if (actual !== null && typeof actual === 'object') {
        try {
          if (actual instanceof Date || actual instanceof URL || actual instanceof RegExp || actual instanceof Error)
            out.display = String(actual);
        } catch {}
      }
    }
    return capture ? capture(out, el, kind, frameVisible, api) : out;
  };
  const compare = (ok, actual) => ok !== negated || observed(actual);
  const {expected, kind, contains} = m;
"#;

const PROPERTY_COMPARE: &str = r#"
  const {apply, ownKeys, enumerable, descriptor, isArray} = this;
  const keys = object => {
    const all = ownKeys(object), result = [];
    for (let i = 0; i < all.length; ++i) {
      const key = all[i];
      if (typeof key === 'string' && apply(enumerable, object, [key])) result[result.length] = key;
    }
    return result;
  };
  const equal = (a, b) => {
    if (b === null) return a == null || typeof a === 'symbol' || typeof a === 'function';
    // Preserve numeric equivalence for BigInt and Number.
    if (typeof a === 'bigint' && typeof b === 'number') return a == b;
    if (typeof b !== 'object') return a === b || (a !== a && b !== b);
    if (!a || typeof a !== 'object' || isArray(a) !== isArray(b)) return false;
    if (isArray(b)) {
      if (a.length !== b.length) return false;
      for (let i = 0; i < b.length; ++i) if (!equal(a[i], b[i])) return false;
    } else {
      const names = keys(b);
      if (keys(a).length !== names.length) return false;
      for (let i = 0; i < names.length; ++i) {
        const key = names[i];
        if (!descriptor(a, key) || !equal(a[key], b[key])) return false;
      }
    }
    return true;
  };
  const path = m.path, last = path.length - 1;
  let actual = el;
  for (let i = 0; i < last; ++i) {
    if (typeof actual !== 'object' || !(path[i] in actual)) return compare(false, undefined);
    actual = actual[path[i]];
  }
  actual = actual[path[last]];
  if (kind === 'read_property') return observed(actual);
  return compare(equal(actual, this.deserialize(expected, [], 0, {__proto__:null})), actual);
}"#;

const LOCATOR_COMPARE: &str = r#"
  const state = actual => compare(actual === m.kind, actual);
  const build = want => {
    if (kind === 'class' && contains) {
      const tokens = want.split(/\s+/).filter(Boolean);
      return (_, index) => tokens.every(token => nodes[index].classList.contains(token));
    }
    return textMatcher(want, m, normalize, regexFor);
  };
  const list = values => {
    const subsequence = kind === 'text' && contains;
    if (!subsequence && values.length !== expected.length) return compare(false, values);
    const matchers = expected.map(build);
    let i = 0;
    for (let j = 0; j < values.length && i < matchers.length; ++j) {
      if (matchers[i](values[j], j)) ++i;
      else if (!subsequence) return compare(false, values);
    }
    return compare(i === matchers.length, values);
  };
  let actual;
  switch (kind) {
    case 'aria': return ariaSnapshot(el, false, false, null, m.sources, undefined, this.ariaProbe);
    case 'count': return compare(count === expected, count);
    case 'attached': case 'detached': return state('attached');
    case 'visible': case 'hidden': return state(frameVisible && visible(el) ? 'visible' : 'hidden');
    case 'enabled': case 'disabled': return state(disabledState(stateTarget(el)) ? 'disabled' : 'enabled');
    case 'editable': case 'readonly': {
      actual = editability(stateTarget(el));
      if (actual === null)
        return invalid('Element is not an <input>, <textarea>, <select> or [contenteditable] and does not have a role allowing [aria-readonly]');
      return compare((actual === 'editable') === (kind === 'editable'), actual);
    }
    case 'checked': {
      if (m.indeterminate && m.checked != null) return invalid("Can't assert indeterminate and checked at the same time");
      const info = checkInfo(el);
      if (!info.valid && !(m.indeterminate && info.indeterminate)) return invalid('Not a checkbox or radio button');
      return compare(m.indeterminate ? info.indeterminate : info.checked === (m.checked !== false),
        m.indeterminate && info.indeterminate ? 'mixed' : info.checked ? 'checked' : 'unchecked');
    }
    case 'empty': {
      const text = el.matches('input,textarea') ? el.value : el.textContent.trim();
      return compare(!text, text ? 'notEmpty' : 'empty');
    }
    case 'focused': {
      const focused = el.getRootNode().activeElement === el && el.ownerDocument.hasFocus();
      return compare(focused, focused ? 'focused' : 'inactive');
    }
    case 'viewport': {
      const r = el.getBoundingClientRect();
      const overlap = (a, b, limit) => Math.max(0, Math.min(limit, b) - Math.max(0, a));
      actual = overlap(r.left, r.right, innerWidth) * overlap(r.top, r.bottom, innerHeight) / Math.max(1, r.width * r.height);
      return compare(actual > 0 && actual >= m.ratio, `viewport ratio ${actual}`);
    }
    case 'text': case 'class': {
      const read = node => {
        if (kind === 'class') return node.classList.toString();
        const text = m.inner ? node.innerText : selectorText(node).full;
        if (text === undefined) throw new Error('Element does not have an innerText property');
        return text;
      };
      if (!strict) return list(nodes.map(read));
      actual = read(el);
      break;
    }
    case 'value': case 'values': {
      const control = stateTarget(el);
      if (kind === 'values') {
        if (!control.matches('select[multiple]')) return invalid('Not a select element with a multiple attribute');
        return list([...control.selectedOptions].map(option => option.value));
      }
      if (!control.matches('input,textarea,select')) return invalid('Not an input element');
      actual = control.value;
      break;
    }
    case 'id': actual = el.id; break;
    case 'attribute': actual = el.getAttribute(m.name); break;
    case 'role': actual = locatorRoleOf(el) || ''; break;
    case 'accessible': actual = m.field === 'name' ? accessibleName(el) :
      m.field === 'description' ? accessibleDescription(el) : accessibleError(el); break;
    case 'css': actual = getComputedStyle(el).getPropertyValue(m.name); break;
  }
  return compare(actual != null && build(expected)(actual, 0), actual);
}"#;

#[cfg(feature = "python")]
fn data(item: &Bound<'_, PyAny>, depth: usize) -> PyResult<Value> {
    if depth > 256 {
        return Err(PyValueError::new_err("assertion argument is too deep"));
    }
    if item.is_none() {
        return Ok(Value::Null);
    }
    if let Ok(dict) = item.cast::<PyDict>() {
        let mut fields = serde_json::Map::new();
        for (key, value) in dict.iter() {
            fields.insert(key.extract()?, data(&value, depth + 1)?);
        }
        return Ok(Value::Object(fields));
    }
    if let Ok(items) = item.cast::<PyList>() {
        return items
            .iter()
            .map(|v| data(&v, depth + 1))
            .collect::<PyResult<_>>()
            .map(Value::Array);
    }
    if item.is_instance_of::<pyo3::types::PyBool>() {
        return item.extract::<bool>().map(Value::Bool);
    }
    if item.is_instance_of::<pyo3::types::PyString>() {
        return item.extract::<String>().map(Value::String);
    }
    if item.is_instance_of::<pyo3::types::PyInt>() {
        return item.extract::<i64>().map(Value::from);
    }
    let number = item.extract::<f64>()?;
    if !number.is_finite() {
        return Err(PyValueError::new_err(
            "Out of range float values are not JSON compliant",
        ));
    }
    Ok(json!(number))
}

#[cfg(feature = "python")]
pub(super) fn execute(
    py: Python<'_>,
    page: &Arc<PageInner>,
    locator: Option<(String, Vec<String>, Option<String>)>,
    matcher: &Bound<'_, PyDict>,
    negated: bool,
    ms: f64,
    cancel: Option<PyRef<'_, PyRustCancelToken>>,
    asynchronous: bool,
) -> PyResult<Py<PyAny>> {
    let (mut input, prior) = if let Some(resume) = matcher.get_item("resume")? {
        let prior = resume.extract::<PyRefMut<'_, Resume>>()?.0.take();
        let fields = matcher.copy()?;
        fields.del_item("resume")?;
        (data(fields.as_any(), 0)?, prior)
    } else {
        (data(matcher.as_any(), 0)?, None)
    };
    let read_property = input["kind"] == "read_property";
    let aria = input["kind"] == "aria";
    let method = input.as_object_mut().and_then(|map| map.remove("method"));
    let token = cancel.map(|c| c.token.clone());
    let page = Arc::clone(page);
    let browser = Arc::clone(&page.browser);
    let cpu = aria.then(|| token.clone().unwrap_or_default());
    let interrupt = cpu.clone();
    let operation = cancelable(token, async move {
        let mut result = if let Some((selector, scope, frame)) = &locator {
            match compile_selector(selector, scope) {
                Ok(compiled) => {
                    let matcher = serde_json::from_value(input)?;
                    locator_request(&compiled, frame.as_deref(), matcher, negated, cpu)?
                        .run(&page, timeout(ms)?, prior)
                        .await?
                }
                Err(error) => ExpectResult {
                    matches: negated,
                    reason: Some(error),
                    ..Default::default()
                },
            }
        } else {
            expect_page(&page, serde_json::from_value(input)?, negated, ms, cpu).await?
        };
        if read_property
            && result.matches == negated
            && !result.timed_out
            && result.reason.is_none()
            && result
                .events
                .back()
                .is_some_and(|(last, _)| last.value.is_some())
        {
            return Ok(Completion::Property(result));
        }
        if result.matches == negated {
            let method = method.as_ref().and_then(Value::as_str).unwrap_or("expect");
            let mut log = CallLog::for_assertion(true);
            let prefix = if negated { "not_" } else { "" };
            let mut title = format!("Expect \"{prefix}{method}\"");
            if let Some((selector, _, _)) = &locator {
                title.push(' ');
                title.push_str(&selector::render(selector));
            }
            if ms != 0.0 {
                title.push_str(&format!(" with timeout {ms}ms"));
            }
            log.detail(Detail::Message(title));
            if let Some((selector, _, _)) = &locator {
                log.push(Event::Waiting(selector));
            }
            let attempts = std::mem::take(&mut result.log);
            log.append(attempts);
            if let Some(reason) = &result.reason {
                if closed(reason) {
                    log.detail(Detail::Message(reason.to_string()));
                }
            }
            return Ok(Completion::Failed(result, log.render()));
        }
        Ok(Completion::Matched)
    });
    if let Some(token) = interrupt.filter(|_| asynchronous) {
        let (future, _) = python_future_on_with_delivery(
            py,
            browser.runtime.handle().clone(),
            operation,
            |py, result| {
                Ok(PythonFutureOutput {
                    value: to_python(py, result)?,
                    on_delivered: None,
                })
            },
            Some(Arc::new(move || token.cancel())),
        )?;
        Ok(future)
    } else if asynchronous {
        python_future_on(py, browser.runtime.handle().clone(), operation, to_python)
    } else {
        to_python(py, wait_with_signals(py, &browser, operation)?)
    }
}

#[cfg(feature = "python")]
fn closed(error: &RwError) -> bool {
    matches!(
        error,
        RwError::Closed | RwError::Disconnected | RwError::TargetClosed(_)
    )
}

#[cfg(feature = "python")]
#[pyclass]
// A Python-only equality check can resume this wait without losing the original deadline.
struct Resume(Option<ExpectResult>);

#[cfg(feature = "python")]
enum Completion {
    Matched,
    Property(ExpectResult),
    Failed(ExpectResult, String),
}

#[cfg(feature = "python")]
fn to_python(py: Python<'_>, completion: Completion) -> PyResult<Py<PyAny>> {
    let (result, log) = match completion {
        Completion::Matched => return Ok(py.None()),
        Completion::Property(result) => {
            let out = PyDict::new(py);
            out.set_item(
                "value",
                result
                    .events
                    .back()
                    .and_then(|(last, _)| last.value.as_deref()),
            )?;
            out.set_item("resume", Py::new(py, Resume(Some(result)))?)?;
            return Ok(out.unbind().into_any());
        }
        Completion::Failed(result, log) => (result, log),
    };
    let out = PyDict::new(py);
    out.set_item("log", log)?;
    out.set_item("matches", result.matches)?;
    out.set_item("timed_out", result.timed_out)?;
    let fatal = matches!(
        result.reason,
        Some(RwError::InvalidSelector(_) | RwError::JavaScript(_) | RwError::StrictViolation(_))
    );
    if let Some(snapshot) = result.snapshot.as_deref().filter(|_| !fatal) {
        out.set_item("aria_snapshot", snapshot)?;
    }
    if let Some((last, _)) = result.events.back().filter(|_| !fatal) {
        out.set_item("value", last.value.as_deref())?;
        out.set_item("count", last.count)?;
        out.set_item("previews", last.previews.as_slice())?;
        out.set_item("message", last.message.as_deref())?;
        out.set_item("strict", last.problem == Some(Problem::Strict))?;
        out.set_item("selector_error", last.problem == Some(Problem::Selector))?;
    }
    let events = result.events.iter().map(|(event, repeats)| {
        (
            *repeats,
            event.count,
            event.value.as_deref(),
            event.message.as_deref(),
            event.previews.as_slice(),
        )
    });
    out.set_item("events", PyList::new(py, events)?)?;
    if let Some(error) = result.reason {
        out.set_item("reason", error.to_string())?;
        out.set_item("closed", closed(&error))?;
    }
    Ok(out.unbind().into_any())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarative_matcher_kinds_build_one_bundled_probe() {
        for (request, strict) in [
            (json!({"kind":"count","expected":1}), false),
            (json!({"kind":"values","expected":[]}), true),
            (
                json!({"kind":"class","expected":[],"contains":false}),
                false,
            ),
            (
                json!({"kind":"text","expected":"abc","contains":true,"inner":false}),
                true,
            ),
        ] {
            let matcher: LocatorMatcher = serde_json::from_value(request).unwrap();
            assert_eq!(matcher.strict(), strict);
        }
        assert!(LocatorMatcher::Hidden.accepts_missing(false));
        assert!(!LocatorMatcher::Hidden.accepts_missing(true));
        assert!(LocatorMatcher::Visible.accepts_missing(true));
        assert!(!LocatorMatcher::Enabled.accepts_missing(true));
    }

    #[test]
    fn declarative_matcher_rejects_unknown_or_non_object_payloads() {
        for input in [json!({"kind":"custom_predicate"}), json!([])] {
            assert!(serde_json::from_value::<LocatorMatcher>(input).is_err());
        }
    }

    #[test]
    fn native_assertion_result_keeps_final_actual_and_log_from_wire() {
        let pending = PendingRead(Arc::new(CdpWriteState::new()));
        let writer = pending.0.clone();
        drop(pending);
        assert!(!writer.begin_write());

        let mut result = ExpectResult {
            log: CallLog::for_assertion(true),
            ..Default::default()
        };
        result.log.detail(Detail::Message("Expect".into()));
        for value in ["0", "false", "false"] {
            result.record(
                serde_json::from_value(json!({
                    "count": 1, "value": value, "previews": ["<input>"]
                }))
                .unwrap(),
                false,
                false,
            );
        }
        assert_eq!(
            result.log.render(),
            "\nCall log:\n  - Expect\n    - locator resolved to <input>\n    - unexpected value \"0\"\n    2 × locator resolved to <input>\n      - unexpected value \"false\""
        );
        let (last, repeats) = result.events.back().unwrap();
        assert_eq!(last.value.as_deref(), Some("false"));
        assert_eq!(last.previews, ["<input>"]);
        assert_eq!(*repeats, 2);
    }

    #[test]
    fn native_assertion_timing_inputs_are_bounded() {
        assert!(timeout(0.0).unwrap().is_none());
        assert!(timeout(-1.0).is_err());
        assert!(timeout(f64::NAN).is_err());
        assert!(timeout(f64::INFINITY).is_err());
    }

    #[test]
    fn retry_schedule_respects_timeout() {
        for (ms, expected) in [
            (Some(1), [0, 0, 0, 0, 0, 0, 0]),
            (Some(100), [0, 20, 20, 20, 20, 20, 20]),
            (Some(1800), [0, 20, 50, 100, 100, 100, 100]),
            (Some(5000), [0, 20, 50, 100, 100, 500, 500]),
            (None, [0, 20, 50, 100, 100, 500, 500]),
        ] {
            assert!(delays(ms.map(Duration::from_millis))
                .take(expected.len())
                .eq(expected.map(Duration::from_millis)));
        }
    }
}
