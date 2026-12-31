// Publication runs under the transport gate. The queue is the innermost lock.
use super::*;
use tokio::sync::Notify;

pub(super) enum Item {
    Event(u64, Value),
    Route(u64, Box<interception::Offer>),
    Network {
        page: u64,
        context: u64,
        kind: &'static str,
        revision: u64,
        audience: &'static str,
        handle: NetworkHandle,
    },
    End(u64, &'static str),
    Done(Arc<Operation>),
    #[cfg(feature = "python")]
    Locator(Arc<Py<PyAny>>, Mutex<Option<checkpoint::Invocation>>),
}

// The event log lock protects both the owner map and the subscription masks.
#[derive(Default)]
pub(super) struct Network {
    port: Weak<Delivery>,
    pages: HashMap<String, (u64, u64)>,
    // A target has a context before the client can report it as a page.
    preparing: HashMap<u64, bool>,
    masks: HashMap<u64, u8>,
}

impl Network {
    pub(super) fn bind(&mut self, port: &Arc<Delivery>, session: &str, context: u64) -> u64 {
        self.port = Arc::downgrade(port);
        self.pages
            .entry(session.to_owned())
            .or_insert_with(|| (port.object(), context))
            .0
    }

    pub(super) fn attach(&mut self, port: &Arc<Delivery>, session: &str, context: u64) -> u64 {
        let key = self.bind(port, session, context);
        self.preparing.insert(key, false);
        key
    }

    pub(super) fn report(&mut self, session: &str) -> bool {
        let Some(&(key, _)) = self.pages.get(session) else {
            return false;
        };
        self.preparing.remove(&key).unwrap_or(false)
    }

    pub(super) fn set_mask(&mut self, key: u64, mask: u8) {
        if mask == 0 {
            self.masks.remove(&key);
        } else {
            self.masks.insert(key, mask);
        }
    }

    pub(super) fn close(&mut self, session: &str, reason: &'static str) {
        if let Some((key, _)) = self.pages.remove(session) {
            self.masks.remove(&key);
            self.preparing.remove(&key);
            if let Some(port) = self.port.upgrade() {
                port.end(key, reason);
            }
        }
    }

    pub(super) fn publish(
        &mut self,
        session: &str,
        kind: &'static str,
        revision: u64,
        pin: impl FnOnce() -> NetworkHandle,
    ) -> bool {
        if self.masks.is_empty() {
            return false;
        }
        let Some(&(page, context)) = self.pages.get(session) else {
            return false;
        };
        let bit = match kind {
            "request" => 1,
            "response" => 2,
            "requestfinished" => 4,
            "requestfailed" => 8,
            _ => return false,
        };
        let page_interested = self.masks.get(&page).copied().unwrap_or(0) & bit != 0;
        let context_interested = self.masks.get(&context).copied().unwrap_or(0) & bit != 0;
        if !page_interested && !context_interested {
            return false;
        }
        if let Some(port) = self.port.upgrade() {
            // A prepared page can already have a trace or HAR listener. Do not
            // forward its private observations to a later context subscription.
            let audience = if let Some(captured) = self.preparing.get_mut(&page) {
                *captured = true;
                match (page_interested, context_interested) {
                    (false, true) => "context",
                    (true, false) => "page",
                    _ => "",
                }
            } else {
                ""
            };
            port.push(Item::Network {
                page,
                context,
                kind,
                revision,
                audience,
                handle: pin(),
            });
            return true;
        }
        false
    }

    pub(super) fn page_key(&self, session: &str) -> Option<u64> {
        self.pages.get(session).map(|p| p.0)
    }
}

#[cfg(feature = "python")]
pub(super) fn subscribe(
    py: Python<'_>,
    browser: &BrowserInner,
    page: Option<&PageInner>,
    key: u64,
    mask: u8,
) -> PyResult<Py<PyAny>> {
    let client = &browser.client;
    let gate = client.retention_gate();
    let start = {
        let _guard = gate.lock_for_release();
        if mask != 0 && client.delivery.stopped.is_cancelled() {
            return false.into_py_any(py);
        }
        let mut log = lock_unpoisoned(&client.event_log);
        let start = if page.is_none() && mask == 0 {
            // Context teardown is local. There will be no page End for this key.
            client.delivery.forget(key);
            false
        } else {
            client.delivery.interest(key, mask != 0)
        };
        log.network.live.set_mask(key, mask);
        if let Some(page) = page.filter(|_| mask != 0) {
            // A first subscription can race the transport's terminal receipt.
            let reason = match log.documents.page(&page.session_id) {
                Err(RwError::PageCrashed) => Some("crashed"),
                Err(_) => Some("page"),
                Ok(_) if page.crashed.load(Ordering::Acquire) => Some("crashed"),
                Ok(_) if page.target_closed.load(Ordering::Acquire) => Some("page"),
                Ok(_) => None,
            };
            if let Some(reason) = reason {
                log.network.live.set_mask(key, 0);
                client.delivery.end(key, reason);
            }
        }
        start
    };
    start
        .then(|| Reader {
            port: client.delivery.clone(),
            runtime: browser.runtime.handle().clone(),
        })
        .into_py_any(py)
}

#[derive(Default)]
struct State {
    queue: VecDeque<Item>,
    interests: HashMap<u64, bool>,
    leased: bool,
    last_warning: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Delivery {
    started: AtomicBool,
    active: AtomicBool,
    #[cfg(feature = "python")]
    loop_thread: std::sync::OnceLock<std::thread::ThreadId>,
    #[cfg(feature = "python")]
    pub(super) managed_calls: OnceLock<watch::Sender<()>>,
    #[cfg(feature = "python")]
    listener_error: Mutex<Option<PyErr>>,
    #[cfg(feature = "python")]
    has_error: AtomicBool,
    next_object: AtomicU64,
    state: Mutex<State>,
    wake: Notify,
    stopped: CancelToken,
}

impl Delivery {
    #[cfg(feature = "python")]
    pub(super) fn start_reader(
        self: &Arc<Self>,
        runtime: tokio::runtime::Handle,
    ) -> Option<Reader> {
        (!self.started.swap(true, Ordering::AcqRel)).then(|| Reader {
            port: self.clone(),
            runtime,
        })
    }

    pub(super) fn object(&self) -> u64 {
        self.next_object.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(super) fn interest(&self, key: u64, enabled: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        if self.stopped.is_cancelled() {
            return false;
        }
        if enabled || state.interests.contains_key(&key) {
            state.interests.insert(key, enabled);
        }
        self.update_active(&state);
        enabled && !self.started.swap(true, Ordering::AcqRel)
    }

    #[cfg(feature = "python")]
    fn forget(&self, key: u64) {
        let mut state = lock_unpoisoned(&self.state);
        state.interests.remove(&key);
        self.update_active(&state);
    }

    fn update_active(&self, state: &State) {
        self.active.store(
            state.leased || !state.queue.is_empty() || state.interests.values().any(|&v| v),
            Ordering::Release,
        );
    }

    pub(super) fn event(&self, key: u64, take: impl FnOnce() -> Value) {
        if self.active.load(Ordering::Acquire)
            && self.state.lock().unwrap().interests.get(&key) == Some(&true)
        {
            self.push(Item::Event(key, take()));
        }
    }

    pub(super) fn end(&self, key: u64, reason: &'static str) {
        let mut state = lock_unpoisoned(&self.state);
        if state.interests.remove(&key).is_some() {
            self.enqueue(state, Item::End(key, reason));
        }
    }

    pub(super) fn push(&self, item: Item) {
        self.enqueue(lock_unpoisoned(&self.state), item);
    }

    fn enqueue(&self, mut state: MutexGuard<'_, State>, item: Item) {
        if self.stopped.is_cancelled() {
            return;
        }
        self.active.store(true, Ordering::Release);
        let wake = state.queue.is_empty();
        state.queue.push_back(item);
        drop(state);
        if wake {
            self.wake.notify_one();
        }
    }

    // All native outcomes, including timeouts, are decided before this wait.
    // The caller owns the typed value. Only its release travels through the port.
    pub(super) async fn ordered<F: Future>(&self, client: &CdpClient, work: F) -> F::Output {
        let result = work.await;
        if self.active.load(Ordering::Acquire) && !self.direct() {
            let op = Arc::new(Operation::new(&client.delivery));
            self.admit(client, &op);
            blocking(op.wait(self), Some(&op)).await;
        }
        result
    }

    fn direct(&self) -> bool {
        #[cfg(feature = "python")]
        if self.loop_thread.get() == Some(&std::thread::current().id())
            || INTERNAL.with(|v| v.get())
        {
            return true;
        }
        false
    }

    // The caller holds the transport gate. Never park the asyncio reader itself.
    pub(super) fn barrier(self: &Arc<Self>) -> Option<Arc<Operation>> {
        if !self.active.load(Ordering::Acquire) || self.direct() {
            return None;
        }
        let op = Arc::new(Operation::new(self));
        self.push(Item::Done(op.clone()));
        Some(op)
    }

    fn admit(&self, client: &CdpClient, op: &Arc<Operation>) {
        let gate = client.retention_gate();
        let _guard = gate.lock_for_release();
        self.push(Item::Done(op.clone()));
    }

    #[cfg(feature = "python")]
    pub(super) fn before_call(&self) -> PyResult<()> {
        if self.has_error.load(Ordering::Acquire) && !self.direct() {
            self.take_error()?;
        }
        Ok(())
    }

    #[cfg(feature = "python")]
    fn take_error(&self) -> PyResult<()> {
        let mut slot = lock_unpoisoned(&self.listener_error);
        self.has_error.store(false, Ordering::Release);
        match slot.take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub(super) async fn take(&self) -> Vec<Item> {
        loop {
            {
                let mut state = self.state.lock().unwrap();
                let count = state.queue.len().min(64);
                // Only the exclusive reader calls take, after processing its last batch.
                state.leased = count != 0;
                if count == 0 {
                    self.update_active(&state);
                }
                if count > 0 || self.stopped.is_cancelled() {
                    let batch = state.queue.drain(..count).collect();
                    let remaining = state.queue.len();
                    if remaining >= 8192
                        && state
                            .last_warning
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
                    {
                        state.last_warning = Some(Instant::now());
                        drop(state);
                        let _ = writeln!(
                            std::io::stderr(),
                            "rustwright: connection event reader is behind by {remaining} items"
                        );
                    }
                    return batch;
                }
            }
            self.wake.notified().await;
        }
    }

    pub(super) fn end_remaining(&self) {
        let mut state = lock_unpoisoned(&self.state);
        let interests = std::mem::take(&mut state.interests);
        for (key, enabled) in interests {
            if enabled {
                state.queue.push_back(Item::End(key, "disconnected"));
            }
        }
    }

    // The connection can still drain admitted events. No command depends on it.
    pub(super) fn finish(&self) {
        self.stopped.cancel();
        self.wake.notify_one();
    }

    pub(super) fn stop(&self) {
        self.finish();
        let abandoned = std::mem::take(&mut *lock_unpoisoned(&self.state));
        self.active.store(false, Ordering::Release);
        drop(abandoned);
    }
}

#[derive(Default)]
pub(super) struct Operation {
    port: Weak<Delivery>,
    outcome: std::sync::OnceLock<Mutex<Option<RwResult<Value>>>>,
    released: Notify,
    #[cfg(feature = "python")]
    pub(super) future: Mutex<Option<Py<PyAny>>>,
    #[cfg(feature = "python")]
    settlement: Mutex<Option<Settlement>>,
}

impl Operation {
    pub(super) fn new(port: &Arc<Delivery>) -> Self {
        Self {
            port: Arc::downgrade(port),
            ..Self::default()
        }
    }

    pub(super) fn publish_locked(self: &Arc<Self>, result: RwResult<Value>) {
        if self.outcome.set(Mutex::new(Some(result))).is_err() {
            return;
        }
        if let Some(port) = self
            .port
            .upgrade()
            .filter(|p| p.active.load(Ordering::Acquire))
        {
            port.push(Item::Done(self.clone()));
        } else {
            self.release();
        }
    }

    pub(super) fn release(&self) {
        self.released.notify_one();
    }

    pub(super) fn take(&self) -> Option<RwResult<Value>> {
        self.outcome.get()?.lock().unwrap().take()
    }

    pub(super) async fn run(
        self: &Arc<Self>,
        client: &CdpClient,
        work: impl Future<Output = RwResult<Value>>,
    ) -> Option<RwResult<Value>> {
        let result = work.await;
        if self.outcome.get().is_none() {
            let gate = client.retention_gate();
            let _guard = gate.lock_for_release();
            self.publish_locked(result);
        }
        // A failed hand-over can signal early. Always finish the actual work first.
        self.wait(&client.delivery).await;
        self.take()
    }

    pub(super) async fn wait(&self, port: &Delivery) {
        tokio::select! {
            _ = self.released.notified() => (),
            _ = port.stopped.cancelled() => (),
        }
    }

    #[cfg(feature = "python")]
    pub(super) async fn wait_for_page(&self, page: &PageInner) -> RwResult<()> {
        let limit = BrowserInner::command_timeout(None);
        page.until_closed(async {
            tokio::time::timeout(limit, self.wait(&page.browser.client.delivery))
                .await
                .map_err(|_| RwError::Timeout(duration_millis_u64(limit)))
        })
        .await
    }
}

#[cfg(feature = "python")]
pub(super) fn async_client(client: &Arc<CdpClient>) -> PyResult<Option<Arc<CdpClient>>> {
    if client.delivery.has_error.load(Ordering::Acquire) {
        client.delivery.take_error()?;
    }
    Ok(Some(client.clone()))
}

#[cfg(feature = "python")]
type Settlement = Box<dyn for<'py> FnOnce(Option<Python<'py>>) -> PyResult<()> + Send>;

#[cfg(feature = "python")]
pub(super) async fn settle<T, C>(
    client: Option<Arc<CdpClient>>,
    owner: Py<PyAny>,
    future: Py<PyAny>,
    result: RwResult<T>,
    convert: C,
) where
    T: Send + 'static,
    C: for<'py> FnOnce(Python<'py>, T) -> PyResult<PythonFutureOutput> + Send + 'static,
{
    let Some(client) = client.filter(|c| c.delivery.active.load(Ordering::Acquire)) else {
        settle_python_future_output(owner, future, result, convert, true);
        return;
    };
    let port = &client.delivery;
    let op = Arc::new(Operation::new(port));
    *op.settlement.lock().unwrap() = Some(Box::new(move |py: Option<Python<'_>>| {
        let Some(py) = py else {
            settle_python_future_output(owner, future, result, convert, true);
            return Ok(());
        };
        if !future.call_method0(py, "done")?.extract::<bool>(py)? {
            let setter = python_settler(py, future, result, convert);
            setter.__call__(py)?;
        }
        Ok(())
    }));
    port.admit(&client, &op);
    op.wait(port).await;
    // Shutdown can win while a batch is leased. Exactly one side owns settlement.
    let pending = op.settlement.lock().unwrap().take();
    if let Some(settle) = pending {
        let _ = settle(None);
    }
}

#[cfg(feature = "python")]
thread_local! {
    static INTERNAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "python")]
#[pyfunction]
pub(super) fn _internal_calls(internal: bool) -> bool {
    INTERNAL.with(|v| v.replace(internal))
}

#[cfg(feature = "python")]
#[pyclass]
struct Resume(Mutex<Option<checkpoint::Invocation>>);

#[cfg(feature = "python")]
#[pymethods]
impl Resume {
    #[pyo3(signature = (error=None))]
    fn __call__(&self, error: Option<Bound<'_, PyAny>>) {
        if let Some(call) = self.0.lock().unwrap().take() {
            call.finish(match error {
                Some(error) => Err(RwError::Handler(PyErr::from_value(error))),
                None => Ok(()),
            });
        }
    }
}

#[cfg(feature = "python")]
pub(super) fn locator_callback(
    port: &Arc<Delivery>,
    callback: Py<PyAny>,
    asynchronous: bool,
) -> Arc<dyn Fn(checkpoint::Invocation) + Send + Sync> {
    let port = Arc::downgrade(port);
    let callback = Arc::new(callback);
    Arc::new(move |mut call| {
        if asynchronous {
            if let Some(port) = port.upgrade() {
                port.push(Item::Locator(callback.clone(), Mutex::new(Some(call))));
            }
        } else {
            // Leave the runtime on the calling thread so sync handlers can reenter it.
            tokio::task::block_in_place(|| {
                let result = Python::attach(|py| {
                    if let Some(last) = call.begin() {
                        callback
                            .call1(py, (call.id, last, py.None()))
                            .map_err(RwError::Handler)?;
                    }
                    Ok(())
                });
                call.finish(result);
            });
        }
    })
}

#[cfg(feature = "python")]
tokio::task_local! {
    static NESTED: u64;
}

#[cfg(feature = "python")]
fn in_callback(py: Python<'_>, id: u64) -> bool {
    id != 0
        && PyModule::import(py, "rustwright._delivery")
            .and_then(|m| m.getattr("_locator_stack"))
            .and_then(|v| v.call_method0("get"))
            .and_then(|stack| stack.contains(id))
            .unwrap_or(false)
}

// Capture the asyncio task's context before moving its future to the runtime.
#[cfg(feature = "python")]
pub(super) fn scoped<F: Future>(
    py: Python<'_>,
    page: &PageInner,
    future: F,
) -> impl Future<Output = F::Output> + use<F> {
    let id = page.handlers.running();
    NESTED.scope(if in_callback(py, id) { id } else { 0 }, future)
}

pub(super) fn nested(id: u64) -> bool {
    #[cfg(feature = "python")]
    if id != 0 {
        return NESTED
            .try_with(|current| *current == id)
            .unwrap_or_else(|_| Python::try_attach(|py| in_callback(py, id)) == Some(true));
    }
    let _ = id;
    false
}

#[cfg(feature = "python")]
#[pyclass]
struct Done(Item);

#[cfg(feature = "python")]
#[pymethods]
impl Done {
    fn route(&self) -> Option<(u64, u64, PyNetworkHandle, interception::Offer)> {
        let Item::Route(_, call) = &self.0 else {
            return None;
        };
        Some((
            call.id,
            call.page_key,
            PyNetworkHandle(call.handle.clone()),
            (**call).clone(),
        ))
    }

    fn invoke(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let Item::Locator(callback, slot) = &self.0 else {
            return Ok(None);
        };
        let Some(mut call) = slot.lock().unwrap().take() else {
            return Ok(None);
        };
        let Some(last) = call.begin() else {
            call.finish(Ok(()));
            return Ok(None);
        };
        let id = call.id;
        let resume = Py::new(py, Resume(Mutex::new(Some(call))))?;
        callback.call1(py, (id, last, resume)).map(Some)
    }

    fn release(&self, py: Python<'_>) -> PyResult<bool> {
        let Item::Done(op) = &self.0 else {
            return Ok(false);
        };
        let pending = op.settlement.lock().unwrap().take();
        if let Some(settle) = pending {
            op.release();
            settle(Some(py))?;
            return Ok(true);
        }
        if op.future.lock().unwrap().is_none() {
            op.release();
            return Ok(true);
        }
        // Only the winner of the race with shutdown takes the future.
        let Some(outcome) = op.take() else {
            return Ok(false);
        };
        let future = op.future.lock().unwrap().take().unwrap();
        op.release();
        if future.call_method0(py, "done")?.extract::<bool>(py)? {
            return Ok(false);
        }
        match outcome {
            Ok(value) => future.call_method1(py, "set_result", (value.to_string(),))?,
            Err(error) => {
                future.call_method1(py, "set_exception", (py_err(error).into_value(py),))?
            }
        };
        Ok(true)
    }
}

#[cfg(feature = "python")]
type Batch = Vec<(
    &'static str,
    u64,
    String,
    Option<Done>,
    Option<(u64, u64, PyNetworkHandle)>,
)>;

#[cfg(feature = "python")]
fn encode(items: Vec<Item>) -> Batch {
    items
        .into_iter()
        .map(|item| match item {
            Item::Event(key, payload) => ("event", key, payload.to_string(), None, None),
            Item::End(key, reason) => ("end", key, reason.to_owned(), None, None),
            Item::Done(_) => ("done", 0, String::new(), Some(Done(item)), None),
            Item::Route(key, _) => ("route", key, String::new(), Some(Done(item)), None),
            Item::Locator(..) => ("locator", 0, String::new(), Some(Done(item)), None),
            Item::Network {
                page,
                context,
                kind,
                revision,
                audience,
                handle,
            } => (
                kind,
                page,
                audience.to_owned(),
                None,
                Some((context, revision, PyNetworkHandle(handle))),
            ),
        })
        .collect()
}

#[cfg(feature = "python")]
#[pyclass]
pub(super) struct Reader {
    pub(super) port: Arc<Delivery>,
    pub(super) runtime: tokio::runtime::Handle,
}

#[cfg(feature = "python")]
impl Drop for Reader {
    fn drop(&mut self) {
        self.port.stop();
    }
}

#[cfg(feature = "python")]
#[pymethods]
impl Reader {
    fn bind_loop(&self) {
        let _ = self.port.loop_thread.set(std::thread::current().id());
    }

    fn record_error(&self, error: &Bound<'_, PyAny>) {
        let error = PyErr::from_value(error.clone());
        let mut slot = lock_unpoisoned(&self.port.listener_error);
        let previous = slot.replace(error);
        self.port.has_error.store(true, Ordering::Release);
        drop(slot);
        drop(previous);
    }

    fn check_error(&self) -> PyResult<()> {
        self.port.take_error()
    }

    fn take(&self, py: Python<'_>) -> Batch {
        py.detach(|| encode(self.runtime.block_on(self.port.take())))
    }

    fn take_async(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let port = self.port.clone();
        let owner = PyModule::import(py, "asyncio")?.call_method0("get_running_loop")?;
        let future = owner.call_method0("create_future")?;
        let weakref = PyModule::import(py, "weakref")?;
        let weak = weakref.call_method1("ref", (&future,))?.unbind();
        let owner = weakref.call_method1("ref", (&owner,))?.unbind();
        self.runtime.spawn(async move {
            let batch = encode(port.take().await);
            let Some(_activity) = PythonSettlementActivity::begin() else {
                std::mem::forget((weak, owner));
                port.stop();
                return;
            };
            let scheduled = Python::try_attach(|py| {
                let (Ok(future), Ok(owner)) = (weak.call0(py), owner.call0(py)) else {
                    return false;
                };
                !future.bind(py).is_none()
                    && !owner.bind(py).is_none()
                    && settle_python_future_output(
                        owner,
                        future,
                        Ok(batch),
                        |py, items| {
                            Ok(PythonFutureOutput {
                                value: items.into_py_any(py)?,
                                on_delivered: None,
                            })
                        },
                        false,
                    )
            });
            if scheduled != Some(true) {
                port.stop();
            }
        });
        Ok(future.unbind())
    }

    fn stop(&self) {
        self.port.stop();
    }

    pub(super) fn enter(&self, hook: Option<Py<PyAny>>) {
        HANDOFF.with(|slot| slot.set(hook.map(|callback| (self.port.clone(), callback))));
    }
}

#[cfg(feature = "python")]
thread_local! {
    static HANDOFF: std::cell::Cell<Option<(Arc<Delivery>, Py<PyAny>)>> = const { std::cell::Cell::new(None) };
}

#[cfg(feature = "python")]
pub(super) fn hand_over(operation: Option<&Operation>) {
    let Some((port, hook)) = HANDOFF.with(|slot| slot.take()) else {
        return;
    };
    let transferred = Python::try_attach(|py| {
        hook.call0(py)
            .and_then(|v| v.bind(py).is_truthy())
            .unwrap_or(false)
    });
    if transferred != Some(true) {
        if let Some(op) = operation.filter(|op| op.port.as_ptr() == Arc::as_ptr(&port)) {
            op.release();
        }
        HANDOFF.with(|slot| slot.set(Some((port, hook))));
    }
}

async fn on_pending<F: Future>(future: F, hand_over: impl FnOnce()) -> F::Output {
    tokio::pin!(future);
    let mut first = Some(hand_over);
    std::future::poll_fn(|cx| {
        let poll = future.as_mut().poll(cx);
        if poll.is_pending() {
            if let Some(hand_over) = first.take() {
                hand_over();
            }
        }
        poll
    })
    .await
}

pub(super) async fn blocking<F: Future>(future: F, operation: Option<&Operation>) -> F::Output {
    #[cfg(feature = "python")]
    return on_pending(future, || hand_over(operation)).await;
    #[cfg(not(feature = "python"))]
    {
        let _ = operation;
        future.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn first_poll_submits_before_handoff_and_ready_keeps_the_turn() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let submit = async {
            tx.send(1).unwrap();
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        };
        on_pending(submit, || tx.send(2).unwrap()).await;
        on_pending(std::future::ready(()), || tx.send(3).unwrap()).await;
        assert_eq!(rx.try_recv().unwrap(), 1);
        assert_eq!(rx.try_recv().unwrap(), 2);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_stalled_reader_keeps_network_records_and_drains_after_unsubscribe() {
        let port = Arc::new(Delivery::default());
        let mut log = CdpEventLog::new();
        log.documents.register("s", "main");
        let context = port.object();
        let key = log.network.live.attach(&port, "s", context);
        log.push(json!({"sessionId":"s","method":"Network.requestWillBeSent","params":{
            "frameId":"main","requestId":"before","request":{"url":"https://example.test/before"}
        }}));
        log.network.live.set_mask(context, 1);
        assert!(port.interest(context, true));
        for n in 0..10_000 {
            log.push(
                json!({"sessionId":"s","method":"Network.requestWillBeSent","params":{
                    "frameId":"main","requestId":n.to_string(),
                    "request":{"url":format!("https://example.test/{n}")}
                }}),
            );
            log.push(
                json!({"sessionId":"s","method":"Network.loadingFinished","params":{
                    "requestId":n.to_string()
                }}),
            );
        }
        assert!(log.oldest_seq() > 0);
        assert_eq!(log.network.live.bind(&port, "s", context), key);
        assert!(log.network.live.report("s"));
        assert!(!log.network.live.report("s"));
        drop(log);
        port.interest(context, false);
        let mut count = 0;
        while count < 10_000 {
            assert!(port.active.load(Ordering::Acquire));
            let batch = tokio::time::timeout(Duration::from_secs(1), port.take())
                .await
                .unwrap();
            for item in batch {
                let Item::Network {
                    page,
                    handle,
                    revision,
                    kind,
                    context: parent,
                    audience,
                } = item
                else {
                    panic!()
                };
                assert_eq!((page, parent), (key, context));
                assert_eq!(audience, "context");
                assert_eq!(kind, "request");
                assert_eq!(
                    handle.event("s", revision, kind).unwrap()["request_id"],
                    count.to_string()
                );
                count += 1;
            }
        }
        assert_eq!(count, 10_000);
        assert!(port.active.load(Ordering::Acquire));
        let mut wait = Box::pin(port.take());
        assert!(futures_util::poll!(&mut wait).is_pending());
        assert!(!port.active.load(Ordering::Acquire));
    }
}
