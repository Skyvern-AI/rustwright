use super::*;
use crate::call_log::{navigation::Detail, CallLog, Event};

type Callback = Arc<dyn Fn(Invocation) + Send + Sync>;

struct Handler {
    id: u64,
    selector: Arc<Compiled>,
    no_wait_after: bool,
    remaining: Option<i64>,
    callback: Callback,
}

#[derive(Default)]
pub(super) struct Registry {
    // One per registration, plus one while callers must share an active pass.
    interest: AtomicUsize,
    entries: Mutex<Vec<Handler>>,
    gate: tokio::sync::Mutex<()>,
    checking: AtomicBool,
    running: AtomicU64,
    changed: tokio::sync::Notify,
    pub(super) close_reason: Mutex<Option<String>>,
}

impl Registry {
    pub(super) fn enabled(&self) -> bool {
        self.interest.load(Ordering::Acquire) != 0
    }

    pub(super) fn can_run(&self) -> bool {
        self.enabled() && !delivery::nested(self.running())
    }

    #[cfg(any(feature = "python", test))]
    pub(super) fn add(
        &self,
        selector: Arc<Compiled>,
        no_wait_after: bool,
        remaining: Option<i64>,
        callback: Callback,
    ) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut entries = self.entries.lock().unwrap();
        entries.push(Handler {
            id,
            selector,
            no_wait_after,
            remaining,
            callback,
        });
        self.interest.fetch_add(1, Ordering::Release);
        self.changed.notify_waiters();
        id
    }

    #[cfg(any(feature = "python", test))]
    pub(super) fn remove(&self, selector: &str) -> Vec<u64> {
        let mut entries = self.entries.lock().unwrap();
        let mut ids = Vec::new();
        entries.retain(|h| {
            if h.selector.source() != selector {
                return true;
            }
            ids.push(h.id);
            false
        });
        self.interest.fetch_sub(ids.len(), Ordering::Release);
        ids
    }

    async fn registered(&self) {
        let change = self.changed.notified();
        tokio::pin!(change);
        change.as_mut().enable();
        if !self.enabled() {
            change.await;
        }
    }

    pub(super) fn running(&self) -> u64 {
        self.running.load(Ordering::Acquire)
    }
}

// Keep concurrent callers behind the gate even after consuming the last use.
// Dropping the caller releases both the gate and this interest immediately.
struct Pass<'a>(&'a Registry);

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        self.0.checking.store(false, Ordering::Release);
        self.0.interest.fetch_sub(1, Ordering::Release);
    }
}

// A cancelled caller releases the checkpoint gate. The callback itself still
// owns its pending ID until it finishes, even if its receiver has gone away.
struct Running {
    page: Weak<PageInner>,
    id: u64,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(page) = self.page.upgrade() {
            // A removed registration can have a replacement already in flight.
            let _ = page.handlers.running.compare_exchange(
                self.id,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
}

pub(super) struct Invocation {
    pub(super) id: u64,
    page: Weak<PageInner>,
    running: Option<Running>,
    deadline: Option<OperationDeadline>,
    result: oneshot::Sender<RwResult<bool>>,
}

impl Invocation {
    // Consume a use on delivery, not when a probe or a queued event was created.
    pub(super) fn begin(&mut self) -> Option<bool> {
        let page = self.page.upgrade()?;
        let mut entries = page.handlers.entries.lock().unwrap();
        let index = entries.iter().position(|h| h.id == self.id)?;
        if self.running.is_some()
            || self.result.is_closed()
            || self.deadline.is_some_and(|d| d.remaining().is_err())
            || locator_wait_terminal_error(&page).is_some()
        {
            return None;
        }
        let last = entries[index].remaining.as_mut().is_some_and(|n| {
            *n = n.saturating_sub(1);
            *n == 0
        });
        if last {
            entries.remove(index);
            page.handlers.interest.fetch_sub(1, Ordering::Release);
        }
        self.running = Some(Running {
            page: self.page.clone(),
            id: self.id,
        });
        page.handlers.running.store(self.id, Ordering::Release);
        Some(last)
    }

    pub(super) fn finish(self, result: RwResult<()>) {
        let started = self.running.is_some();
        drop(self.running);
        let _ = self.result.send(result.map(|_| started));
    }
}

pub(super) async fn navigation(
    page: &PageInner,
    cursor: u64,
    log: &mut CallLog<'_>,
) -> RwResult<bool> {
    let (prior, mut change) = {
        let mut events = page.browser.client.event_log.lock().unwrap();
        let docs = events.documents.page(&page.session_id)?;
        if !docs.navigation_pending_since(&docs.main_frame, cursor) {
            return Ok(false);
        }
        log.push(Event::Navigation(Detail::pending(
            docs.pending_navigation_url().as_deref(),
        )));
        (
            docs.pin_documents(&docs.main_frame, &page.session_id).ok(),
            docs.changed.clone().notified_owned(),
        )
    };
    loop {
        change.await;
        let mut events = page.browser.client.event_log.lock().unwrap();
        let docs = events.documents.page(&page.session_id)?;
        if !docs.navigation_pending_since(&docs.main_frame, cursor) {
            if prior.is_none_or(|same| !same(docs)) {
                if let Some(url) = docs.frame_url(&docs.main_frame) {
                    log.push(Event::Navigation(Detail::committed(url)));
                }
            }
            return Ok(true);
        }
        change = docs.changed.clone().notified_owned();
    }
}

pub(super) async fn check(
    page: &Arc<PageInner>,
    deadline: Option<OperationDeadline>,
    cancel: Option<&CancelToken>,
    log: &mut CallLog<'_>,
) -> RwResult<()> {
    run(page, deadline, cancel, log, None).await.map(|_| ())
}

#[derive(Clone, Copy)]
pub(super) struct Observation {
    pub count: usize,
    pub visible: bool,
}

async fn run(
    page: &Arc<PageInner>,
    deadline: Option<OperationDeadline>,
    cancel: Option<&CancelToken>,
    log: &mut CallLog<'_>,
    target: Option<&str>,
) -> RwResult<Option<Observation>> {
    ensure_not_cancelled(cancel)?;
    let pending = {
        let mut events = page.browser.client.event_log.lock().unwrap();
        let docs = events.documents.page(&page.session_id)?;
        docs.navigation_pending_since(&docs.main_frame, 0)
    };
    if !pending && !page.handlers.enabled() {
        return Ok(None);
    }
    let work = Box::pin(async {
        if pending {
            navigation(page, 0, log).await?;
        }
        let observed = if page.handlers.can_run() {
            handlers(page, deadline, log, target).await?
        } else {
            None
        };
        if navigation(page, 0, log).await? {
            return Ok(None);
        }
        Ok(observed)
    });
    let work = cancelable(cancel.cloned(), page.until_closed(work));
    if let Some(d) = deadline {
        d.remaining()?;
        let result = tokio::time::timeout_at(d.at, work)
            .await
            .map_err(|_| locator_wait_timeout(d.timeout))??;
        d.remaining()?;
        Ok(result)
    } else {
        work.await
    }
}

async fn handlers(
    page: &Arc<PageInner>,
    deadline: Option<OperationDeadline>,
    log: &mut CallLog<'_>,
    target: Option<&str>,
) -> RwResult<Option<Observation>> {
    let registry = &page.handlers;
    let Ok(_guard) = registry.gate.try_lock() else {
        // Concurrent calls share the pass, including its wait for disappearance.
        drop(registry.gate.lock().await);
        return Ok(None);
    };
    registry.interest.fetch_add(1, Ordering::Release);
    let _pass = Pass(registry);
    let entries: Vec<_> = registry
        .entries
        .lock()
        .unwrap()
        .iter()
        .map(|h| (h.id, h.selector.clone(), h.no_wait_after))
        .collect();
    // A previous call stopped waiting. Like the server, skip this checkpoint
    // while a registered handler is unresolved. The action itself may proceed.
    let pending = registry.running();
    if entries.is_empty() || entries.iter().any(|(id, _, _)| *id == pending) {
        return Ok(None);
    }
    // A capture already in progress must restore the page before the visibility read.
    registry.checking.store(true, Ordering::Release);
    drop(page.screenshot_lock.lock().await);
    let mut losses = 0;
    let (observations, observed) = loop {
        match probe(page, &entries, target, deadline).await {
            Err(e)
                if losses < ACTION_RESOLUTION_RETRY_LIMIT
                    && EvaluationKind::EngineRead.can_retry(&e) =>
            {
                losses += 1;
                navigation(page, 0, log).await?;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            result => break result?,
        }
    };
    for ((id, selector, no_wait_after), count) in entries.into_iter().zip(observations) {
        if count == 0 {
            continue;
        }
        let callback = registry
            .entries
            .lock()
            .unwrap()
            .iter()
            .find(|h| h.id == id)
            .map(|h| h.callback.clone());
        let Some(callback) = callback else { continue };
        let name = selector::render(selector.source());
        if count > 1 {
            return Err(RwError::StrictViolation(format!(
                "Error: strict mode violation: {name} resolved to {count} elements"
            )));
        }
        log.push(Event::Checkpoint(format!(
            "found {name}, intercepting action to run the handler"
        )));
        let (result, done) = oneshot::channel();
        callback(Invocation {
            id,
            page: Arc::downgrade(page),
            running: None,
            deadline,
            result,
        });
        if !done.await.map_err(|_| RwError::Cancelled)?? {
            continue;
        }
        if let Some(end) = locator_wait_terminal_error(page) {
            return Err(end);
        }
        if no_wait_after {
            log.push(Event::Detail("locator handler has finished"));
        } else {
            log.push(Event::Checkpoint(format!(
                "locator handler has finished, waiting for {name} to be hidden"
            )));
            wait_hidden(page, &selector, deadline, log).await?;
        }
        log.push(Event::Detail(
            "interception handler has finished, continuing",
        ));
    }
    Ok(observed)
}

// A handler can take its own screenshot. Other captures must let the pass
// finish without keeping the screenshot queue locked while they wait.
pub(super) async fn lock_screenshot(page: &PageInner) -> tokio::sync::OwnedMutexGuard<()> {
    loop {
        let lock = page.screenshot_lock.clone().lock_owned().await;
        if !page.handlers.checking.load(Ordering::Acquire)
            || delivery::nested(page.handlers.running())
        {
            return lock;
        }
        drop(lock);
        drop(page.handlers.gate.lock().await);
    }
}

const TARGET: &str = r#"
if (!checks.some(Boolean)) {
    const target = all(__TARGET__);
    checks.push(target.length, Number(!!target.length && visible(target[0])));
}
"#;

const VISIBILITY: &str = r#"
const handlerVisibility = nodes => nodes.length > 1 ? nodes.length :
    Number(!!nodes.length && visible(nodes[0]));
"#;

fn transport(deadline: Option<OperationDeadline>) -> OperationDeadline {
    deadline.unwrap_or_else(|| OperationDeadline::new(BrowserInner::command_timeout(None)))
}

async fn probe(
    page: &Arc<PageInner>,
    entries: &[(u64, Arc<Compiled>, bool)],
    target: Option<&str>,
    deadline: Option<OperationDeadline>,
) -> RwResult<(Vec<usize>, Option<Observation>)> {
    let mut counts = vec![0; entries.len()];
    type Group = (LocatorSessionResolution, Vec<(usize, String)>);
    let mut groups: Vec<Group> = Vec::new();
    for (index, (_, selector, _)) in entries.iter().enumerate() {
        let d = transport(deadline);
        let route = resolve_selector(page.clone(), selector.wire(true), d, true).await?;
        if route.chain.missing || route.owners_hidden(page, d).await? {
            continue;
        }
        // A custom engine can require adoption from the main world.
        if route.chain.root.is_none()
            && route.engine_world()?.is_none()
            && !aria::has_ref(&route.locator_json)
        {
            if let Some((_, indices)) = groups.iter_mut().find(|(r, _)| {
                r.session_id == route.session_id
                    && r.frame_id == route.frame_id
                    && r.chain.root.is_none()
                    && !aria::has_ref(&r.locator_json)
                    && matches!(r.engine_world(), Ok(None))
            }) {
                indices.push((index, route.locator_json));
                continue;
            }
        }
        groups.push((route, vec![(index, String::new())]));
    }
    // A plain main-frame wait can share the read. Never query its target
    // before a visible handler, or run a user engine speculatively.
    let joint = groups.len() == 1
        && entries.iter().all(|(_, h, _)| {
            h.spec()["kind"] != "frame"
                && h.spec()["any_frame"] != true
                && h.spec().get("start").is_none()
                && h.engine_world().is_none()
                && !aria::has_ref(h.wire(true))
        });
    let mut observed = None;
    for (route, indices) in groups {
        let mut body = format!("{VISIBILITY}const checks = [handlerVisibility(matches)");
        for (_, spec) in indices.iter().skip(1) {
            body.push_str(",handlerVisibility(all(");
            body.push_str(spec);
            body.push_str("))");
        }
        body.push_str("];");
        if let Some(wire) = target.filter(|_| joint) {
            let spec = selector::lowered(wire)?;
            if spec["kind"] != "frame"
                && spec["any_frame"] != true
                && spec.get("start").is_none()
                && selector::engine_world(&spec).is_none()
                && !aria::has_ref(wire)
            {
                body.push_str(&TARGET.replace("__TARGET__", wire));
            }
        }
        body.push_str("return checks;");
        let template = full_locator_template(aria::has_ref(&route.locator_json));
        let runtime = template.runtime();
        let script = template.script(
            &route.locator_json,
            0,
            &body,
            route.root_argument(),
            Some(runtime),
        );
        let json = evaluate_locator_resolution(
            EvaluationKind::EngineRead,
            page,
            &route,
            EvaluationExpression::Utility(script, runtime),
            transport(deadline),
            Duration::ZERO,
        )
        .await?;
        let mut values: Vec<usize> = serde_json::from_value(decode_runtime_serialized_value(
            serde_json::from_str(&json)?,
        ))?;
        if values.len() == indices.len() + 2 {
            let visible = values.pop().unwrap() != 0;
            observed = Some(Observation {
                count: values.pop().unwrap(),
                visible,
            });
        }
        if values.len() != indices.len() {
            return Err(RwError::ExecutionContextDestroyed);
        }
        for ((index, _), count) in indices.into_iter().zip(values) {
            counts[index] = count;
        }
    }
    Ok((counts, observed))
}

async fn wait_hidden(
    page: &Arc<PageInner>,
    selector: &Compiled,
    deadline: Option<OperationDeadline>,
    log: &mut CallLog<'_>,
) -> RwResult<()> {
    let body = format!(
        "{}return el && visible(el) ? preview(el) : null;",
        actions::PREVIEW
    );
    let mut losses = 0;
    let mut delays = [20, 50, 100, 100].into_iter().chain(std::iter::repeat(500));
    loop {
        let read = async {
            let d = transport(deadline);
            let route = resolve_selector(page.clone(), selector.wire(false), d, true).await?;
            if route.chain.missing || route.owners_hidden(page, d).await? {
                return Ok("null".to_owned());
            }
            evaluate_locator_resolution(
                EvaluationKind::EngineRead,
                page,
                &route,
                route.utility_script(0, &body),
                d,
                Duration::ZERO,
            )
            .await
        };
        match read.await {
            Ok(json) => match serde_json::from_str::<Option<String>>(&json)? {
                None => return Ok(()),
                Some(node) => {
                    losses = 0;
                    log.push(Event::Resolved(format!("visible {node}")));
                }
            },
            Err(e)
                if losses < ACTION_RESOLUTION_RETRY_LIMIT
                    && EvaluationKind::EngineRead.can_retry(&e) =>
            {
                losses += 1
            }
            Err(e) => return Err(e),
        }
        tokio::time::sleep(Duration::from_millis(delays.next().unwrap())).await;
    }
}

// Fill and element actions combine lookup and dispatch in their normal probe.
// Split them only when the lookup can be followed by a handler.
pub(super) async fn before_action(
    page: &Arc<PageInner>,
    deadline: OperationDeadline,
    log: &mut CallLog<'_>,
    lookup: Option<(&str, bool)>,
) -> RwResult<()> {
    let observed = run(
        page,
        Some(deadline),
        None,
        log,
        lookup.map(|(wire, _)| wire),
    )
    .await?;
    let Some((wire, strict)) = lookup else {
        return Ok(());
    };
    if !page.handlers.can_run() {
        return Ok(());
    }
    let count = match observed {
        Some(observation) => observation.count,
        None => {
            let d = deadline;
            let read = async {
                let route = resolve_locator_action_session(page.clone(), wire, d).await?;
                let expression = route.utility_script(0, "return matches.length;");
                let json = evaluate_locator_resolution(
                    EvaluationKind::EngineRead,
                    page,
                    &route,
                    expression,
                    d,
                    Duration::ZERO,
                )
                .await?;
                Ok(serde_json::from_str::<usize>(&json)?)
            };
            tokio::time::timeout_at(d.at, Box::pin(page.until_closed(read)))
                .await
                .map_err(|_| locator_wait_timeout(d.timeout))??
        }
    };
    if count > 0 && (!strict || count == 1) {
        check(page, Some(deadline), None, log).await?;
    }
    Ok(())
}

pub(super) fn with_log(error: RwError, log: &CallLog<'_>) -> RwError {
    match error {
        RwError::Timeout(ms) if !log.is_empty() => RwError::WaitTimeout(ms, log.render()),
        other => other,
    }
}

pub(super) async fn wait<T, F, Fut>(
    page: &Arc<PageInner>,
    frame_id: Option<&str>,
    selector: &str,
    state: &str,
    timeout: Duration,
    target: Option<&str>,
    mut attempt: F,
) -> RwResult<T>
where
    F: FnMut(OperationDeadline, bool, Option<Observation>) -> Fut,
    Fut: Future<Output = RwResult<T>> + Unpin,
{
    let deadline = OperationDeadline::new(timeout);
    let mut log = CallLog::default();
    let work = Box::pin(async {
        let mut losses = 0;
        loop {
            deadline.remaining()?;
            let observation = run(page, Some(deadline), None, &mut log, target).await?;
            let enabled = page.handlers.enabled();
            let polling = enabled && !delivery::nested(page.handlers.running());
            let mut read = attempt(deadline, polling, observation);
            // A new registration can change an observer read into a polling wait.
            let result = tokio::select! {
                biased;
                _ = page.handlers.registered(), if !enabled => continue,
                result = &mut read => result,
            };
            match result {
                Err(RwError::LocatorMissing) => {
                    losses = 0;
                    tokio::time::sleep(deadline.remaining_capped(Duration::from_millis(20))?).await;
                }
                Err(e)
                    if losses < ACTION_RESOLUTION_RETRY_LIMIT
                        && EvaluationKind::EngineRead.can_retry(&e) =>
                {
                    losses += 1;
                    verify_locator_wait_target_liveness(page, deadline).await?;
                    wait_before_rearming_locator_wait(page, deadline).await?;
                }
                result => return result,
            }
            // The retry timer and a removal notification can be ready on the same poll.
            if let Some(id) = frame_id {
                page.check_frame_attached(id)?;
            }
        }
    });
    let mut result = tokio::time::timeout_at(deadline.at, page.until_frame_end(frame_id, work))
        .await
        .unwrap_or_else(|_| Err(locator_wait_timeout(timeout)));
    // Removal can race a final observation (especially a successful absence) or timeout.
    if let Some(id) = frame_id.filter(|_| matches!(result, Ok(_) | Err(RwError::Timeout(_)))) {
        result = page.check_frame_attached(id).and(result);
    }
    result.map_err(|error| {
        let mut message = format!("waiting for {}", selector::render(selector));
        if state != "attached" {
            message.push_str(&format!(" to be {state}"));
        }
        let mut full = CallLog::default();
        full.push(Event::WaitState(message));
        full.append(log);
        match error {
            RwError::Timeout(_) => with_log(locator_wait_timeout(timeout), &full),
            error => {
                RwError::WaitFailed(Box::new(named_strict_error(error, selector)), full.render())
            }
        }
    })
}

// ElementHandle waits follow the original node, even if a new element occupies its path.
#[cfg(feature = "python")]
const HANDLE_VISIBILITY: &str = r#"function(node, kind) {
    if (!node.isConnected) return null;
    const el = node.nodeType === 1 ? node : node.parentElement;
    return !!el && this.locators[kind](document).visible(el);
}"#;

#[cfg(feature = "python")]
pub(super) async fn wait_for_visibility(
    page: &Arc<PageInner>,
    handle: &Value,
    visible: bool,
    timeout: Duration,
    cancel: Option<CancelToken>,
) -> RwResult<()> {
    let deadline = OperationDeadline::new(timeout);
    let mut log = CallLog::default();
    let work = Box::pin(async {
        check(page, Some(deadline), None, &mut log).await?;
        let client = &page.browser.client;
        let session = handle["__rustwright_session_id"]
            .as_str()
            .unwrap_or(&page.session_id);
        let route = page
            .resolve_frame(handle["__rustwright_frame_id"].as_str(), deadline, false)
            .await?;
        if route.session_id != session {
            return Err(RwError::ExecutionContextDestroyed);
        }
        let (world, _) = execution_context_for_locator_resolution(page, &route, deadline).await?;
        let codec = world_codec(client, &world, None, None, deadline).await?;
        let mut temp = TemporaryObjects::new(client, session);
        let node = adopt(&mut temp, &world, handle, deadline).await?;
        let template = locator_template(r#"{"kind":"css","selector":"*"}"#, HANDLE_VISIBILITY);
        let args = json!([node, {"value": template.kind}]);
        loop {
            route.check(page)?;
            let (reply, _) = send_serialized_evaluate(
                client,
                &world,
                &codec,
                HANDLE_VISIBILITY,
                Some(template.runtime()),
                deadline,
                args.clone(),
                true,
                false,
                None,
                None,
            )
            .await?;
            let remote = check_evaluation_reply(client, session, &reply, ExceptionStack::Raw)?;
            match remote["value"].as_bool() {
                Some(shown) => {
                    if (shown && !route.owners_hidden(page, deadline).await?) == visible {
                        return Ok(());
                    }
                }
                None if !visible => return Ok(()),
                None => {
                    return Err(RwError::Message(
                        "Element is not attached to the DOM".into(),
                    ))
                }
            }
            tokio::time::sleep(deadline.remaining_capped(Duration::from_millis(20))?).await;
            check(page, Some(deadline), None, &mut log).await?;
        }
    });
    let wait = cancelable(
        cancel,
        page.until_frame_end(handle["__rustwright_frame_id"].as_str(), work),
    );
    let result = tokio::time::timeout_at(deadline.at, wait)
        .await
        .unwrap_or_else(|_| Err(locator_wait_timeout(timeout)));
    result.map_err(|e| match e {
        RwError::Timeout(_) => with_log(locator_wait_timeout(timeout), &log),
        other => other,
    })
}
