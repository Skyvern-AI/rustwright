// Publication runs under the transport gate. The queue is the innermost lock.
use super::*;
use tokio::sync::Notify;

pub(super) enum Item {
    Event(u64, Value),
    End(u64, &'static str),
    Done(Arc<Operation>),
}

#[derive(Default)]
struct State {
    queue: VecDeque<Item>,
    interests: HashMap<u64, bool>,
    last_warning: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Delivery {
    started: AtomicBool,
    next_object: AtomicU64,
    state: Mutex<State>,
    wake: Notify,
    stopped: CancelToken,
}

impl Delivery {
    pub(super) fn object(&self) -> u64 {
        self.next_object.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(super) fn interest(&self, key: u64, enabled: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        if self.stopped.is_cancelled() {
            return false;
        }
        state.interests.insert(key, enabled);
        enabled && !self.started.swap(true, Ordering::AcqRel)
    }

    pub(super) fn event(&self, key: u64, take: impl FnOnce() -> Value) {
        if self.started.load(Ordering::Acquire)
            && self.state.lock().unwrap().interests.get(&key) == Some(&true)
        {
            self.push(Item::Event(key, take()));
        }
    }

    pub(super) fn end(&self, key: u64, reason: &'static str) {
        if lock_unpoisoned(&self.state)
            .interests
            .remove(&key)
            .is_some()
        {
            self.push(Item::End(key, reason));
        }
    }

    fn push(&self, item: Item) {
        let mut state = lock_unpoisoned(&self.state);
        if self.stopped.is_cancelled() {
            return;
        }
        let wake = state.queue.is_empty();
        state.queue.push_back(item);
        drop(state);
        if wake {
            self.wake.notify_one();
        }
    }

    pub(super) async fn take(&self) -> Vec<Item> {
        loop {
            {
                let mut state = self.state.lock().unwrap();
                let count = state.queue.len().min(64);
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

    // The connection can still drain admitted events. No command depends on it.
    pub(super) fn finish(&self) {
        self.stopped.cancel();
        self.wake.notify_one();
    }

    pub(super) fn stop(&self) {
        self.finish();
        let abandoned = std::mem::take(&mut *lock_unpoisoned(&self.state));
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
            .filter(|p| p.started.load(Ordering::Acquire))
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
        tokio::select! {
            _ = self.released.notified() => (),
            _ = client.delivery.stopped.cancelled() => (),
        }
        self.take()
    }
}

#[cfg(feature = "python")]
#[pyclass]
struct Done(Arc<Operation>);

#[cfg(feature = "python")]
#[pymethods]
impl Done {
    fn release(&self, py: Python<'_>) -> PyResult<bool> {
        let op = &self.0;
        if op.future.lock().unwrap().is_none() {
            op.release();
            return Ok(false);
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
type Batch = Vec<(&'static str, u64, String, Option<Done>)>;

#[cfg(feature = "python")]
fn encode(items: Vec<Item>) -> Batch {
    items
        .into_iter()
        .map(|item| match item {
            Item::Event(key, payload) => ("event", key, payload.to_string(), None),
            Item::End(key, reason) => ("end", key, reason.to_owned(), None),
            Item::Done(op) => ("done", 0, String::new(), Some(Done(op))),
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
}
