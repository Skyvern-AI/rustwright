use super::delivery::{Delivery, Operation};
use super::*;
use std::sync::OnceLock;
use tokio::sync::Notify;

pub(super) enum UserCommand {
    Attach(Arc<UserSession>, Arc<Command>),
    Send(Arc<UserSession>, Arc<Command>),
    Detach(Arc<UserSession>, Arc<Command>, watch::Sender<()>),
}

impl UserCommand {
    pub(super) fn disconnected(self) {
        let call = match self {
            Self::Attach(_, call) | Self::Send(_, call) => call,
            Self::Detach(_, call, permit) => {
                drop(permit);
                call
            }
        };
        call.record(Err(closed()));
    }
}

type Deadline = Option<(Instant, u64)>;

#[derive(Default)]
pub(super) struct Command {
    method: String,
    operation: Option<Arc<Operation>>,
    deadline: Deadline,
    // Taking the result must leave the command recorded.
    outcome: Mutex<Option<Option<RwResult<Value>>>>,
    recorded: Notify,
}

impl Command {
    // Called under the transport gate. Only the ambiguous protocol error needs
    // more work before the public operation can be published.
    fn record(&self, mut result: RwResult<Value>) {
        let mut outcome = lock_unpoisoned(&self.outcome);
        if outcome.is_some() {
            return;
        }
        if let Some((_, ms)) = self.deadline.filter(|(limit, _)| Instant::now() >= *limit) {
            result = Err(RwError::Timeout(ms));
        }
        if !self.method.is_empty() {
            result = result.map_err(|e| match e {
                RwError::Disconnected => closed(),
                RwError::Message(ref text)
                    if text.contains("Session with given id not found")
                        || text == "Target closed" =>
                {
                    closed()
                }
                other => wrap_cdp_command_error(&self.method, other),
            });
        }
        let probe = matches!(&result, Err(RwError::Cdp { message, .. })
            if message.contains("Inspected target navigated or closed"));
        if let Some(op) = self.operation.as_ref().filter(|_| !probe) {
            op.publish_locked(result);
            result = Ok(Value::Null);
        }
        *outcome = Some(Some(result));
        self.recorded.notify_one();
    }

    async fn wait(&self, client: &CdpClient) -> RwResult<Value> {
        if let Some((at, ms)) = self.deadline {
            if tokio::time::timeout_at(at.into(), self.recorded.notified())
                .await
                .is_err()
            {
                let gate = client.retention_gate();
                let _guard = gate.lock_for_release();
                self.record(Err(RwError::Timeout(ms)));
            }
        } else {
            self.recorded.notified().await;
        }
        let mut outcome = self.outcome.lock().unwrap();
        let result = outcome.as_mut().expect("recorded command");
        result.take().expect("one waiter per command")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Detached,
    Disconnected,
    OwnerClosed,
}

impl End {
    fn word(self) -> &'static str {
        match self {
            Self::Detached => "detached",
            Self::Disconnected => "disconnected",
            Self::OwnerClosed => "owner_closed",
        }
    }
}

#[derive(Default)]
struct SessionState {
    open: Vec<Weak<Command>>,
    end: Option<End>,
    cleanup: Weak<AttachedSessionCleanup>,
}

#[derive(Default)]
pub(super) struct UserSession {
    id: OnceLock<String>,
    browser: Weak<BrowserInner>,
    page: Option<Weak<PageInner>>,
    target: Option<String>,
    detaching: Mutex<Option<watch::Receiver<()>>>,
    state: Mutex<SessionState>,
    pub(super) key: u64,
    delivery: Arc<Delivery>,
}

pub(super) struct Attachment {
    pub(super) session: Arc<UserSession>,
    guard: Option<AttachedSessionGuard>,
    // Neither owner may run its destructor under the retention gate.
    _page: Option<Arc<PageInner>>,
}

impl Attachment {
    pub(super) fn claim(mut self) -> RwResult<Arc<UserSession>> {
        let gate = self
            .guard
            .as_ref()
            .unwrap()
            .cleanup
            .browser
            .client
            .retention_gate();
        let _guard = gate.lock_for_release();
        if !self.session.live_owner() || self.session.end_reason().is_some() {
            return Err(closed());
        }
        self.session.state.lock().unwrap().cleanup = Weak::new();
        drop(_guard);
        self.guard.take().unwrap().disarm();
        Ok(self.session.clone())
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        if let Some(guard) = &self.guard {
            self.session.owner_closed(&guard.cleanup.browser.client);
        }
    }
}

#[derive(Default)]
pub(super) struct UserSessions {
    sessions: HashMap<String, Arc<UserSession>>,
    children: HashMap<String, String>,
    roots: Vec<Weak<UserSession>>,
    attaching: Vec<Weak<UserSession>>,
    detached_before_reply: HashMap<String, bool>,
    retired: HashSet<String>,
    engine: HashSet<String>,
    disconnected: bool,
}

fn closed() -> RwError {
    RwError::TargetClosed(TargetClosedKind::Target)
}

fn refused(error: &Value) -> bool {
    if error["code"] == -32601 {
        return true;
    }
    let message = error["message"].as_str().unwrap_or("").to_ascii_lowercase();
    let Some((_, reason)) = message.split_once("target.attachtobrowsertarget") else {
        return false;
    };
    let reason = reason.trim_start_matches(['\'', '"', ' ', ':']);
    let reason = reason.strip_prefix("is ").unwrap_or(reason);
    [
        "wasn't found",
        "not found",
        "not allowed",
        "not supported",
        "not permitted",
    ]
    .iter()
    .any(|part| reason.starts_with(part))
}

impl CdpRuntimeState {
    pub(super) fn finish_attachment(&mut self) {
        // The announcement alone cannot tell us which attach reply owns a detach.
        if !self.users.attaching.is_empty() {
            return;
        }
        #[cfg(any(feature = "python", test))]
        if self.history_readers.is_attaching() {
            return;
        }
        self.users.detached_before_reply.clear();
    }
}

impl UserSessions {
    pub(super) fn contains(&self, id: &str) -> bool {
        self.sessions.contains_key(id) || self.children.contains_key(id)
    }

    pub(super) fn starting(&mut self, session: &Arc<UserSession>) -> RwResult<()> {
        if !session.live_owner() {
            return Err(closed());
        }
        self.attaching.push(Arc::downgrade(session));
        Ok(())
    }

    // An announcement can arrive before the reply identifies the session owner.
    pub(super) fn quarantine(&mut self, id: &str) {
        if !self.engine.contains(id) && !self.contains(id) {
            self.retired.insert(id.to_owned());
            self.detached_before_reply.entry(id.to_owned()).or_default();
        }
    }

    pub(super) fn detached_while_attaching(&mut self, id: &str) -> bool {
        if let Some(detached) = self.detached_before_reply.get_mut(id) {
            *detached = true;
            return true;
        }
        false
    }

    #[cfg(any(feature = "python", test))]
    pub(super) fn claim_reader(&mut self, id: &str) -> bool {
        if self.detached_before_reply.remove(id) == Some(true)
            || self.contains(id)
            || self.engine.contains(id)
        {
            return false;
        }
        self.engine_attached(id);
        true
    }

    #[cfg(any(feature = "python", test))]
    pub(super) fn reader_detached(&mut self, id: &str) {
        self.engine.remove(id);
        self.retire(id);
    }

    pub(super) fn engine_attached(&mut self, id: &str) {
        self.detached_before_reply.remove(id);
        self.retired.remove(id);
        self.engine.insert(id.to_owned());
    }

    pub(super) fn reply(
        &mut self,
        command: UserCommand,
        mut result: RwResult<Value>,
        error: &Value,
        tracking: Option<&str>,
        engine_roots: &HashMap<String, String>,
    ) -> Option<AttachedSessionGuard> {
        let mut late = None;
        match command {
            UserCommand::Attach(session, call) => {
                self.attaching
                    .retain(|s| s.as_ptr() != Arc::as_ptr(&session));
                let cleanup = session.state.lock().unwrap().cleanup.upgrade();
                let remote = cleanup.as_ref().is_some_and(|c| !c.browser.owned);
                if result.is_err() && remote && session.target.is_none() && refused(error) {
                    if session.end_reason().is_none() && session.live_owner() {
                        self.roots.push(Arc::downgrade(&session));
                        result = Ok(Value::Null);
                    }
                } else if let Ok(value) = &result {
                    let id = value["sessionId"].as_str().unwrap_or("");
                    if self.detached_before_reply.remove(id) == Some(true) {
                        result = Err(closed());
                    } else if id.is_empty()
                        || Some(id) == tracking
                        || engine_roots.contains_key(id)
                        || self.engine.contains(id)
                        || self.sessions.contains_key(id)
                        || self.children.contains_key(id)
                    {
                        result = Err(RwError::Message(
                            "Invalid CDP sessionId in attach reply".into(),
                        ));
                    } else if let Some(cleanup) =
                        cleanup.filter(|_| session.end_reason().is_none() && session.live_owner())
                    {
                        cleanup.set_session(id.to_owned());
                        let _ = session.id.set(id.to_owned());
                        self.retired.remove(id);
                        self.sessions.insert(id.to_owned(), session);
                    } else {
                        self.retire(id);
                        if let Some(browser) = session.browser.upgrade() {
                            let cleanup = Arc::new(AttachedSessionCleanup::for_user(browser));
                            cleanup.set_session(id.to_owned());
                            late = Some(AttachedSessionGuard::new(cleanup));
                        }
                        result = Err(closed());
                    }
                }
                call.record(result);
            }
            UserCommand::Detach(session, call, permit) => {
                if result.is_ok() {
                    self.remove(&session, End::Detached);
                }
                // A retry can start as soon as the caller sees a refusal.
                drop(permit);
                call.record(result);
            }
            UserCommand::Send(_, call) => call.record(result),
        }
        late
    }

    fn retire(&mut self, id: &str) {
        self.retired.insert(id.to_owned());
        self.children.remove(id);
        loop {
            let before = self.children.len();
            self.children.retain(|child, parent| {
                if self.retired.contains(parent) {
                    self.retired.insert(child.clone());
                    return false;
                }
                true
            });
            if self.children.len() == before {
                break;
            }
        }
    }

    fn remove(&mut self, session: &Arc<UserSession>, end: End) {
        if let Some(id) = session.id() {
            if self
                .sessions
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, session))
            {
                self.sessions.remove(id);
                self.retire(id);
            }
        } else {
            self.roots.retain(|s| s.as_ptr() != Arc::as_ptr(session));
        }
        session.end(end);
    }

    pub(super) fn owner_closed(&mut self, page: &PageInner) {
        let owned = self
            .sessions
            .values()
            .cloned()
            .chain(self.attaching.iter().filter_map(Weak::upgrade))
            .filter(|s| {
                s.page
                    .as_ref()
                    .is_some_and(|p| std::ptr::eq(p.as_ptr(), page))
            })
            .collect::<Vec<_>>();
        for session in owned {
            self.remove(&session, End::OwnerClosed);
        }
    }

    pub(super) fn disconnect(&mut self) {
        for session in self.sessions.values() {
            session.end(End::Disconnected);
        }
        for session in self.roots.iter().filter_map(Weak::upgrade) {
            session.end(End::Disconnected);
        }
        for session in self.attaching.iter().filter_map(Weak::upgrade) {
            session.end(End::Disconnected);
        }
        *self = Self {
            disconnected: true,
            ..Self::default()
        };
    }

    pub(super) fn route(&mut self, event: &mut Value) -> bool {
        if self.disconnected {
            return true;
        }
        let Some(id) = event["sessionId"].as_str() else {
            if let Some(child) = event["params"]["sessionId"].as_str() {
                let method = event["method"].as_str();
                if method == Some("Target.attachedToTarget") {
                    let info = &event["params"]["targetInfo"];
                    let target = info["targetId"].as_str();
                    if self.contains(child) {
                        return true;
                    }
                    let explicit = event["params"]["waitingForDebugger"] != true
                        && self.attaching.iter().filter_map(Weak::upgrade).any(|s| {
                            match s.target.as_deref() {
                                Some(id) => Some(id) == target,
                                None => info["type"] == "browser",
                            }
                        });
                    if explicit {
                        self.quarantine(child);
                        return true;
                    }
                    self.engine_attached(child);
                } else if method == Some("Target.detachedFromTarget") {
                    if let Some(session) = self.sessions.get(child).cloned() {
                        self.remove(&session, End::Detached);
                        return true;
                    }
                    if self.children.contains_key(child) {
                        self.retire(child);
                        return true;
                    }
                    if self.detached_while_attaching(child) || self.retired.contains(child) {
                        return true;
                    }
                    self.engine.remove(child);
                }
            }
            for session in self.roots.iter().filter_map(Weak::upgrade) {
                session.event(|| event.clone());
            }
            return false;
        };
        if !self.sessions.contains_key(id) && !self.children.contains_key(id) {
            if !self.retired.contains(id) {
                return false;
            }
            if event["method"] == "Target.attachedToTarget" {
                if let Some(child) = event["params"]["sessionId"].as_str() {
                    if !self.engine.contains(child) && !self.contains(child) {
                        self.retired.insert(child.to_owned());
                    }
                }
            }
            return true;
        }
        match (
            event["method"].as_str(),
            event["params"]["sessionId"].as_str(),
        ) {
            (Some("Target.attachedToTarget"), Some(child))
                if !self.engine.contains(child) && !self.sessions.contains_key(child) =>
            {
                self.children.insert(child.to_owned(), id.to_owned());
                self.retired.remove(child);
            }
            (Some("Target.detachedFromTarget"), Some(child))
                if self.children.get(child).is_some_and(|parent| parent == id) =>
            {
                self.retire(child)
            }
            _ => {}
        }
        if let Some(session) = self.sessions.get(id) {
            session.event(|| event.take());
        }
        true
    }
}

impl UserSession {
    pub(super) fn id(&self) -> Option<&str> {
        self.id.get().map(String::as_str)
    }

    fn live_owner(&self) -> bool {
        self.browser
            .upgrade()
            .is_some_and(|b| !b.lifecycle.is_closing_or_closed() && b.client.is_connected())
            && self.page.as_ref().is_none_or(|p| {
                p.upgrade()
                    .is_some_and(|p| !p.has_ended() && !p.lifecycle.is_closing_or_closed())
            })
    }

    fn event(&self, take: impl FnOnce() -> Value) {
        self.delivery.event(self.key, || {
            let mut event = take();
            if let Some(object) = event.as_object_mut() {
                object.retain(|k, _| k == "method" || k == "params");
                object.entry("params").or_insert(Value::Null);
            }
            event
        });
    }

    fn end(&self, reason: End) {
        let mut state = lock_unpoisoned(&self.state);
        if state.end.is_some() {
            return;
        }
        state.end = Some(reason);
        let pending = std::mem::take(&mut state.cleanup);
        if reason != End::OwnerClosed {
            if let Some(cleanup) = pending.upgrade() {
                cleanup.disarm();
            }
        }
        self.delivery.end(self.key, reason.word());
        for call in state.open.drain(..).filter_map(|c| c.upgrade()) {
            call.record(Err(closed()));
        }
    }

    pub(super) fn owner_closed(self: &Arc<Self>, client: &CdpClient) {
        // Serialize local shutdown with transport dispatch, including reply delivery.
        let gate = client.retention_gate();
        let _guard = gate.lock_for_release();
        lock_unpoisoned(&client.runtime_state)
            .users
            .remove(self, End::OwnerClosed);
    }

    pub(super) async fn attach(
        browser: &Arc<BrowserInner>,
        target: Option<String>,
        page: Option<Arc<PageInner>>,
    ) -> RwResult<Attachment> {
        browser.ensure_open()?;
        let cleanup = Arc::new(AttachedSessionCleanup::for_user(browser.clone()));
        let session = Arc::new(Self {
            delivery: browser.client.delivery.clone(),
            key: browser.client.delivery.object(),
            browser: Arc::downgrade(browser),
            page: page.as_ref().map(Arc::downgrade),
            target: target.clone(),
            state: Mutex::new(SessionState {
                cleanup: Arc::downgrade(&cleanup),
                ..SessionState::default()
            }),
            ..Self::default()
        });
        let attachment = Attachment {
            session: session.clone(),
            guard: Some(AttachedSessionGuard::new(cleanup)),
            _page: page,
        };
        let (method, params) = match target {
            Some(id) => (
                "Target.attachToTarget",
                json!({"targetId": id, "flatten": true}),
            ),
            None => ("Target.attachToBrowserTarget", json!({})),
        };
        let call = session.begin(Command::default())?;
        let command = UserCommand::Attach(session, call.clone());
        let _queued = browser
            .client
            .enqueue_user(method, params, None, Some(command))?;
        call.wait(&browser.client)
            .await
            .map_err(|e| wrap_cdp_command_error(method, e))?;
        Ok(attachment)
    }

    pub(super) fn end_reason(&self) -> Option<&'static str> {
        self.state.lock().unwrap().end.map(End::word)
    }

    fn begin(&self, command: Command) -> RwResult<Arc<Command>> {
        let mut state = self.state.lock().unwrap();
        if state.end.is_some() {
            return Err(closed());
        }
        let call = Arc::new(command);
        state.open.retain(|c| c.strong_count() > 0);
        state.open.push(Arc::downgrade(&call));
        Ok(call)
    }

    pub(super) fn deadline(timeout: f64) -> Deadline {
        (timeout > 0.0).then(|| {
            let ms = if (1.0..=2147483647.0).contains(&timeout) {
                timeout
            } else {
                1.0
            };
            (
                Instant::now() + Duration::from_secs_f64(ms / 1000.0),
                timeout.ceil() as u64,
            )
        })
    }

    pub(super) async fn send(
        self: &Arc<Self>,
        client: &CdpClient,
        method: &str,
        params: Value,
        deadline: Deadline,
        operation: Option<Arc<Operation>>,
    ) -> RwResult<Value> {
        if method.starts_with("Rustwright.") {
            return Err(RwError::InvalidInput(
                "Reserved remote control method".into(),
            ));
        }
        let call = self.begin(Command {
            method: method.to_owned(),
            operation,
            deadline,
            ..Command::default()
        })?;
        let command = UserCommand::Send(self.clone(), call.clone());
        let _queued = client
            .enqueue_user(method, params, self.id(), Some(command))
            .map_err(|_| closed())?;
        let result = call.wait(client).await;
        if let Err(RwError::Cdp { message, .. }) = &result {
            if message.contains("Inspected target navigated or closed") {
                if self.end_reason().is_some() {
                    return Err(closed());
                }
                let probe = client
                    .send(
                        "Target.getTargetInfo",
                        json!({}),
                        self.id(),
                        Duration::from_secs(1),
                    )
                    .await;
                if probe
                    .as_ref()
                    .is_err_and(|error| is_cdp_session_loss(error))
                {
                    return Err(closed());
                }
            }
        }
        result
    }

    pub(super) async fn detach(
        self: &Arc<Self>,
        client: &CdpClient,
        operation: Option<Arc<Operation>>,
    ) -> RwResult<()> {
        // Each attempt owns the only sender. Early return or cancellation
        // closes it too, without a waiter acquiring the next attempt's turn.
        let (permit, receiver) = watch::channel(());
        let previous = {
            let mut active = self.detaching.lock().unwrap();
            match active.as_ref() {
                Some(rx) if rx.has_changed().is_ok() => Some(rx.clone()),
                _ => {
                    *active = Some(receiver);
                    None
                }
            }
        };
        if let Some(mut previous) = previous {
            let _ = previous.changed().await;
            return Err(closed());
        }
        if self.end_reason().is_some() {
            return Err(closed());
        }
        if let Some(id) = self.id() {
            let _ = self
                .send(
                    client,
                    "Runtime.runIfWaitingForDebugger",
                    json!({}),
                    None,
                    None,
                )
                .await;
            if self.end_reason().is_some() {
                return Err(closed());
            }
            let ack = Arc::new(Command {
                method: "Target.detachFromTarget".into(),
                operation,
                ..Command::default()
            });
            let _queued = client.enqueue_user(
                "Target.detachFromTarget",
                json!({"sessionId": id}),
                None,
                Some(UserCommand::Detach(self.clone(), ack.clone(), permit)),
            )?;
            ack.wait(client).await?;
        } else {
            let gate = client.retention_gate();
            let _guard = gate.lock_for_release();
            client
                .runtime_state
                .lock()
                .unwrap()
                .users
                .remove(self, End::Detached);
            drop(permit);
            if let Some(op) = operation {
                op.publish_locked(Ok(Value::Null));
            }
        }
        Ok(())
    }
}
