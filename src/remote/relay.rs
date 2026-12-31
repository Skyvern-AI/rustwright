// The router owns the physical browser session. Only its reader can admit
// descendants. All channel writes under the router lock are nonblocking.
use super::*;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_tungstenite::WebSocketStream;

const OVERFLOW: &str = "Remote client queue limit exceeded";
const LOST: &str = "Browser connection closed";
const DENIED: &str = "Session or target does not belong to this connection";
const HOLD: u64 = 1;

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub packets: usize,
    pub bytes: usize,
    pub streams: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            packets: 256,
            bytes: 8 * 1024 * 1024,
            streams: 16,
        }
    }
}

type Key = u64;
type Call = (String, u64);

struct Pending {
    method: String,
    context: Option<String>,
    _charge: OwnedSemaphorePermit,
}

struct Session {
    owner: Key,
    parent: String,
    browser: bool,
    // Held pages are children of the physical connection in Chrome.
    held: bool,
}

struct Packet {
    text: String,
    _charge: OwnedSemaphorePermit,
}

struct Client {
    root: String,
    ready: Option<oneshot::Sender<()>>,
    pending: HashMap<Call, Pending>,
    detached_during_attach: HashSet<String>,
    contexts: HashSet<String>,
    targets: HashMap<String, String>,
    control: mpsc::Sender<Packet>,
    data: mpsc::Sender<Packet>,
    closed: watch::Sender<Option<&'static str>>,
    budget: Arc<Semaphore>,
}

impl Client {
    fn charge(&self, bytes: usize) -> Option<OwnedSemaphorePermit> {
        self.budget
            .clone()
            .try_acquire_many_owned(bytes.try_into().ok()?)
            .ok()
    }

    fn owns(&self, info: &Value) -> bool {
        info["browserContextId"]
            .as_str()
            .is_some_and(|id| self.contexts.contains(id))
    }

    fn remember(&mut self, info: &Value) {
        if let (Some(id), Some(ctx)) =
            (info["targetId"].as_str(), info["browserContextId"].as_str())
        {
            self.targets.insert(id.into(), ctx.into());
        }
    }

    fn queue(&self, packet: Value, control: bool) -> bool {
        let text = packet.to_string();
        let Some(charge) = self.charge(text.len()) else {
            return false;
        };
        let tx = if control { &self.control } else { &self.data };
        tx.try_send(Packet {
            text,
            _charge: charge,
        })
        .is_ok()
    }
}

struct Router {
    limits: Limits,
    chrome: Option<mpsc::Sender<Packet>>,
    upstream: Arc<Semaphore>,
    holding: bool,
    next: u64,
    clients: HashMap<Key, Client>,
    sessions: HashMap<String, Session>,
    detaches: HashMap<u64, (Key, Call)>,
}

#[derive(Clone)]
pub(crate) struct Relay(Arc<Mutex<Router>>);

pub(crate) struct Driver {
    relay: Relay,
    outbound: mpsc::Receiver<Packet>,
}

pub(crate) struct Peer {
    relay: Relay,
    key: Key,
    control: mpsc::Receiver<Packet>,
    data: mpsc::Receiver<Packet>,
    closed: watch::Receiver<Option<&'static str>>,
    streams: Arc<Semaphore>,
    max_bytes: usize,
    writing: Option<OwnedSemaphorePermit>,
}

impl Relay {
    pub(crate) fn new(limits: Limits) -> (Self, Driver) {
        let (chrome, outbound) = mpsc::channel(4096);
        let mut router = Router {
            limits,
            chrome: Some(chrome),
            upstream: Arc::new(Semaphore::new(64 * 1024 * 1024)),
            holding: false,
            next: HOLD,
            clients: HashMap::new(),
            sessions: HashMap::new(),
            detaches: HashMap::new(),
        };
        // Multiple debugger holds race on some Chromium versions and
        // deadlock on others. Virtualize root auto-attach for every peer.
        router.send(json!({"id": HOLD, "method":"Target.setAutoAttach", "params":{
            "autoAttach":true, "flatten":true, "waitForDebuggerOnStart":true,
            "filter":[{"type":"page"},{"type":"service_worker"},{"type":"shared_worker"},{"exclude":true}]
        }}));
        let relay = Self(Arc::new(Mutex::new(router)));
        (relay.clone(), Driver { relay, outbound })
    }

    pub(crate) async fn open(&self) -> RwResult<Peer> {
        let (ready, wait) = oneshot::channel();
        let peer = {
            let mut router = self.0.lock().unwrap();
            if router.chrome.is_none() {
                return Err(RwError::Disconnected);
            }
            let limits = router.limits;
            let (data, receive) = mpsc::channel(limits.packets.max(1));
            let (control, priority) = mpsc::channel(16);
            let (closed, watch) = watch::channel(None);
            let key = router.id();
            router.clients.insert(
                key,
                Client {
                    root: String::new(),
                    ready: Some(ready),
                    pending: HashMap::new(),
                    detached_during_attach: HashSet::new(),
                    targets: HashMap::new(),
                    contexts: HashSet::new(),
                    data,
                    control,
                    closed,
                    budget: Arc::new(Semaphore::new(limits.bytes)),
                },
            );
            router.send(json!({"id":key,"method":"Target.attachToBrowserTarget","params":{}}));
            Peer {
                relay: self.clone(),
                key,
                control: priority,
                data: receive,
                closed: watch,
                streams: Arc::new(Semaphore::new(limits.streams)),
                max_bytes: limits.bytes,
                writing: None,
            }
        };
        wait.await.map_err(|_| RwError::Disconnected)?;
        Ok(peer)
    }

    pub(crate) fn shutdown(&self) {
        self.0.lock().unwrap().shutdown();
    }

    fn ingest(&self, packet: Value) {
        self.0.lock().unwrap().ingest(packet);
    }
}

impl Peer {
    pub(crate) fn send(&self, text: &str) -> RwResult<()> {
        if text.len() > self.max_bytes {
            self.close(OVERFLOW);
            return Err(RwError::Disconnected);
        }
        let mut packet: Value = serde_json::from_str(text)
            .map_err(|_| RwError::InvalidInput("Malformed message".into()))?;
        let method = packet["method"]
            .as_str()
            .ok_or_else(|| RwError::InvalidInput("Missing method".into()))?
            .to_owned();
        if method.starts_with("Rustwright.") {
            if text.len() > CONTROL_LIMIT
                || packet.get("sessionId").is_some()
                || packet.get("id").is_some_and(|id| !id.is_string())
            {
                return Err(RwError::InvalidInput("Invalid control envelope".into()));
            }
            if method == "Rustwright.disconnect" {
                self.close("Client disconnected");
            } else {
                self.control(
                    json!({"id":packet["id"],"error":{"message":"Unsupported control method"}}),
                );
            }
            return Ok(());
        }
        let id = packet["id"]
            .as_u64()
            .ok_or_else(|| RwError::InvalidInput("Invalid CDP id".into()))?;
        if packet.get("sessionId").is_some_and(|s| !s.is_string())
            || packet.get("params").is_some_and(|p| !p.is_object())
        {
            return Err(RwError::InvalidInput("Invalid CDP envelope".into()));
        }
        if packet.get("params").is_none() {
            packet["params"] = json!({});
        }
        self.relay
            .0
            .lock()
            .unwrap()
            .command(self.key, packet, id, method, text.len())
    }

    pub(crate) fn control(&self, packet: Value) {
        self.relay.0.lock().unwrap().deliver(self.key, packet, true);
    }

    pub(crate) fn stream(&self) -> Option<OwnedSemaphorePermit> {
        self.streams.clone().try_acquire_owned().ok()
    }

    pub(crate) fn closed(&self) -> watch::Receiver<Option<&'static str>> {
        self.closed.clone()
    }

    pub(crate) fn close(&self, reason: &'static str) {
        self.relay.0.lock().unwrap().remove(self.key, reason, true);
    }

    pub(crate) async fn recv(&mut self) -> Result<String, &'static str> {
        // The writer has finished the last packet when it asks for the next.
        self.writing = None;
        if let Some(reason) = *self.closed.borrow() {
            return Err(reason);
        }
        let packet = tokio::select! {
            biased;
            _ = self.closed.changed() => None,
            control = self.control.recv() => control,
            data = self.data.recv() => data,
        };
        let packet = packet.ok_or_else(|| (*self.closed.borrow()).unwrap_or(LOST))?;
        self.writing = Some(packet._charge);
        Ok(packet.text)
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.close("Client disconnected");
    }
}

impl Router {
    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn send(&mut self, packet: Value) {
        if !self.enqueue(packet, true) {
            self.shutdown();
        }
    }

    fn enqueue(&self, packet: Value, internal: bool) -> bool {
        let Some(tx) = &self.chrome else { return false };
        let text = packet.to_string();
        // Keep room for physical detach and disposal after an admission failure.
        if !internal
            && (tx.capacity() <= 256 || self.upstream.available_permits() < text.len() + 65536)
        {
            return false;
        }
        let Ok(charge) = self
            .upstream
            .clone()
            .try_acquire_many_owned(text.len() as u32)
        else {
            return false;
        };
        tx.try_send(Packet {
            text,
            _charge: charge,
        })
        .is_ok()
    }

    fn internal(&mut self, method: &str, params: Value) {
        let id = self.id();
        self.send(json!({"id":id, "method":method, "params":params}));
    }

    fn detach(&mut self, session: &str) {
        self.internal("Target.detachFromTarget", json!({"sessionId":session}));
    }

    fn shutdown(&mut self) {
        self.chrome = None;
        self.sessions.clear();
        self.detaches.clear();
        for (_, client) in self.clients.drain() {
            client.closed.send_replace(Some(LOST));
        }
    }

    fn remove(&mut self, key: Key, reason: &'static str, detach: bool) {
        let Some(client) = self.clients.remove(&key) else {
            return;
        };
        client.closed.send_replace(Some(reason));
        self.detaches.retain(|_, (owner, _)| *owner != key);
        let mut held = Vec::new();
        self.sessions.retain(|id, session| {
            if session.owner == key && session.held {
                held.push(id.clone());
            }
            session.owner != key
        });
        if detach && !client.root.is_empty() {
            self.detach(&client.root);
        }
        for id in held {
            self.detach(&id);
        }
    }

    fn deliver(&mut self, key: Key, mut packet: Value, control: bool) {
        let Some(client) = self.clients.get(&key) else {
            return;
        };
        if packet["sessionId"].as_str() == Some(client.root.as_str()) {
            packet.as_object_mut().unwrap().remove("sessionId");
        }
        if !client.queue(packet, control) {
            self.remove(key, OVERFLOW, true);
        }
    }

    fn error(&mut self, key: Key, session: &str, id: u64, reason: &'static str) {
        self.deliver(
            key,
            json!({"id":id,"sessionId":session,"error":{"code":-32000,"message":reason}}),
            false,
        );
    }

    fn command(
        &mut self,
        key: Key,
        mut packet: Value,
        id: u64,
        method: String,
        size: usize,
    ) -> RwResult<()> {
        let client = self.clients.get_mut(&key).ok_or(RwError::Disconnected)?;
        let session = packet["sessionId"]
            .as_str()
            .unwrap_or(&client.root)
            .to_owned();
        let route = self.sessions.get(&session).filter(|s| s.owner == key);
        let params = &packet["params"];
        let context = params["browserContextId"].as_str().map(str::to_owned);
        let target = params["targetId"].as_str();
        let child = params["sessionId"].as_str();
        let browser = route.is_some_and(|r| r.browser);
        let denied = route.is_none()
            || context
                .as_ref()
                .is_some_and(|ctx| !client.contexts.contains(ctx))
            || target.is_some_and(|id| !client.targets.contains_key(id))
            || child.is_some_and(|id| {
                !self
                    .sessions
                    .get(id)
                    .is_some_and(|s| s.owner == key && id != client.root)
            })
            || matches!(
                method.as_str(),
                "Browser.close"
                    | "Browser.crash"
                    | "Target.sendMessageToTarget"
                    | "Target.autoAttachRelated"
                    | "Target.exposeDevToolsProtocol"
            )
            || matches!(
                method.as_str(),
                "Target.createTarget" | "Target.disposeBrowserContext"
            ) && context.is_none()
            || method == "Target.detachFromTarget" && child.is_none()
            || method == "Target.attachToTarget" && (target.is_none() || params["flatten"] != true)
            || method == "Target.createBrowserContext" && session != client.root
            || method == "Target.setAutoAttach" && browser && session != client.root;
        if denied {
            self.error(key, &session, id, DENIED);
            return Ok(());
        }
        let call = (session.clone(), id);
        if client.pending.contains_key(&call) {
            self.remove(key, "Duplicate pending command id", true);
            return Err(RwError::Disconnected);
        }
        if method == "Target.setAutoAttach" && browser {
            self.deliver(key, json!({"id":id, "result":{}}), false);
            return Ok(());
        }
        let detach_held =
            method == "Target.detachFromTarget" && child.is_some_and(|id| self.sessions[id].held);
        let Some(charge) = client
            .charge(size)
            .filter(|_| client.pending.len() < self.limits.packets)
        else {
            self.remove(key, OVERFLOW, true);
            return Err(RwError::Disconnected);
        };
        if method == "Target.createBrowserContext" {
            packet["params"]["disposeOnDetach"] = json!(true);
        } else if method == "Target.setAutoAttach" && packet["params"]["autoAttach"] == true {
            // A page may hold its workers and frames, never another page.
            let filter = &mut packet["params"]["filter"];
            if filter.is_null() {
                *filter =
                    json!([{"type":"browser","exclude":true},{"type":"tab","exclude":true},{}]);
            }
            if let Some(entries) = filter.as_array_mut() {
                entries.insert(0, json!({"type":"page","exclude":true}));
            }
        }
        client.pending.insert(
            call,
            Pending {
                method,
                context,
                _charge: charge,
            },
        );
        if detach_held {
            // Chrome expects the physical parent for a held page. Its detach
            // event can precede the reply. Keep the caller's id until then.
            let physical = self.id();
            self.detaches.insert(physical, (key, (session, id)));
            packet.as_object_mut().unwrap().remove("sessionId");
            packet["id"] = json!(physical);
        } else {
            packet["sessionId"] = json!(session);
        }
        if !self.enqueue(packet, false) {
            self.remove(key, OVERFLOW, true);
            return Err(RwError::Disconnected);
        }
        Ok(())
    }

    fn physical_reply(&mut self, id: u64, mut packet: Value) {
        if let Some((key, call)) = self.detaches.remove(&id) {
            packet["id"] = json!(call.1);
            packet["sessionId"] = json!(call.0);
            self.reply(key, call, packet);
            return;
        }
        if id == HOLD {
            if packet.get("error").is_some() {
                self.shutdown();
                return;
            }
            self.holding = true;
            for client in self.clients.values_mut().filter(|c| !c.root.is_empty()) {
                if let Some(ready) = client.ready.take() {
                    let _ = ready.send(());
                }
            }
            return;
        }
        let Some(root) = packet["result"]["sessionId"].as_str() else {
            self.remove(id, "Could not attach browser root", false);
            return;
        };
        let Some(client) = self.clients.get_mut(&id) else {
            // Admission was cancelled during attach.
            self.detach(root);
            return;
        };
        client.root = root.into();
        self.sessions.insert(
            root.into(),
            Session {
                owner: id,
                parent: String::new(),
                browser: true,
                held: false,
            },
        );
        if self.holding {
            if let Some(ready) = client.ready.take() {
                let _ = ready.send(());
            }
        }
    }

    fn reply(&mut self, key: Key, call: Call, mut packet: Value) {
        let Some(client) = self.clients.get_mut(&key) else {
            return;
        };
        let Some(pending) = client.pending.remove(&call) else {
            return;
        };
        if let Some(result) = packet.get_mut("result").filter(|r| r.is_object()) {
            match pending.method.as_str() {
                "Target.createBrowserContext" => {
                    if let Some(ctx) = result["browserContextId"].as_str() {
                        client.contexts.insert(ctx.into());
                    }
                }
                "Target.disposeBrowserContext" => {
                    if let Some(ctx) = pending.context.as_ref() {
                        client.contexts.remove(ctx);
                        client.targets.retain(|_, value| value != ctx);
                    }
                }
                "Target.createTarget" => {
                    if let (Some(target), Some(ctx)) =
                        (result["targetId"].as_str(), pending.context.as_ref())
                    {
                        client.targets.insert(target.into(), ctx.clone());
                    }
                }
                "Target.getBrowserContexts" => {
                    result
                        .as_object_mut()
                        .unwrap()
                        .remove("defaultBrowserContextId");
                    if let Some(list) = result["browserContextIds"].as_array_mut() {
                        list.retain(|id| id.as_str().is_some_and(|s| client.contexts.contains(s)));
                    }
                }
                "Target.getTargets" => {
                    if let Some(list) = result["targetInfos"].as_array_mut() {
                        list.retain(|info| client.owns(info));
                        for info in list {
                            client.remember(info);
                        }
                    }
                }
                "Target.getTargetInfo" if !client.owns(&result["targetInfo"]) => {
                    self.error(key, &call.0, call.1, DENIED);
                    return;
                }
                "Target.attachToBrowserTarget" | "Target.attachToTarget" => {
                    if let Some(id) = result["sessionId"].as_str() {
                        if client.detached_during_attach.remove(id) {
                            self.error(key, &call.0, call.1, "Target closed");
                            return;
                        }
                        self.sessions.entry(id.into()).or_insert(Session {
                            owner: key,
                            parent: call.0,
                            browser: pending.method == "Target.attachToBrowserTarget",
                            held: false,
                        });
                    }
                }
                _ => {}
            }
        }
        if !client.detached_during_attach.is_empty()
            && !client.pending.values().any(|p| {
                p.method == "Target.attachToTarget" || p.method == "Target.attachToBrowserTarget"
            })
        {
            client.detached_during_attach.clear();
        }
        drop(pending);
        self.deliver(key, packet, false);
    }

    fn detached(&mut self, id: &str, mut packet: Value) {
        let Some(route) = self.sessions.get(id) else {
            return;
        };
        let key = route.owner;
        let client = self.clients.get_mut(&key).unwrap();
        if id == client.root {
            self.remove(key, "Browser root detached", false);
            return;
        }
        if client.pending.values().any(|p| {
            p.method == "Target.attachToTarget" || p.method == "Target.attachToBrowserTarget"
        }) {
            if client.detached_during_attach.len() >= self.limits.packets {
                self.remove(key, OVERFLOW, true);
                return;
            }
            client.detached_during_attach.insert(id.to_owned());
        }
        packet["sessionId"] = json!(route.parent);
        let mut retired = HashSet::from([id.to_owned()]);
        loop {
            let count = retired.len();
            for (child, route) in &self.sessions {
                if route.owner == key && retired.contains(&route.parent) {
                    retired.insert(child.clone());
                }
            }
            if retired.len() == count {
                break;
            }
        }
        self.sessions.retain(|id, _| !retired.contains(id));
        self.detaches.retain(|_, (_, (s, _))| !retired.contains(s));
        let calls: Vec<_> = client
            .pending
            .keys()
            .filter(|(s, _)| retired.contains(s))
            .cloned()
            .collect();
        for call in &calls {
            client.pending.remove(call);
        }
        for (session, id) in calls {
            self.error(key, &session, id, "Target closed");
        }
        self.deliver(key, packet, false);
    }

    fn ingest(&mut self, mut packet: Value) {
        if self.chrome.is_none() {
            return;
        }
        let session = packet["sessionId"].as_str().unwrap_or_default().to_owned();
        if let Some(id) = packet["id"].as_u64() {
            if session.is_empty() {
                self.physical_reply(id, packet);
            } else if let Some(route) = self.sessions.get(&session) {
                self.reply(route.owner, (session, id), packet);
            } else if let Some(ctx) = packet["result"]["browserContextId"].as_str() {
                // Only createBrowserContext returns this field at the top level.
                // A retired session can never be reused. Avoid a tombstone per
                // command because Chrome may never send the reply.
                if !self.clients.values().any(|c| c.contexts.contains(ctx)) {
                    self.internal(
                        "Target.disposeBrowserContext",
                        json!({"browserContextId":ctx}),
                    );
                }
            }
            return;
        }
        let method = packet["method"].as_str().unwrap_or_default();
        let params = &packet["params"];
        if method == "Target.detachedFromTarget" {
            if let Some(id) = params["sessionId"].as_str().map(str::to_owned) {
                self.detached(&id, packet);
            }
            return;
        }
        let info = &params["targetInfo"];
        let held = session.is_empty() && method == "Target.attachedToTarget";
        let (key, parent) = if held {
            if info["type"] == "browser" {
                return;
            }
            let Some((&key, client)) = self.clients.iter().find(|(_, c)| c.owns(info)) else {
                if let Some(id) = params["sessionId"].as_str() {
                    self.detach(id);
                }
                return;
            };
            (key, client.root.clone())
        } else if let Some(route) = self.sessions.get(&session) {
            (route.owner, session)
        } else {
            return;
        };
        let client = self.clients.get_mut(&key).unwrap();
        if params["browserContextId"]
            .as_str()
            .is_some_and(|c| !client.contexts.contains(c))
        {
            return;
        }
        if info.is_object() {
            let nested = !self.sessions[&parent].browser;
            if !client.owns(info)
                && !(nested && info.get("browserContextId").is_none() && info["type"] != "page")
            {
                return;
            }
            client.remember(info);
        }
        if method == "Target.attachedToTarget" {
            let Some(child) = params["sessionId"].as_str() else {
                return;
            };
            self.sessions.insert(
                child.into(),
                Session {
                    owner: key,
                    parent: parent.clone(),
                    browser: info["type"] == "browser",
                    held,
                },
            );
        } else if let Some(id) = params["targetId"].as_str() {
            if !client.targets.contains_key(id) {
                return;
            }
            if method == "Target.targetDestroyed" {
                client.targets.remove(id);
            }
        }
        if held {
            packet["sessionId"] = json!(parent);
        }
        self.deliver(key, packet, false);
    }
}

impl Driver {
    pub(crate) async fn websocket<S>(&mut self, stream: WebSocketStream<S>)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let (mut write, mut read) = stream.split();
        let relay = self.relay.clone();
        tokio::select! {
            _ = async {
                while let Some(packet) = self.outbound.recv().await {
                    if write.send(Message::Text(packet.text.into())).await.is_err() { break; }
                }
            } => {}
            _ = async {
                while let Some(Ok(message)) = read.next().await {
                    if message.is_close() { break; }
                    if let Message::Text(text) = message {
                        if let Some(packet) = cdp_frame(text.as_bytes()) { relay.ingest(packet); }
                    }
                }
            } => {}
        }
        self.relay.shutdown();
    }

    #[cfg(unix)]
    pub(crate) async fn pipe(mut self, read: fs::File, mut write: fs::File) {
        let relay = self.relay.clone();
        let reader = tokio::task::spawn_blocking(move || {
            transport::read_pipe(read, |packet| {
                relay.ingest(packet);
                true
            });
        });
        let (_, empty) = mpsc::channel(1);
        let mut outbound = std::mem::replace(&mut self.outbound, empty);
        let writer = tokio::task::spawn_blocking(move || {
            while let Some(packet) = outbound.blocking_recv() {
                if write.write_all(packet.text.as_bytes()).is_err()
                    || write.write_all(&[0]).is_err()
                {
                    break;
                }
            }
        });
        tokio::select! {
            _ = reader => {}
            _ = writer => {}
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.relay.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Chrome {
        relay: Relay,
        driver: Driver,
    }

    impl Chrome {
        async fn new(limits: Limits) -> Self {
            let (relay, driver) = Relay::new(limits);
            let mut chrome = Self { relay, driver };
            let hold = chrome.next("Target.setAutoAttach").await;
            assert_eq!(hold["params"]["waitForDebuggerOnStart"], true);
            chrome.reply(hold, json!({}));
            chrome
        }

        async fn next(&mut self, method: &str) -> Value {
            let text = tokio::time::timeout(Duration::from_secs(1), self.driver.outbound.recv())
                .await
                .unwrap()
                .unwrap();
            let command: Value = serde_json::from_str(&text.text).unwrap();
            assert_eq!(command["method"], method);
            command
        }

        fn reply(&self, command: Value, result: Value) {
            let mut reply = json!({"id":command["id"], "result":result});
            if let Some(session) = command.get("sessionId") {
                reply["sessionId"] = session.clone();
            }
            self.relay.ingest(reply);
        }

        async fn open(&mut self, root: &str) -> Peer {
            let relay = self.relay.clone();
            let (peer, ()) = tokio::join!(relay.open(), async {
                let attach = self.next("Target.attachToBrowserTarget").await;
                assert_eq!(attach["params"], json!({}));
                self.reply(attach, json!({"sessionId":root}));
            });
            peer.unwrap()
        }
    }

    async fn read(peer: &mut Peer) -> Value {
        let text = tokio::time::timeout(Duration::from_secs(1), peer.recv())
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[tokio::test]
    async fn flat_sessions_have_one_owner_and_detach_rejects_waiters() {
        let mut chrome = Chrome::new(Limits::default()).await;
        let mut a = chrome.open("A").await;
        let mut b = chrome.open("B").await;
        for client in [&a, &b] {
            client
                .send(r#"{"id":9000,"method":"Target.setAutoAttach","params":{"autoAttach":true}}"#)
                .unwrap();
            client.send(r#"{"id":9001,"method":"Target.createBrowserContext","params":{"disposeOnDetach":false}}"#).unwrap();
        }
        let first = chrome.next("Target.createBrowserContext").await;
        let second = chrome.next("Target.createBrowserContext").await;
        assert_eq!(first["sessionId"], "A");
        assert_eq!(second["sessionId"], "B");
        assert_eq!(first["params"]["disposeOnDetach"], true);
        chrome.reply(second, json!({"browserContextId":"b"}));
        chrome.reply(first, json!({"browserContextId":"a"}));
        for (peer, ctx) in [(&mut a, "a"), (&mut b, "b")] {
            assert_eq!(read(peer).await["id"], 9000);
            let reply = read(peer).await;
            assert_eq!(reply["result"]["browserContextId"], ctx);
            assert!(reply.get("sessionId").is_none());
        }
        let page = json!({"type":"page","targetId":"p","browserContextId":"a"});
        let foreign = json!({"type":"page","targetId":"q","browserContextId":"b"});
        chrome
            .relay
            .ingest(json!({"method":"Target.attachedToTarget","params":{
                "sessionId":"Aa","targetInfo":page,"waitingForDebugger":true
            }}));
        let held = read(&mut a).await;
        assert!(held.get("sessionId").is_none());
        assert_eq!(held["params"]["sessionId"], "Aa");
        chrome.relay.ingest(
            json!({"sessionId":"Aa","method":"Target.attachedToTarget","params":{
                "sessionId":"Aaf","targetInfo":{"type":"iframe","targetId":"f"}
            }}),
        );
        assert_eq!(read(&mut a).await["sessionId"], "Aa");
        b.send(r#"{"sessionId":"Aaf","method":"Runtime.evaluate","id":2}"#)
            .unwrap();
        assert_eq!(read(&mut b).await["error"]["message"], DENIED);
        b.send(
            r#"{"id":3,"method":"Target.attachToTarget","params":{"targetId":"p","flatten":true}}"#,
        )
        .unwrap();
        assert_eq!(read(&mut b).await["error"]["message"], DENIED);
        a.send(r#"{"method":"Target.getTargets","id":2}"#).unwrap();
        let list = chrome.next("Target.getTargets").await;
        chrome.reply(list, json!({"targetInfos":[page,foreign]}));
        assert_eq!(read(&mut a).await["result"]["targetInfos"], json!([page]));
        a.send(r#"{"method":"Runtime.runIfWaitingForDebugger","sessionId":"Aa","id":4}"#)
            .unwrap();
        let resume = chrome.next("Runtime.runIfWaitingForDebugger").await;
        assert_eq!(resume["sessionId"], "Aa");
        chrome.reply(resume, json!({}));
        assert_eq!(read(&mut a).await["sessionId"], "Aa");
        a.send(r#"{"method":"Runtime.evaluate","sessionId":"Aaf","id":4}"#)
            .unwrap();
        let pending = chrome.next("Runtime.evaluate").await;
        a.send(r#"{"id":6,"method":"Target.detachFromTarget","params":{"sessionId":"Aa"}}"#)
            .unwrap();
        let detach = chrome.next("Target.detachFromTarget").await;
        assert!(detach.get("sessionId").is_none());
        chrome
            .relay
            .ingest(json!({"method":"Target.detachedFromTarget","params":{"sessionId":"Aa"}}));
        assert_eq!(read(&mut a).await["error"]["message"], "Target closed");
        assert_eq!(read(&mut a).await["method"], "Target.detachedFromTarget");
        chrome.reply(pending, json!({}));
        chrome.reply(detach, json!({}));
        assert_eq!(read(&mut a).await, json!({"id":6,"result":{}}));
        assert!(a.data.try_recv().is_err());
        a.send(r#"{"method":"Target.createBrowserContext","id":5}"#)
            .unwrap();
        let creating = chrome.next("Target.createBrowserContext").await;
        chrome
            .relay
            .ingest(json!({"method":"Target.detachedFromTarget","params":{"sessionId":"A"}}));
        assert_eq!(a.recv().await.unwrap_err(), "Browser root detached");
        chrome.reply(creating, json!({"browserContextId":"late"}));
        assert_eq!(
            chrome.next("Target.disposeBrowserContext").await["params"]["browserContextId"],
            "late"
        );
        b.send(r#"{"method":"Target.getBrowserContexts","id":5}"#)
            .unwrap();
        let inventory = chrome.next("Target.getBrowserContexts").await;
        chrome.reply(
            inventory,
            json!({"browserContextIds":["a","b"],"defaultBrowserContextId":"d"}),
        );
        assert_eq!(
            read(&mut b).await["result"],
            json!({"browserContextIds":["b"]})
        );
    }

    #[tokio::test]
    async fn managed_transport_drains_delivery_and_does_not_publish_controls() {
        use tokio_tungstenite::tungstenite::protocol::Role;

        let mut chrome = Chrome::new(Limits::default()).await;
        let mut peer = chrome.open("A").await;
        let (local, remote) = tokio::io::duplex(8192);
        let stream = WebSocketStream::from_raw_socket(local, Role::Client, None).await;
        let mut server = WebSocketStream::from_raw_socket(remote, Role::Server, None).await;
        let client = CdpClient::socket::<_, true>(stream, false, None);
        let hello = json!({"id":HELLO,"result":{
            "wireVersion":WIRE_VERSION, "packageVersion":"0.1", "services":[],
            "engine":"chromium", "mode":"launch-server", "browserVersion":"160"
        }});
        client.runtime_state.lock().unwrap().remote =
            Some(Box::new(parse_hello(&hello.to_string()).unwrap()));
        let mut events = client.subscribe();
        let mut alive = client.alive_tx.subscribe();
        let key = client.delivery.object();
        assert!(client.delivery.interest(key, true));
        let reply = client
            .enqueue("Browser.getVersion", json!({}), None, Duration::MAX)
            .unwrap();
        let pending = client
            .enqueue("Target.getTargets", json!({}), None, Duration::MAX)
            .unwrap();
        for method in ["Browser.getVersion", "Target.getTargets"] {
            let command = server.next().await.unwrap().unwrap().into_text().unwrap();
            peer.send(&command).unwrap();
            let physical = chrome.next(method).await;
            assert_eq!(physical["sessionId"], "A");
            if method == "Browser.getVersion" {
                chrome.reply(physical, json!({"product":"Chromium"}));
            }
        }
        peer.control(json!({"method":"Rustwright.notice"}));
        for _ in 0..2 {
            server
                .send(Message::Text(peer.recv().await.unwrap().into()))
                .await
                .unwrap();
        }
        server.send(Message::Close(None)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), alive.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.wait().await.unwrap()["product"], "Chromium");
        assert!(matches!(pending.wait().await, Err(RwError::Disconnected)));
        assert!(client.pending.lock().unwrap().is_empty());
        assert!(events.try_recv().is_err());
        client.close();
        let batch = client.delivery.take().await;
        assert!(
            matches!(batch.as_slice(), [delivery::Item::End(id, "disconnected")] if *id == key)
        );
        assert!(client.delivery.take().await.is_empty());
        drop(peer);
        assert_eq!(
            chrome.next("Target.detachFromTarget").await["params"]["sessionId"],
            "A"
        );
    }

    #[tokio::test]
    async fn stalled_peer_cannot_block_control_or_another_client() {
        let mut chrome = Chrome::new(Limits {
            packets: 2,
            bytes: 512,
            streams: 1,
        })
        .await;
        let mut slow = chrome.open("A").await;
        let mut fast = chrome.open("B").await;
        let stream = slow.stream().unwrap();
        assert!(slow.stream().is_none());
        drop(stream);
        assert!(slow.stream().is_some());
        let event = json!({"sessionId":"A","method":"Test.event","params":{}});
        chrome.relay.ingest(event.clone());
        slow.control(json!({"method":"Rustwright.notice"}));
        assert_eq!(read(&mut slow).await["method"], "Rustwright.notice");
        chrome.relay.ingest(event.clone());
        assert!(slow.closed().borrow().is_none());
        chrome.relay.ingest(event);
        assert_eq!(slow.recv().await.unwrap_err(), OVERFLOW);
        assert_eq!(
            chrome.next("Target.detachFromTarget").await["params"]["sessionId"],
            "A"
        );
        fast.send(r#"{"method":"Browser.getVersion","id":1}"#)
            .unwrap();
        let cmd = chrome.next("Browser.getVersion").await;
        chrome.reply(cmd, json!({"product":"Chromium"}));
        assert_eq!(read(&mut fast).await["result"]["product"], "Chromium");
        chrome.relay.ingest(
            json!({"sessionId":"B","method":"Test.event","params":{"data":"a".repeat(512)}}),
        );
        assert_eq!(fast.recv().await.unwrap_err(), OVERFLOW);
    }
}
