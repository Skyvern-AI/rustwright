//! A context owns time and registration order. Documents own their timer queues.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

mod script;

fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn invalid(message: impl Into<String>) -> RwError {
    RwError::Message(message.into())
}

fn ticks(text: &str) -> RwResult<f64> {
    if text.is_empty() {
        return Ok(0.0);
    }
    let parts: Vec<_> = text.split(':').collect();
    if parts.len() > 3
        || parts.iter().enumerate().any(|(i, s)| {
            !(s.len() == 2 || i + 1 == parts.len() && s.len() == 1)
                || !s.bytes().all(|b| b.is_ascii_digit())
        })
    {
        return Err(invalid(
            "Clock only understands numbers, 'mm:ss' and 'hh:mm:ss'",
        ));
    }
    let mut seconds = 0;
    for part in parts {
        let n = part.parse::<u32>().unwrap();
        if n >= 60 {
            return Err(invalid(format!("Invalid time {text}")));
        }
        seconds = seconds * 60 + n;
    }
    Ok(f64::from(seconds) * 1000.0)
}

// The common UTC forms need no renderer (a context may have no pages).
// Leave local dates, other offsets and legacy syntax to the browser.
fn utc_millis(text: &str) -> Option<f64> {
    if !text.is_ascii() || !matches!(text.len(), 10 | 20 | 24) {
        return None;
    }
    let number = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<i64>().ok())
            .flatten()
    };
    if &text[4..5] != "-" || &text[7..8] != "-" {
        return None;
    }
    let year = number(&text[..4])?;
    let month = number(&text[5..7])?;
    let day = number(&text[8..10])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let before = |y: i64| 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400);
    let feb = before(year) - before(year - 1) - 337;
    let months = [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30];
    let days =
        before(year - 1) - before(1969) + months[..month as usize - 1].iter().sum::<i64>() + day
            - 1;
    let mut ms = days * 86_400_000;
    if text.len() > 10 {
        if !text.ends_with('Z')
            || &text[10..11] != "T"
            || &text[13..14] != ":"
            || &text[16..17] != ":"
        {
            return None;
        }
        let h = number(&text[11..13])?;
        let m = number(&text[14..16])?;
        let s = number(&text[17..19])?;
        if h > 23 || m > 59 || s > 59 {
            return None;
        }
        ms += ((h * 60 + m) * 60 + s) * 1000;
        if text.len() == 24 {
            if &text[19..20] != "." {
                return None;
            }
            ms += number(&text[20..23])?;
        }
    }
    Some(ms as f64)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Method {
    Install,
    Fixed,
    System,
    Pause,
    Resume,
    Run,
    Forward,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Fixed => "setFixedTime",
            Self::System => "setSystemTime",
            Self::Pause => "pauseAt",
            Self::Resume => "resume",
            Self::Run => "runFor",
            Self::Forward => "fastForward",
        }
    }
}

/// A clock command. Both numeric times and durations are in milliseconds.
pub struct ClockOp {
    method: Method,
    value: Option<f64>,
    date: Option<String>,
}

impl ClockOp {
    /// Keep numeric input separate from tick and date strings. The decimal spelling
    /// preserves large integers in diagnostics and non-finite values across bindings.
    pub fn parse(method: &str, number: Option<&str>, text: Option<&str>) -> RwResult<Self> {
        use Method::*;
        let method = match method {
            "install" => Install,
            "setFixedTime" => Fixed,
            "setSystemTime" => System,
            "pauseAt" => Pause,
            "resume" => Resume,
            "runFor" => Run,
            "fastForward" => Forward,
            _ => return Err(invalid("Unknown clock operation")),
        };
        let duration = matches!(method, Run | Forward);
        let mut date = None;
        let value = match (number, text) {
            (Some(raw), None) => {
                let n = raw.parse::<f64>().unwrap_or(f64::NAN);
                if !n.is_finite() || !duration && n.abs() > 8_640_000_000_000_000.0 {
                    let kind = if duration { "ticks" } else { "date" };
                    let value = match raw {
                        "nan" => "NaN",
                        "inf" => "Infinity",
                        "-inf" => "-Infinity",
                        _ => raw,
                    };
                    return Err(invalid(format!("Invalid {kind}: {value}")));
                }
                if duration && n < 0.0 {
                    return Err(invalid(if method == Run {
                        "TypeError: Negative ticks are not supported"
                    } else {
                        "Error: Cannot fast-forward to the past"
                    }));
                }
                Some(if method == Run { n.ceil() } else { n.trunc() })
            }
            (None, Some(s)) if duration => Some(ticks(s)?),
            (None, Some("")) => Some(0.0),
            (None, Some(s)) => utc_millis(s).or_else(|| {
                date = Some(s.to_owned());
                None
            }),
            (None, None) if matches!(method, Install | Resume) => None,
            _ => return Err(invalid("Expected a clock time or duration")),
        };
        Ok(Self {
            method,
            value,
            date,
        })
    }
}

#[derive(Clone, Copy, Serialize)]
struct Checkpoint {
    revision: u64,
    wall: f64,
    #[serde(skip)]
    position: f64,
    origin: Option<f64>,
    fixed: bool,
    running: bool,
    anchor: u64,
}

impl Checkpoint {
    fn initial(now: u64) -> Self {
        Self {
            revision: 0,
            wall: 0.0,
            position: 0.0,
            origin: None,
            fixed: false,
            running: true,
            anchor: now,
        }
    }

    fn advance(&mut self, amount: f64) {
        self.position += amount;
        if !self.fixed {
            self.wall += amount;
        }
    }

    fn next(mut self, method: Method, value: f64, now: u64) -> RwResult<Self> {
        // An immediate install(t) followed by pauseAt(t) freezes that exact tick.
        if self.running && (method != Method::Pause || self.fixed || value != self.wall) {
            self.advance(now.saturating_sub(self.anchor) as f64);
        }
        self.anchor = now;
        self.revision += 1;
        match method {
            Method::Install | Method::System | Method::Fixed => {
                if method == Method::Install && self.origin.is_none() {
                    self.position = 0.0;
                }
                self.origin.get_or_insert(value);
                self.wall = value;
                self.fixed = method == Method::Fixed;
            }
            Method::Run | Method::Forward => self.advance(value),
            Method::Pause => {
                if value < self.wall {
                    return Err(invalid("Error: Cannot fast-forward to the past"));
                }
                self.advance(value - self.wall);
                self.running = false;
            }
            Method::Resume => self.running = true,
        }
        Ok(self)
    }
}

pub(super) struct ClockPlan {
    name: String,
    state: Checkpoint,
    last_script: u64,
    // Only the current interval between user scripts needs its command stream.
    // New documents receive its folded state, never the timer operations.
    commands: Vec<(Method, f64)>,
}

impl ClockPlan {
    fn new() -> RwResult<Self> {
        Ok(Self {
            name: format!("_{}", new_action_dispatch_token()?.replace('-', "$")),
            state: Checkpoint::initial(epoch()),
            last_script: 0,
            commands: Vec::new(),
        })
    }

    fn bootstrap(&self) -> String {
        format!("const {} = {};", self.name, script::SCHEDULER)
    }
}

struct Document {
    page: Arc<PageInner>,
    chain: FrameChain,
    world: World,
    unique: String,
}

struct Scope<'a> {
    browser: &'a Arc<BrowserInner>,
    id: &'a Option<String>,
}

impl Scope<'_> {
    fn context<T>(&self, f: impl FnOnce(&mut ContextState) -> T) -> RwResult<T> {
        self.browser
            .state()
            .contexts
            .get_mut(self.id)
            .filter(|c| !c.closing.load(Ordering::Acquire))
            .map(f)
            .ok_or(RwError::TargetClosed(TargetClosedKind::Context))
    }

    fn pages(&self) -> RwResult<Vec<Arc<PageInner>>> {
        let mut pages = self.context(|c| {
            c.pages
                .values()
                .filter_map(Weak::upgrade)
                .collect::<Vec<_>>()
        })?;
        pages.retain(|p| !p.has_ended());
        Ok(pages)
    }

    // Use the engine's parser even when there is no application page yet.
    async fn parse_date(&self, text: &str, deadline: OperationDeadline) -> RwResult<f64> {
        let client = &self.browser.client;
        let deadline =
            OperationDeadline::new(deadline.remaining_capped(BrowserInner::command_timeout(None))?);
        if let Some(page) = self.pages()?.into_iter().next() {
            let parse = std::pin::pin!(async {
                let frame = page
                    .main_frame_id(client, &page.session_id, deadline.remaining()?)
                    .await?;
                self.parse_in_world(text, &page.session_id, &frame, deadline)
                    .await
            });
            return page.until_scope_end(None, true, None, parse).await;
        }
        let mut params = json!({"url":"about:blank","hidden":true,"background":true});
        if let Some(id) = self.id {
            params["browserContextId"] = json!(id);
        }
        // A temporary parser target has no PageInner to signal its closure.
        let mut events = client.subscribe();
        let blank = create_target_cancellation_safe(self.browser.clone(), params).await?;
        let target = blank.target_id.as_deref().unwrap();
        let reply = client
            .send(
                "Target.attachToTarget",
                json!({"targetId":target,"flatten":true}),
                None,
                deadline.remaining()?,
            )
            .await?;
        let session = reply["sessionId"]
            .as_str()
            .ok_or_else(|| invalid("Missing date parser session"))?;
        let read = async {
            client
                .send(
                    "Page.enable",
                    json!({}),
                    Some(session),
                    deadline.remaining()?,
                )
                .await?;
            self.parse_in_world(text, session, target, deadline).await
        };
        tokio::pin!(read);
        loop {
            tokio::select! {
                result = &mut read => return result,
                event = events.recv() => match event {
                    Ok(event) if page_end_for_ids(session, target, &event).is_none() => (),
                    Err(broadcast::error::RecvError::Closed) => return Err(RwError::Disconnected),
                    _ => return Err(RwError::ExecutionContextDestroyed),
                }
            }
        }
    }

    async fn parse_in_world(
        &self,
        text: &str,
        session: &str,
        frame: &str,
        deadline: OperationDeadline,
    ) -> RwResult<f64> {
        let client = &self.browser.client;
        let (world, id) = utility_context(client, session, frame, deadline).await?;
        let reply = world
            .until_retired(client.send(
                "Runtime.evaluate",
                json!({
                    "expression":format!("Date.parse({})", json!(text)),
                    "contextId":id, "returnByValue":true
                }),
                Some(session),
                deadline.remaining()?,
            ))
            .await?;
        check_evaluation_reply(client, session, &reply, ExceptionStack::Raw)?["value"]
            .as_f64()
            .ok_or_else(|| invalid(format!("Invalid date: {text}")))
    }

    fn apply(&self, op: ClockOp) -> RwResult<()> {
        self.browser.ensure_open()?;
        self.browser.block_on(self.execute(op))
    }

    async fn execute(&self, op: ClockOp) -> RwResult<()> {
        let deadline = OperationDeadline::new(DISABLED_ACTION_TIMEOUT);
        let queue = self.context(|c| c.clock.get_or_insert_with(Default::default).clone())?;
        let mut slot = queue.lock().await;
        let value = match op.date {
            Some(text) => self.parse_date(&text, deadline).await?,
            None => op.value.unwrap_or_else(|| epoch() as f64),
        };
        if slot.is_none() {
            *slot = Some(ClockPlan::new()?);
        }
        let plan = slot.as_mut().unwrap();
        let next = plan.state.next(op.method, value, epoch())?;
        let (registration, pending) = watch::channel(());
        self.context(|c| c.clock_update = Some(pending))?;
        let result = async {
            let live = self.documents(deadline).await?;
            let cleanup = self.publish(plan, next, deadline).await?;
            Ok::<_, RwError>((live, cleanup))
        }
        .await;
        self.context(|c| c.clock_update = None)?;
        drop(registration);
        let (live, cleanup) = result?;
        plan.state = next;
        plan.commands.push((op.method, value));
        self.dispatch(plan, live, deadline).await?;
        cleanup.map_or(Ok(()), Err)
    }

    async fn publish(
        &self,
        plan: &mut ClockPlan,
        state: Checkpoint,
        deadline: OperationDeadline,
    ) -> RwResult<Option<RwError>> {
        let gate = self.context(|c| c.submission.clone())?;
        let first = plan.last_script == 0;
        let mut scripts = Vec::new();
        if first {
            scripts.push(PageCommand::clock_script(&plan.bootstrap(), true));
        }
        let source = format!("{}.restore({});", plan.name, json!(state));
        let checkpoint = PageCommand::clock_script(&source, false);
        let id = checkpoint.script_id();
        scripts.push(checkpoint);
        let (queued, replace) = {
            // A new session either takes the whole snapshot or receives this batch.
            let _turn = gate.lock().unwrap();
            let (revision, pages, mut replace) = self.context(|c| {
                let replace = !first
                    && c.scripts.last().map(PageCommand::script_id) == Some(plan.last_script);
                if first {
                    c.scripts.splice(..0, scripts.iter().cloned());
                } else {
                    c.scripts.extend(scripts.iter().cloned());
                }
                c.revision += 1;
                (
                    c.revision,
                    c.pages
                        .values()
                        .filter_map(Weak::upgrade)
                        .collect::<Vec<_>>(),
                    replace,
                )
            })?;
            let mut queued = Vec::new();
            for page in pages.into_iter().filter(|p| !p.has_ended()) {
                let previous = {
                    let frames = page.frame_state.lock().unwrap();
                    let current = &frames.page.scripts;
                    replace &= current.last().map(PageCommand::script_id) == Some(plan.last_script);
                    first.then(|| current.clone())
                };
                let queue = |cmd| page.queue_change(cmd, deadline, Some(revision));
                queued.extend(scripts.iter().cloned().map(queue));
                // CDP appends registrations. Move older user scripts behind the first
                // checkpoint without running them again in the current document.
                if let Some(previous) = previous {
                    for script in previous {
                        // The same list contains Runtime.addBinding, which has no script ID.
                        if script.method != "Page.addScriptToEvaluateOnNewDocument" {
                            continue;
                        }
                        queued.push(queue(PageCommand::remove_script(script.script_id())));
                        queued.push(queue(script.for_new_documents()));
                    }
                }
            }
            (queued, replace)
        };
        if let Err(error) = collect(queued).await {
            for script in scripts.iter().rev() {
                let _ = self.remove(script.script_id(), deadline).await;
            }
            return Err(error);
        }
        let previous = std::mem::replace(&mut plan.last_script, id);
        if replace {
            // The new revision is already visible. Even if cleanup fails, apply
            // the live command once and never reuse its revision.
            return Ok(self.remove(previous, deadline).await.err());
        }
        plan.commands.clear();
        Ok(None)
    }

    async fn remove(&self, id: u64, deadline: OperationDeadline) -> RwResult<()> {
        let gate = self.context(|c| c.submission.clone())?;
        let queued = {
            let _turn = gate.lock().unwrap();
            let (revision, pages) = self.context(|c| {
                c.scripts.retain(|s| s.script_id() != id);
                c.revision += 1;
                (
                    c.revision,
                    c.pages
                        .values()
                        .filter_map(Weak::upgrade)
                        .collect::<Vec<_>>(),
                )
            })?;
            pages
                .iter()
                .filter(|p| !p.has_ended())
                .map(|page| {
                    page.queue_change(PageCommand::remove_script(id), deadline, Some(revision))
                })
                .collect::<Vec<_>>()
        };
        collect(queued).await
    }

    async fn documents(&self, deadline: OperationDeadline) -> RwResult<Vec<Document>> {
        let mut sessions = HashMap::new();
        for page in self.pages()? {
            let frames = page.frame_state.lock().unwrap();
            for session in frames.page.sessions.values() {
                if session.kind != SessionKind::Private && session.phase == SessionPhase::Ready {
                    sessions.insert(session.session_id.clone(), page.clone());
                }
            }
        }
        let mut enabling = Vec::new();
        for (id, page) in &sessions {
            enabling.push(page.until_closed(enable_runtime(page, id, deadline)));
        }
        collect(enabling).await?;
        // Release the world registry before taking the event log and frame state.
        let worlds = self.browser.client.worlds();
        let candidates = worlds
            .lock()
            .unwrap()
            .by_frame
            .iter()
            .filter_map(|((session, frame, kind), world)| {
                if *kind != WorldKind::Main {
                    return None;
                }
                let page = sessions.get(session)?;
                let unique = world.state.lock().unwrap().unique_id.clone()?;
                Some((page.clone(), frame.clone(), world.clone(), unique))
            })
            .collect::<Vec<_>>();
        let mut log = self.browser.client.event_log.lock().unwrap();
        Ok(candidates
            .into_iter()
            .filter_map(|(page, frame, world, unique)| {
                let docs = log.documents.page(&page.session_id).ok()?;
                let frame = if frame.is_empty() {
                    &docs.main_frame
                } else {
                    &frame
                };
                let chain = FrameChain::pin(
                    docs,
                    &page.frame_state.lock().unwrap(),
                    frame,
                    &world.session_id,
                )
                .ok()?;
                Some(Document {
                    page,
                    chain,
                    world,
                    unique,
                })
            })
            .collect())
    }

    async fn dispatch(
        &self,
        plan: &ClockPlan,
        mut documents: Vec<Document>,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        let mut visited = HashSet::new();
        let mut first_error = None;
        // A document created during registration may have seen only the old
        // checkpoint. Reconcile it without consuming any timers from its load.
        let mut command = plan.commands.last().copied();
        loop {
            documents.retain(|d| visited.insert((d.world.session_id.clone(), d.unique.clone())));
            if !documents.is_empty() {
                let mut calls = Vec::with_capacity(documents.len());
                for doc in &documents {
                    let send = plan.send(&self.browser.client, doc, command, deadline);
                    calls.push(async move {
                        let work = std::pin::pin!(doc.world.until_retired(send));
                        doc.page
                            .until_scope_end(None, false, Some(&doc.chain), work)
                            .await
                    });
                }
                if let Err(error) = collect(calls).await {
                    first_error.get_or_insert(error);
                }
            } else if command.is_none() {
                return first_error.map_or(Ok(()), Err);
            }
            command = None;
            documents = self.documents(deadline).await?;
        }
    }
}

async fn enable_runtime(
    page: &PageInner,
    session: &str,
    deadline: OperationDeadline,
) -> RwResult<()> {
    let mut updates = page.frame_state.lock().unwrap().subscribe_session_updates();
    let timeout = deadline.remaining_capped(BrowserInner::command_timeout(None))?;
    let enable = enable_console_capture_for_session_at_sample(page, session, timeout, None);
    tokio::pin!(enable);
    loop {
        if !page.frame_state.lock().unwrap().page.ready(session) {
            return Ok(());
        }
        tokio::select! {
            result = &mut enable => return result.map(|_| ()),
            _ = updates.changed() => (),
        }
    }
}

fn gone(error: &RwError) -> bool {
    page_state::ended(error)
        || matches!(
            error,
            RwError::ExecutionContextDestroyed
                | RwError::FrameOwnershipChanged
                | RwError::PageCrashed
        )
        || execution_context_destroyed_error(error)
        || rejected_call(error) == Some(RejectedCall::MissingContext)
        || matches!(error, RwError::Cdp { method, message } if method == "Runtime.evaluate"
            && message.contains("Cannot find context"))
}

async fn collect<F: Future<Output = RwResult<()>>>(
    work: impl IntoIterator<Item = F>,
) -> RwResult<()> {
    futures_util::future::join_all(work)
        .await
        .into_iter()
        .try_for_each(|result| match result {
            Err(error) if gone(&error) => Ok(()),
            other => other,
        })
}

impl ClockPlan {
    async fn controller(
        &self,
        client: &CdpClient,
        world: &World,
        unique: &str,
        deadline: OperationDeadline,
    ) -> RwResult<String> {
        if let Some(id) = world.state.lock().unwrap().clock.clone() {
            return Ok(id);
        }
        // Same rule as the binding controller. A cache restore keeps the lexical
        // binding but invalidates the remote handle. Never look up by frame alone.
        let session = &world.session_id;
        let evaluate = |expression: String| async move {
            let reply = client
                .send(
                    "Runtime.evaluate",
                    json!({
                        "expression":expression, "uniqueContextId":unique, "returnByValue":false
                    }),
                    Some(session),
                    deadline.remaining()?,
                )
                .await?;
            Ok::<_, RwError>(
                check_evaluation_reply(client, session, &reply, ExceptionStack::Raw)?["objectId"]
                    .as_str()
                    .map(str::to_owned),
            )
        };
        let lookup = format!(
            "typeof {} === 'undefined' ? undefined : {}",
            self.name, self.name
        );
        let id = match evaluate(lookup).await? {
            Some(id) => id,
            // A document cached before opt-in has no bootstrap.
            None => evaluate(format!("{} {}", self.bootstrap(), self.name))
                .await?
                .ok_or_else(|| invalid("Missing clock controller"))?,
        };
        let mut state = world.state.lock().unwrap();
        if state.gone {
            drop(state);
            client.release_object(session, id);
            return Err(RwError::ExecutionContextDestroyed);
        }
        state.clock = Some(id.clone());
        Ok(id)
    }

    async fn send(
        &self,
        client: &CdpClient,
        doc: &Document,
        command: Option<(Method, f64)>,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        let world = &doc.world;
        let (function, args) = match command {
            Some((method, value)) => (
                "function(s,m,v){return this.command(s,m,v)}",
                json!([{"value":self.state},{"value":method.name()},{"value":value}]),
            ),
            None => (
                "function(s){this.restore(s)}",
                json!([{"value":self.state}]),
            ),
        };
        for attempt in 0..2 {
            let id = self
                .controller(client, world, &doc.unique, deadline)
                .await?;
            let result = client
                .send(
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId":id, "functionDeclaration":function, "arguments":args,
                        "awaitPromise":true, "returnByValue":true
                    }),
                    Some(&world.session_id),
                    deadline.remaining()?,
                )
                .await;
            match result {
                Err(error)
                    if attempt == 0
                        && rejected_call(&error) == Some(RejectedCall::MissingObject) =>
                {
                    world.state.lock().unwrap().clock = None;
                }
                other => {
                    check_evaluation_reply(
                        client,
                        &world.session_id,
                        &other?,
                        ExceptionStack::Raw,
                    )?;
                    return Ok(());
                }
            }
        }
        unreachable!()
    }
}

pub(super) async fn before_navigation(
    page: &PageInner,
    deadline: OperationDeadline,
) -> RwResult<()> {
    loop {
        let pending = page
            .browser
            .state()
            .contexts
            .get(&page.context_id)
            .and_then(|c| c.clock_update.clone());
        let Some(mut wait) = pending else {
            return Ok(());
        };
        if tokio::time::timeout_at(deadline.at, wait.changed())
            .await
            .map_err(|_| RwError::Timeout(deadline.timeout.as_millis() as u64))?
            .is_err()
        {
            return Ok(());
        }
    }
}

impl ContextInner {
    pub(super) fn clock_apply(&self, op: ClockOp) -> RwResult<()> {
        Scope {
            browser: &self.browser,
            id: &self.context_id,
        }
        .apply(op)
    }
}

impl RustwrightBrowserContext {
    pub fn clock_apply(&self, op: ClockOp) -> RwResult<()> {
        self.ensure_open()?;
        self.inner.clock_apply(op)
    }
}

impl RustwrightPage {
    pub fn clock_apply(&self, op: ClockOp) -> RwResult<()> {
        Scope {
            browser: &self.inner.browser,
            id: &self.inner.context_id,
        }
        .apply(op)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        for (method, number, text, expected) in [
            ("install", None, Some("1970-01-01"), Ok(0.0)),
            (
                "setSystemTime",
                None,
                Some("1969-12-31T23:59:59.999Z"),
                Ok(-1.0),
            ),
            (
                "pauseAt",
                None,
                Some("2020-01-01T00:00:00Z"),
                Ok(1577836800000.0),
            ),
            ("runFor", None, Some(""), Ok(0.0)),
            ("runFor", None, Some("08"), Ok(8000.0)),
            ("runFor", None, Some("01:2"), Ok(62000.0)),
            ("fastForward", None, Some("02:34:10"), Ok(9250000.0)),
            ("runFor", None, Some("01:60"), Err("Invalid time 01:60")),
            (
                "runFor",
                None,
                Some("1:20"),
                Err("Clock only understands numbers, 'mm:ss' and 'hh:mm:ss'"),
            ),
            ("runFor", Some("1.1"), None, Ok(2.0)),
            ("fastForward", Some("1.9"), None, Ok(1.0)),
            (
                "runFor",
                Some("-1"),
                None,
                Err("TypeError: Negative ticks are not supported"),
            ),
            (
                "fastForward",
                Some("-1"),
                None,
                Err("Error: Cannot fast-forward to the past"),
            ),
            ("runFor", Some("nan"), None, Err("Invalid ticks: NaN")),
            (
                "fastForward",
                Some("inf"),
                None,
                Err("Invalid ticks: Infinity"),
            ),
            (
                "pauseAt",
                Some("-inf"),
                None,
                Err("Invalid date: -Infinity"),
            ),
            (
                "install",
                Some("-8640000000000000"),
                None,
                Ok(-8640000000000000.0),
            ),
            (
                "setFixedTime",
                Some("8640000000000001"),
                None,
                Err("Invalid date: 8640000000000001"),
            ),
            ("setSystemTime", Some("-1"), None, Ok(-1.0)),
        ] {
            let result = ClockOp::parse(method, number, text)
                .map(|op| op.value.unwrap())
                .map_err(|e| e.to_string());
            assert_eq!(
                result,
                expected.map_err(str::to_owned),
                "{method} {number:?} {text:?}"
            );
        }
    }

    #[test]
    fn checkpoint_arithmetic() {
        use Method::*;
        let mut state = Checkpoint::initial(100);
        for (now, method, value, wall, position, running, fixed) in [
            (100, Install, 1000, 1000, 0, true, false),
            (150, Pause, 2000, 2000, 1000, false, false),
            (500, Run, 10, 2010, 1010, false, false),
            (700, Resume, 0, 2010, 1010, true, false),
            (750, Fixed, 12, 12, 1060, true, true),
            (770, Forward, 30, 12, 1110, true, true),
            (780, System, 50, 50, 1120, true, false),
            (800, Run, 100, 170, 1240, true, false),
        ] {
            let revision = state.revision;
            state = state.next(method, f64::from(value), now).unwrap();
            assert_eq!(state.revision, revision + 1);
            assert_eq!(state.origin, Some(1000.0));
            assert_eq!(state.wall, f64::from(wall));
            assert_eq!(state.position, f64::from(position));
            assert_eq!((state.running, state.fixed), (running, fixed));
            assert_eq!(state.anchor, now);
        }
        assert!(state.next(Pause, 169.0, 800).is_err());
    }
}
