use super::probe::Pin;
use super::*;

#[derive(Default)]
pub(crate) struct InputState {
    pub x: f64,
    pub y: f64,
    pub buttons: i64,
    pub(crate) drag: Option<Value>,
    pub(crate) last_button: Option<&'static str>,
    pub modifiers: i64,
    pub keys: HashMap<String, String>,
    pub(crate) uncertain_key: Option<String>,
    uncertain: i64,
}

impl InputState {
    pub fn button(name: &str) -> (&'static str, i64) {
        match name {
            "middle" => ("middle", 4),
            "right" => ("right", 2),
            _ => ("left", 1),
        }
    }

    pub fn begin_click(
        &mut self,
        x: f64,
        y: f64,
        mask: i64,
        count: i64,
    ) -> (f64, f64, i64, &'static str) {
        let start = (
            self.x,
            self.y,
            self.buttons,
            self.last_button.unwrap_or("none"),
        );
        self.x = x;
        self.y = y;
        self.last_button = None;
        if count > 0 {
            self.buttons &= !mask;
        }
        start
    }

    pub async fn move_to(
        &mut self,
        client: &CdpClient,
        session: &str,
        [x, y]: [f64; 2],
        steps: u32,
        modifiers: i64,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        let (sx, sy) = (self.x, self.y);
        if steps == 0 {
            (self.x, self.y) = (x, y);
            return Ok(());
        }
        for step in 1..=steps {
            let fraction = f64::from(step) / f64::from(steps);
            self.x = sx + (x - sx) * fraction;
            self.y = sy + (y - sy) * fraction;
            if let Err(error) = self.move_step(client, session, modifiers, deadline).await {
                if self.buttons & 1 != 0 {
                    self.abort_drag(client, session).await;
                }
                return Err(error);
            }
        }
        Ok(())
    }

    pub async fn mouse_event(
        &mut self,
        client: &CdpClient,
        session: &str,
        mut event: Value,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        let modifiers = event["modifiers"].as_i64().unwrap_or(self.modifiers);
        let moving = event["type"] == "mouseMoved";
        let wheel = event["type"] == "mouseWheel";
        // Keep the initial wheel nudge under the same lock as the wheel itself.
        if moving || (wheel && self.x == 0.0 && self.y == 0.0) {
            let steps = event["steps"]
                .as_i64()
                .unwrap_or(1)
                .clamp(0, u32::MAX.into()) as u32;
            let xy = [
                event["x"].as_f64().unwrap_or(1.0),
                event["y"].as_f64().unwrap_or(1.0),
            ];
            self.move_to(client, session, xy, steps, modifiers, deadline)
                .await?;
            if moving {
                return Ok(());
            }
        }
        if self.drag.is_some() && !wheel {
            if event["type"] == "mouseReleased" {
                return self.drop_drag(client, session, deadline).await;
            }
            return Ok(());
        }
        let mut buttons = self.buttons;
        let mut last = self.last_button;
        if !wheel {
            let (button, mask) = Self::button(event["button"].as_str().unwrap_or("left"));
            if event["type"] == "mousePressed" {
                buttons |= mask;
                last = Some(button);
            } else {
                buttons &= !mask;
                // Any up clears the move button, even if another button is held.
                last = None;
            }
            event["force"] = json!(if buttons == 0 { 0.0 } else { 0.5 });
        }
        event["x"] = json!(self.x);
        event["y"] = json!(self.y);
        event["buttons"] = json!(buttons);
        event["modifiers"] = json!(modifiers);
        client
            .send(
                "Input.dispatchMouseEvent",
                event,
                Some(session),
                deadline.remaining()?,
            )
            .await?;
        // A rejected or unconfirmed press must not change the next move.
        self.buttons = buttons;
        self.last_button = last;
        Ok(())
    }

    pub async fn begin_drag(
        &mut self,
        client: &CdpClient,
        session: &str,
        start: [f64; 2],
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        self.move_to(client, session, start, 1, self.modifiers, deadline)
            .await?;
        let press = json!({"type":"mousePressed","button":"left","clickCount":1,"modifiers":self.modifiers});
        let result = self.mouse_event(client, session, press, deadline).await;
        if result.is_err() {
            // A lost reply can leave Chromium holding the button.
            self.abort_drag(client, session).await;
        }
        result
    }

    pub fn finish_drag(&mut self, x: f64, y: f64) {
        self.x = x;
        self.y = y;
        self.buttons &= !1;
        self.last_button = None;
    }

    pub async fn reconcile(
        &mut self,
        page: &PageInner,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        if self.uncertain != 0 {
            self.modifiers(page, self.modifiers, deadline, false)
                .await?;
        }
        Ok(())
    }

    async fn modifiers(
        &mut self,
        page: &PageInner,
        desired: i64,
        deadline: OperationDeadline,
        restoring: bool,
    ) -> RwResult<()> {
        let changed = (self.modifiers ^ desired) | self.uncertain;
        if changed == 0 {
            return Ok(());
        }
        let mut result = Ok(());
        let mut replies = Vec::new();
        let client = &page.browser.client;
        for key in ["Alt", "Control", "Meta", "Shift"] {
            let bit = native_modifier_mask(key).unwrap();
            if changed & bit == 0 {
                continue;
            }
            let code = self
                .keys
                .iter()
                .find(|(_, name)| name.as_str() == key)
                .map(|(code, _)| code.as_str())
                .unwrap_or(key);
            let descriptor = native_key_descriptor(code, page.browser.keyboard_platform.get())?;
            let event = if desired & bit == 0 {
                "keyUp"
            } else {
                "rawKeyDown"
            };
            let mask = (self.modifiers & !bit) | (desired & bit);
            let params = native_key_event_params(&descriptor, event, mask);
            if restoring {
                // Send every restoration before waiting. A lost reply must not strand later keys.
                self.uncertain |= bit;
                self.modifiers = mask;
                match client.enqueue(
                    "Input.dispatchKeyEvent",
                    params,
                    Some(&page.session_id),
                    deadline.remaining()?,
                ) {
                    Ok(command) => replies.push((bit, command)),
                    Err(error) => result = Err(error),
                }
            } else {
                let outcome = client
                    .send_with_write_status(
                        "Input.dispatchKeyEvent",
                        params,
                        Some(&page.session_id),
                        deadline.remaining()?,
                    )
                    .await;
                if outcome.write_status != TransportWriteStatus::NotWritten {
                    self.modifiers = mask;
                    self.uncertain |= bit;
                }
                outcome.result?;
                self.uncertain &= !bit;
            }
        }
        for (bit, command) in replies {
            match command.wait_with_deadline(Some(deadline.at)).await {
                Ok(_) => self.uncertain &= !bit,
                Err(error) => result = Err(error),
            }
        }
        result
    }
}

async fn input(
    pin: &Pin,
    state: &mut InputState,
    plan: &ActionPlan,
    [x, y]: [f64; 2],
    deadline: OperationDeadline,
    queued: Option<oneshot::Sender<()>>,
) -> RwResult<()> {
    pin.check_documents()?;
    let session = &pin.resolution.session_id;
    let client = &pin.page.browser.client;
    let modifiers = state.modifiers;
    let o = &plan.options;
    let steps = o.steps.unwrap_or(1).max(1);
    if matches!(plan.operation, Operation::Tap) {
        let remaining = deadline.remaining()?;
        let start = client.enqueue(
            "Input.dispatchTouchEvent",
            json!({"type":"touchStart","touchPoints":[{"x":x,"y":y,"id":0,"radiusX":1,"radiusY":1,"force":1}],"modifiers":modifiers}),
            Some(session), remaining,
        )?;
        let end = client.enqueue(
            "Input.dispatchTouchEvent",
            json!({"type":"touchEnd","touchPoints":[],"modifiers":modifiers}),
            Some(session),
            remaining,
        )?;
        let (start, end) = tokio::join!(start.wait(), end.wait());
        start?;
        end?;
        return Ok(());
    }
    if matches!(plan.operation, Operation::Hover) {
        return state
            .move_to(
                client,
                &pin.page.session_id,
                crate::input::drag::page_point([x, y], pin.page_offset),
                steps,
                modifiers,
                deadline,
            )
            .await;
    }
    let (button, mask) = InputState::button(o.button.as_deref().unwrap_or("left"));
    let count = o.click_count.unwrap_or(1);
    let (sx, sy, buttons, move_button) = state.begin_click(x, y, mask, count);
    dispatch_mouse_click_sequence_in_session(
        client,
        session,
        sx,
        sy,
        x,
        y,
        steps,
        button,
        mask,
        count,
        o.delay.max(0.0),
        buttons,
        move_button,
        modifiers,
        deadline,
        queued,
    )
    .await
}

async fn wait_for_evaluation_stall(pin: &Pin, cursor: u64) -> RwResult<()> {
    let page = &pin.page;
    let session = &pin.resolution.session_id;
    let frame = &pin.resolution.frame_id;
    loop {
        let change = {
            let mut log = page.browser.client.event_log.lock().unwrap();
            if log.active_dialogs.keys().any(|id| {
                log.documents
                    .network_owner(id)
                    .is_some_and(|owner| owner.page.as_ref() == page.session_id.as_str())
            }) {
                return Ok(());
            }
            let Some(owner) = log.documents.network_owner(session) else {
                return Ok(());
            };
            let root = owner.frame.clone();
            let docs = log.documents.page(&page.session_id)?;
            if docs.evaluation_stalled(frame, &root, cursor) {
                return Ok(());
            }
            docs.changed.clone().notified_owned()
        };
        change.await;
    }
}

async fn finish_read(
    pin: &Pin,
    plan: &ActionPlan,
    cursor: u64,
    read: impl Future<Output = RwResult<Value>>,
) -> RwResult<Value> {
    // A real checkbox read also verifies the new state. It needs a reply.
    if matches!(plan.operation, Operation::SetChecked(_)) && !plan.options.trial {
        return read.await;
    }
    tokio::pin!(read);
    tokio::select! {
        biased;
        result = &mut read => result,
        stalled = wait_for_evaluation_stall(pin, cursor) => {
            // The reply may have arrived between the two polls. Keep a ready blocker.
            futures_util::FutureExt::now_or_never(tokio::task::unconstrained(read))
                .unwrap_or_else(|| stalled.map(|()| json!({"done":true,"abandoned":true})))
        }
    }
}

async fn gesture(
    pin: &Pin,
    state: &mut InputState,
    plan: &ActionPlan,
    xy: [f64; 2],
    deadline: OperationDeadline,
) -> RwResult<Value> {
    // Moves and touch input can wait for a frame. Forced actions have no observer counter.
    let separate = pin.resolution.session_id != pin.page.session_id
        || plan.options.force
        || matches!(plan.operation, Operation::Hover | Operation::Tap);
    let (queued, ready) =
        if !separate && (plan.options.delay > 0.0 || plan.options.steps.unwrap_or(1) > 1) {
            // Intermediate moves and delays yield before the last event is queued.
            let (tx, rx) = oneshot::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
    let send = input(pin, state, plan, xy, deadline, queued);
    // A single-step batch enqueues every event before its first await. Poll it
    // first so the synchronous read follows the release on the same CDP session.
    let cursor = || pin.page.browser.client.event_cursor();
    let observed = if separate {
        send.await?;
        if plan.options.force
            && (!matches!(plan.operation, Operation::SetChecked(_)) || plan.options.trial)
        {
            return Ok(json!({"done":true}));
        }
        finish_read(pin, plan, cursor(), pin.observe(true, deadline)).await
    } else {
        let before_read = cursor();
        let read = async {
            if let Some(ready) = ready {
                let _ = ready.await;
            }
            pin.observe(false, deadline).await
        };
        tokio::pin!(send, read);
        let first = tokio::select! {
            biased;
            sent = &mut send => { sent?; finish_read(pin, plan, before_read, read).await },
            result = &mut read => { send.await?; result },
        };
        // The renderer can service the read while Chrome is still routing input.
        match first {
            Ok(value) if value["pending"] == true => {
                finish_read(pin, plan, before_read, pin.observe(true, deadline)).await
            }
            result => result,
        }
    };
    match observed {
        // The input was acknowledged, but navigation removed the observer.
        Err(e)
            if is_locator_wait_context_loss(&e)
                || (pin.resolution.session_id != pin.page.session_id
                    && matches!(e, RwError::TargetClosed(TargetClosedKind::Target))) =>
        {
            Ok(json!({"gone":true}))
        }
        result => result,
    }
}

pub(super) async fn perform(
    mut pin: Pin,
    mut state: tokio::sync::OwnedMutexGuard<InputState>,
    plan: Arc<ActionPlan>,
    xy: [f64; 2],
    deadline: OperationDeadline,
) -> RwResult<(Pin, Value, u64)> {
    let page = pin.page.clone();
    let original = state.modifiers;
    let platform = page.browser.keyboard_platform.get();
    let desired = plan.options.modifiers.as_ref().map_or(original, |keys| {
        keys.iter().fold(0, |mask, key| {
            mask | native_modifier_mask(key).unwrap_or(platform.primary_mask())
        })
    });
    let cursor = page.browser.client.event_cursor();
    let outcome = async {
        pin.check_documents()?;
        state.modifiers(&page, desired, deadline, false).await?;
        gesture(&pin, &mut state, &plan, xy, deadline).await
    }
    .await;
    let restored = state
        .modifiers(
            &page,
            original,
            OperationDeadline::new(RELEASE_CLEANUP_TIMEOUT),
            true,
        )
        .await;
    let result = outcome.map_err(|error| {
        if !is_cdp_session_loss(&error) && !matches!(error, RwError::Disconnected) {
            return error;
        }
        if let Err(timeout) = deadline.remaining() {
            return timeout;
        }
        let metadata = FailureMetadata {
            kind: Some(FailureKind::UnknownOutcome),
            phase: Some(FailurePhase::Dispatch),
            target_kind: Some(FailureTargetKind::Page),
            command_written: Some(CommandWritten::Indeterminate),
            retryable: Some(false),
        };
        RwError::ActionFailure(ActionFailureError::new(error, metadata))
    })?;
    restored?;
    if !result["blocked"].is_string() {
        if result["done"] != true && result["gone"] != true {
            return Err(RwError::Message("Lost pointer action confirmation".into()));
        }
        // A late non-final read can leave the observer armed. Drop queues a private release.
        pin.cleanup = result["abandoned"] == true;
    }
    Ok((pin, result, cursor))
}

pub(super) fn verify_checked(result: &Value, expected: bool) -> RwResult<()> {
    if result["invalid"] == true {
        return Err(RwError::Message(
            "Error: Not a checkbox or radio button".into(),
        ));
    }
    if result["detached"] == true || result["gone"] == true {
        return Err(RwError::Message(
            "Element is not attached to the DOM".into(),
        ));
    }
    if result["checked"].as_bool() != Some(expected) {
        return Err(RwError::Message(
            "Clicking the checkbox did not change its state".into(),
        ));
    }
    Ok(())
}
