use super::*;

const CLEANUP: Duration = Duration::from_secs(1);
const PROBE: Duration = Duration::from_millis(100);

// Only CDP holds the returned function. The timer also disarms a listener if its
// installation reply is lost or the renderer resumes after the action timed out.
const WATCH: &str = r#"(() => {
    let start, turn;
    const drag = event => { start = event; };
    function move() {
        addEventListener('dragstart', drag, {capture:true, once:true});
        turn = new Promise(resolve => setTimeout(resolve, 0));
    }
    function clear() {
        removeEventListener('mousemove', move, true);
        removeEventListener('dragstart', drag, true);
    }
    const timer = setTimeout(clear, 5000);
    addEventListener('mousemove', move, {capture:true, once:true});
    return async () => {
        await turn;
        clearTimeout(timer);
        clear();
        return !!start && !start.defaultPrevented;
    };
})()"#;

fn existing_worlds(client: &CdpClient, session: &str) -> Vec<World> {
    let mut worlds = client
        .worlds()
        .lock()
        .unwrap()
        .by_frame
        .iter()
        .filter(|((_, _, kind), _)| *kind == WorldKind::Utility)
        .map(|(_, world)| world.clone())
        .collect::<Vec<_>>();
    let log = client.event_log.lock().unwrap();
    worlds.retain(|world| {
        world.session_id == session
            || log
                .documents
                .network_owner(&world.session_id)
                .is_some_and(|owner| &*owner.page == session)
    });
    worlds
}

async fn watch<'a>(
    client: &'a CdpClient,
    world: &'a World,
    timeout: Duration,
) -> Option<TemporaryObjects<'a>> {
    let context = world.context_id()?;
    let session = &world.session_id;
    let mut temp = TemporaryObjects::new(client, session);
    let reply = client
        .send(
            "Runtime.evaluate",
            json!({"contextId":context,"expression":WATCH,"objectGroup":temp.group()}),
            Some(session),
            timeout,
        )
        .await
        .ok()?;
    temp.one_off = Some(reply["result"]["objectId"].as_str()?.to_owned());
    Some(temp)
}

async fn finish(mut listener: TemporaryObjects<'_>, timeout: Duration) -> bool {
    let params = json!({"objectId":listener.one_off.take(),"functionDeclaration":"function(){return this()}","awaitPromise":true,"returnByValue":true});
    listener
        .client
        .send(
            "Runtime.callFunctionOn",
            params,
            Some(listener.session),
            timeout,
        )
        .await
        .is_ok_and(|r| r["result"]["value"] == true)
}

impl InputState {
    async fn send_drag(
        &self,
        client: &CdpClient,
        session: &str,
        kind: &str,
        timeout: Duration,
    ) -> RwResult<()> {
        let data = if kind == "dragCancel" {
            json!({"items":[],"dragOperationsMask":65535})
        } else {
            self.drag.clone().ok_or(RwError::LocatorMissing)?
        };
        client
            .send(
                "Input.dispatchDragEvent",
                json!({"type":kind,"x":self.x,"y":self.y,"modifiers":self.modifiers,"data":data}),
                Some(session),
                timeout,
            )
            .await?;
        Ok(())
    }

    pub(super) async fn cancel_drag(
        &mut self,
        client: &CdpClient,
        session: &str,
        timeout: Duration,
    ) -> RwResult<bool> {
        if self.drag.is_none() {
            return Ok(false);
        }
        let result = self.send_drag(client, session, "dragCancel", timeout).await;
        self.drag = None;
        result.map(|()| true)
    }

    pub(crate) async fn abort_drag(&mut self, client: &CdpClient, session: &str) {
        let _ = self.cancel_drag(client, session, CLEANUP).await;
        self.finish_drag(self.x, self.y);
        let event = mouse_event_payload(
            "mouseReleased",
            self.x,
            self.y,
            "left",
            self.buttons,
            1,
            self.modifiers,
        );
        let _ = client
            .send("Input.dispatchMouseEvent", event, Some(session), CLEANUP)
            .await;
    }

    pub(crate) async fn drop_drag(
        &mut self,
        client: &CdpClient,
        session: &str,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        let result = match deadline.remaining() {
            Ok(timeout) => self.send_drag(client, session, "drop", timeout).await,
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.abort_drag(client, session).await;
        } else {
            self.drag = None;
            self.finish_drag(self.x, self.y);
        }
        result
    }

    pub(crate) async fn move_step(
        &mut self,
        client: &CdpClient,
        session: &str,
        modifiers: i64,
        deadline: OperationDeadline,
    ) -> RwResult<()> {
        if self.drag.is_some() {
            return self
                .send_drag(client, session, "dragOver", deadline.remaining()?)
                .await;
        }
        let button = self.last_button.unwrap_or("none");
        let payload = mouse_event_payload(
            "mouseMoved",
            self.x,
            self.y,
            button,
            self.buttons,
            0,
            modifiers,
        );
        if button != "left" {
            client
                .send(
                    "Input.dispatchMouseEvent",
                    payload,
                    Some(session),
                    deadline.remaining()?,
                )
                .await?;
            return Ok(());
        }
        let worlds = existing_worlds(client, session);
        let timeout = deadline.remaining_capped(PROBE)?;
        let listeners =
            futures_util::future::join_all(worlds.iter().map(|w| watch(client, w, timeout))).await;
        let mut events = client.subscribe();
        let moved = async {
            client
                .send(
                    "Input.setInterceptDrags",
                    json!({"enabled":true}),
                    Some(session),
                    deadline.remaining()?,
                )
                .await?;
            client
                .send(
                    "Input.dispatchMouseEvent",
                    payload,
                    Some(session),
                    deadline.remaining()?,
                )
                .await
        }
        .await;
        let timeout = deadline.remaining_capped(PROBE).unwrap_or(PROBE);
        let observed = futures_util::future::join_all(
            listeners.into_iter().flatten().map(|l| finish(l, timeout)),
        )
        .await;
        let disabled = client
            .send(
                "Input.setInterceptDrags",
                json!({"enabled":false}),
                Some(session),
                CLEANUP,
            )
            .await;
        // A fast interception may already be in the queue, even if no utility
        // context was available or a child frame disappeared during the move.
        while let Ok(event) = events.try_recv() {
            if event["method"] == "Input.dragIntercepted" && event["sessionId"] == session {
                self.drag = event.pointer("/params/data").cloned();
                break;
            }
        }
        moved?;
        disabled?;
        if self.drag.is_none() && observed.contains(&true) {
            self.drag = Some(wait_for_drag_intercepted(&mut events, session, deadline).await?);
        }
        if self.drag.is_some() {
            self.send_drag(client, session, "dragEnter", deadline.remaining()?)
                .await?;
        }
        Ok(())
    }
}

// CDP mouse input uses the main viewport. A local frame already shares
// its target's coordinates, so only out-of-process owners contribute here.
pub(crate) fn page_point([x, y]: [f64; 2], [dx, dy]: [f64; 2]) -> [f64; 2] {
    [x + dx, y + dy]
}

pub(crate) fn plan(
    compiled: Arc<Compiled>,
    strict: bool,
    position: &Value,
    force: bool,
    timeout: Duration,
) -> RwResult<actions::ActionPlan> {
    let target = actions::ActionTarget {
        compiled,
        strict,
        handle: None,
    };
    let options = actions::Options {
        position: position.is_object().then(|| position.clone()),
        force,
        ..Default::default()
    };
    actions::ActionPlan::new(target, "hover", options, timeout)
}

pub(crate) async fn run(
    page: Arc<PageInner>,
    source: Arc<Compiled>,
    target: Arc<Compiled>,
    strict: bool,
    options: Value,
    timeout: Duration,
    cancel: Option<CancelToken>,
) -> RwResult<()> {
    let deadline = OperationDeadline::new(timeout);
    let force = options["force"] == true;
    let trial = options["trial"] == true;
    let steps = options["steps"]
        .as_i64()
        .unwrap_or(1)
        .clamp(0, u32::MAX.into()) as u32;
    let source = plan(source, strict, &options["position"], force, timeout)?;
    let (pin, start, lock) = actions::prepare_point(&page, source, false, cancel.clone()).await?;
    let mut input = lock.ok_or(RwError::LocatorMissing)?;
    input.reconcile(&page, deadline).await?;
    pin.check_documents()?;
    drop(pin);
    let _guard = cancel
        .as_ref()
        .filter(|_| !trial)
        .map(CancelToken::begin_physical_action)
        .transpose()?;
    let trial_cancel = if trial { cancel.clone() } else { None };
    let task = tokio::spawn(async move {
        let client = &page.browser.client;
        let session = &page.session_id;
        let result = async {
            if !trial {
                input.begin_drag(client, session, start, deadline).await?;
            }
            let target = plan(
                target,
                strict,
                &options["targetPosition"],
                force,
                deadline.remaining()?,
            )?;
            let (pin, end, _) = actions::prepare_point(&page, target, true, trial_cancel).await?;
            pin.check_documents()?;
            drop(pin);
            if trial {
                return Ok(());
            }
            let modifiers = input.modifiers;
            input
                .move_to(client, session, end, steps, modifiers, deadline)
                .await?;
            input
                .mouse_event(
                    client,
                    session,
                    json!({"type":"mouseReleased","button":"left","clickCount":1}),
                    deadline,
                )
                .await
        }
        .await;
        if result.is_err() && !trial && input.buttons & 1 != 0 {
            input.abort_drag(client, session).await;
        }
        result
    });
    task.await.map_err(|e| RwError::Message(e.to_string()))?
}
