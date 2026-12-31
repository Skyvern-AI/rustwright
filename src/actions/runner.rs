use super::probe::Pin;
use super::*;

const ACTION_DELAYS: [u64; 5] = [0, 20, 100, 100, 500];

fn selector_delay(timeout: Duration, index: usize) -> u64 {
    [20, 50, 100, 100, 500]
        .into_iter()
        .take(index.min(4) + 1)
        .take_while(|ms| Duration::from_millis(*ms) <= timeout / 5)
        .last()
        .unwrap_or(0)
}

impl PageInner {
    pub(crate) async fn lock_input(
        &self,
        deadline: OperationDeadline,
    ) -> RwResult<tokio::sync::OwnedMutexGuard<InputState>> {
        tokio::time::timeout_at(deadline.at, self.input.clone().lock_owned())
            .await
            .map_err(|_| locator_wait_timeout(deadline.timeout))
    }
}

async fn preflight(
    page: &Arc<PageInner>,
    pin: &mut Option<Pin>,
    plan: &ActionPlan,
    attempt: usize,
    deadline: OperationDeadline,
    already_locked: bool,
) -> RwResult<(Value, Option<tokio::sync::OwnedMutexGuard<InputState>>)> {
    if pin.is_none() {
        *pin = Some(Pin::resolve(page.clone(), plan, deadline).await?);
    }
    let lock = if already_locked {
        None
    } else {
        Some(page.lock_input(deadline).await?)
    };
    let target = pin.as_mut().unwrap();
    let reply = target.prepare(plan, attempt, deadline).await?;
    target.check_documents()?;
    Ok((reply, lock))
}

fn reason(status: &str) -> Option<&'static str> {
    Some(match status {
        "stable" => "element is not stable",
        "visible" | "noBox" => "element is not visible",
        "enabled" => "element is not enabled",
        "inert" => "element is inert",
        "outside" => "element is outside of the viewport",
        _ => return None,
    })
}

type Prepared = (
    Pin,
    [f64; 2],
    Option<tokio::sync::OwnedMutexGuard<InputState>>,
);

// A drag owns the input lock from the source press through destination preparation.
pub(crate) async fn prepare_point(
    page: &Arc<PageInner>,
    mut plan: ActionPlan,
    destination: bool,
    cancel: Option<CancelToken>,
) -> RwResult<Prepared> {
    plan.name = if destination { "drag target" } else { "drag" };
    let mut point = None;
    let mut committed = false;
    Box::pin(execute(
        page.clone(),
        Arc::new(plan),
        cancel,
        &mut CallLog::default(),
        &mut committed,
        Some((&mut point, destination)),
    ))
    .await?;
    point.ok_or(RwError::LocatorMissing)
}

async fn execute(
    page: Arc<PageInner>,
    plan: Arc<ActionPlan>,
    cancel: Option<CancelToken>,
    log: &mut CallLog<'_>,
    committed: &mut bool,
    mut point: Option<(&mut Option<Prepared>, bool)>,
) -> RwResult<bool> {
    let deadline = OperationDeadline::new(plan.timeout);
    let frame = plan.options.frame_id.as_deref();
    let handle = plan.target.handle.is_some();
    let hover = matches!(plan.operation, Operation::Hover);
    let scroll = matches!(plan.operation, Operation::ScrollIntoView);
    let destination = point.as_ref().is_some_and(|(_, destination)| *destination);
    let mut pin = None;
    let mut attempt = 0;
    let mut losses = 0;
    let mut misses = 0;
    let mut delay = 0;
    loop {
        if attempt > 0 {
            log.push(Event::Attempt(plan.name, true, plan.options.trial));
        }
        if delay > 0 {
            log.push(Event::Delay(delay));
            let sleep = std::pin::pin!(async {
                tokio::time::sleep(Duration::from_millis(delay).min(deadline.remaining()?)).await;
                deadline.remaining().map(|_| ())
            });
            cancelable(cancel.clone(), page.until_frame_end(frame, sleep)).await?;
        }
        deadline.remaining()?;
        let prepared = {
            let work = std::pin::pin!(async {
                if !plan.options.force && !destination {
                    checkpoint::check(&page, Some(deadline), cancel.as_ref(), log).await?;
                }
                Ok(preflight(&page, &mut pin, &plan, attempt, deadline, destination).await)
            });
            cancelable(cancel.clone(), page.until_frame_end(frame, work)).await?
        };
        let (mut reply, state) = match prepared {
            Ok(value) => value,
            Err(e)
                if is_transient_actionability_target_error(&e)
                    || (matches!(e, RwError::TargetClosed(TargetClosedKind::Target))
                        && plan.target.compiled.spec()["kind"] == "frame")
                    || (matches!(e, RwError::Timeout(_)) && deadline.remaining().is_ok()) =>
            {
                if handle && !matches!(e, RwError::Timeout(_)) {
                    return Err(RwError::Message(
                        "Element is not attached to the DOM".into(),
                    ));
                }
                if is_transient_probe_error(&e) || page_state::ended(&e) {
                    if losses >= ACTION_RESOLUTION_RETRY_LIMIT {
                        return Err(e);
                    }
                    losses += 1;
                } else {
                    losses = 0;
                }
                pin = None;
                attempt = 0;
                delay = selector_delay(plan.timeout, misses);
                misses += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        losses = 0;
        if let Some(Value::String(preview)) = reply.get_mut("preview").map(Value::take) {
            log.push(Event::Resolved(preview));
        }
        let status = reply["status"].as_str().unwrap_or("");
        match status {
            "resolved" => {
                // Run the attempt checkpoint on this pin, outside the input lock.
                delay = 0;
                continue;
            }
            "strict" => {
                let count = reply["count"].as_u64().unwrap_or_default();
                let mut text = format!(
                    "Error: strict mode violation: {} resolved to {count} elements",
                    selector::render(plan.target.compiled.source())
                );
                for (i, node) in reply["previews"].as_array().into_iter().flatten().enumerate() {
                    text.push_str(&format!("\n    {}) {}", i + 1, node.as_str().unwrap_or("")));
                }
                return Err(RwError::StrictViolation(text));
            }
            "missing" | "detached" | "frame" => {
                if handle && status != "frame" {
                    return Err(RwError::Message("Element is not attached to the DOM".into()));
                }
                if status == "detached" {
                    log.push(Event::Detached);
                }
                if status == "frame" {
                    log.push(Event::Detail("element is inside a hidden frame, retrying"));
                }
                pin = None;
                attempt = 0;
                delay = selector_delay(plan.timeout, misses);
                misses += 1;
                continue;
            }
            "done" => return Ok(false),
            "invalid" => return Err(RwError::Message("Error: Not a checkbox or radio button".into())),
            "radio" => return Err(RwError::Message("Cannot uncheck radio button. Radio buttons can only be unchecked by selecting another radio button in the same group.".into())),
            _ => {}
        }
        if attempt == 0 {
            log.push(Event::Attempt(plan.name, false, plan.options.trial));
        }
        delay = ACTION_DELAYS[attempt.min(4)];
        attempt += 1;
        if !plan.options.force {
            log.push(Event::Detail(if scroll {
                "waiting for element to be stable"
            } else if hover {
                "waiting for element to be visible and stable"
            } else {
                "waiting for element to be visible, enabled and stable"
            }));
            if matches!(status, "visible" | "enabled" | "stable" | "inert") {
                log.push(Event::Detail(reason(status).unwrap()));
                continue;
            }
            log.push(Event::Detail(if scroll {
                "element is stable"
            } else if hover {
                "element is visible and stable"
            } else {
                "element is visible, enabled and stable"
            }));
        }
        log.push(Event::Detail("scrolling into view if needed"));
        log.push(Event::Detail("done scrolling"));
        if let Some(reason) = reason(status) {
            if plan.options.force {
                return Err(RwError::Message(if status == "outside" {
                    "Element is outside of the viewport".into()
                } else {
                    "Element is not visible".into()
                }));
            }
            log.push(Event::Detail(reason));
            continue;
        }
        if status == "blocked" {
            log.push(Event::Blocked(
                reply["reason"].as_str().unwrap_or_default().into(),
            ));
            continue;
        }
        let (Some(x), Some(y)) = (reply["x"].as_f64(), reply["y"].as_f64()) else {
            return Err(RwError::Message(
                "Invalid pointer preparation result".into(),
            ));
        };
        if status != "ready" || scroll {
            return Err(RwError::Message(
                "Unexpected pointer preparation result".into(),
            ));
        }
        let target = pin.take().unwrap();
        deadline.remaining()?;
        if let Some((output, _)) = point.take() {
            let xy = crate::input::drag::page_point([x, y], target.page_offset);
            *output = Some((target, xy, state));
            return Ok(true);
        }
        let state = state.expect("pointer action owns input");
        log.push(Event::Performing(plan.name));
        let guard = cancel
            .as_ref()
            .map(CancelToken::begin_physical_action)
            .transpose()?;
        *committed = true;
        // Dropping the language future detaches this task. It still owns the
        // input lock, releases, restoration and the exact interceptor it armed.
        let task = tokio::spawn(dispatch::perform(
            target,
            state,
            plan.clone(),
            [x, y],
            deadline,
        ));
        let (target, result, cursor) = page
            .until_closed(async {
                tokio::time::timeout_at(deadline.at, task)
                    .await
                    .map_err(|_| locator_wait_timeout(plan.timeout))?
                    .map_err(|e| RwError::Message(e.to_string()))?
            })
            .await?;
        drop(guard);
        // The only back edge after input requires positive suppression evidence.
        if let Some(reason) = result["blocked"].as_str() {
            *committed = false;
            log.push(Event::Blocked(reason.into()));
            pin = Some(target);
            continue;
        }
        drop(target);
        let expected = match plan.operation {
            Operation::SetChecked(value) if !plan.options.trial => Some(value),
            _ => None,
        };
        let wait = plan.waits_for_navigation();
        if wait || expected.is_some() {
            log.push(Event::Detail(if plan.options.trial {
                "trial click action done"
            } else {
                "click action done"
            }));
            log.push(Event::Detail("waiting for scheduled navigations to finish"));
        }
        if wait {
            page.until_closed(async {
                if plan.options.force {
                    // Forced clicks have no observer reply to order the navigation events.
                    page.browser
                        .client
                        .send(
                            "Page.enable",
                            json!({}),
                            Some(&page.session_id),
                            deadline.remaining()?,
                        )
                        .await?;
                }
                tokio::time::timeout_at(deadline.at, checkpoint::navigation(&page, cursor, log))
                    .await
                    .map_err(|_| locator_wait_timeout(deadline.timeout))?
            })
            .await?;
        }
        if let Some(expected) = expected {
            log.push(Event::Detail("navigations have finished"));
            dispatch::verify_checked(&result, expected)?;
        }
        return Ok(true);
    }
}

pub(crate) async fn run(
    page: Arc<PageInner>,
    plan: ActionPlan,
    cancel: Option<CancelToken>,
) -> RwResult<bool> {
    let plan = Arc::new(plan);
    let mut log = CallLog::default();
    if plan.target.handle.is_none() {
        log.push(Event::Waiting(plan.target.compiled.source()));
    }
    let mut committed = false;
    Box::pin(execute(
        page.clone(),
        plan.clone(),
        cancel,
        &mut log,
        &mut committed,
        None,
    ))
    .await
    .map_err(|e| {
        // The owner can end on the same tick as a transport timeout.
        if let Some(end) = locator_wait_terminal_error(&page) {
            return end;
        }
        if let Some(end) = page.document_change().err() {
            return end;
        }
        if !page.browser.client.is_connected() {
            return RwError::Disconnected;
        }
        match e {
            RwError::Timeout(_) => {
                let ms = plan
                    .options
                    .timeout
                    .unwrap_or(duration_millis_u64(plan.timeout) as f64);
                let message = format!("Timeout {ms}ms exceeded.{}", log.render());
                let evidence = if committed {
                    FillAttemptEvidence::SettleWritten
                } else {
                    FillAttemptEvidence::Resolve
                };
                ActionTimeoutError::from_attempt_raw_json(
                    "pointer",
                    plan.name,
                    json!({"message":message}).to_string(),
                    &Value::Null,
                    None,
                    evidence,
                )
                .into()
            }
            RwError::Message(m) => RwError::Message(m + &log.render()),
            RwError::StrictViolation(m) => RwError::StrictViolation(m + &log.render()),
            other => other,
        }
    })
}
