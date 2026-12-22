use super::*;
use futures_util::future::{abortable, AbortHandle};

pub(super) struct NewTargets<T> {
    name: &'static str,
    results: tokio::sync::Mutex<mpsc::UnboundedReceiver<RwResult<T>>>,
    reader: SpawnedTaskAbortGuard,
}

impl<T: Send + 'static> NewTargets<T> {
    pub(super) fn start<F>(
        browser: &Arc<BrowserInner>,
        name: &'static str,
        matches: impl Fn(&Value) -> bool + Send + 'static,
        setup: impl Fn(Arc<BrowserInner>, String, Value, Duration) -> F + Send + 'static,
    ) -> Self
    where
        F: Future<Output = RwResult<T>> + Send + 'static,
    {
        let (mut events, mut cursor) = browser.client.subscribe_with_cursor();
        let mut alive = browser.client.alive_tx.subscribe();
        let (tx, results) = mpsc::unbounded_channel();
        let runtime = browser.runtime.handle();
        let browser = Arc::clone(browser);
        let task = runtime.spawn(async move {
            // Only a creation seen by this waiter makes a later change eligible.
            let mut targets: HashMap<String, Option<AbortHandle>> = HashMap::new();
            let mut setups = FuturesUnordered::new();
            let mut checks = FuturesUnordered::new();
            let mut failures: HashMap<String, RwError> = HashMap::new();
            let mut ready: Option<(String, RwResult<T>)> = None;
            let mut ahead: usize = 0;
            let mut replay = VecDeque::new();
            if !*alive.borrow() {
                return;
            }
            loop {
                if ahead == 0 {
                    if let Some((id, result)) = ready.take() {
                        if targets.contains_key(&id) && tx.send(result).is_err() {
                            return;
                        }
                    }
                }
                // A biased select yields the whole task at budget exhaustion. Give
                // setups a turn on resume, then drain events already ahead of the result.
                let turn = ready.is_none() && !tokio::task::coop::has_budget_remaining();
                let mut event = tokio::select! {
                    biased;
                    _ = alive.changed() => break,
                    event = async {
                        match replay.pop_front() {
                            Some(event) => Ok(event),
                            None => events.recv().await,
                        }
                    }, if !turn => match event {
                        Ok(event) => event,
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            let end = cursor.saturating_add(n);
                            let log = browser.client.event_log.lock().unwrap();
                            if cursor < log.oldest_seq() {
                                let _ = tx.send(Err(RwError::Message("CDP event log overflow".into())));
                            }
                            replay.extend(log.entries_between(cursor.max(log.oldest_seq()), end)
                                .into_iter().map(|(_, event)| event));
                            ahead = ahead.saturating_sub((n as usize).saturating_sub(replay.len()));
                            cursor = end;
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    Some((id, exists)) = checks.next(), if ready.is_none() => {
                        if let Some(error) = failures.remove(&id) {
                            if exists {
                                ready = Some((id, Err(error)));
                                ahead = replay.len() + events.len();
                            }
                        }
                        continue;
                    }
                    Some(done) = setups.next(), if ready.is_none() => {
                        let Ok((id, result, deadline)): Result<(String, RwResult<T>, _), _> = done
                        else { continue };
                        match result {
                            Err(error) if !matches!(error, RwError::Timeout(_)) => {
                                failures.insert(id.clone(), error);
                                checks.push(target_exists(Arc::clone(&browser.client), id, deadline));
                                continue;
                            }
                            Err(RwError::Timeout(ms)) => {
                                let message = format!("{name} setup exceeded its {ms} ms limit");
                                ready = Some((id, Err(RwError::Message(message))));
                            }
                            result => ready = Some((id, result)),
                        }
                        ahead = replay.len() + events.len();
                        continue;
                    }
                    _ = std::future::ready(()), if turn => continue,
                };
                ahead = ahead.saturating_sub(1);
                if let Some(sequence) = cdp_event_sequence(&event) {
                    cursor = cursor.max(sequence.saturating_add(1));
                }
                let method = event["method"].as_str().unwrap_or_default();
                if method == "Target.targetDestroyed" {
                    if let Some(id) = event["params"]["targetId"].as_str() {
                        failures.remove(id);
                        if let Some(Some(handle)) = targets.remove(id) {
                            handle.abort();
                        }
                    }
                    continue;
                }
                if !matches!(method, "Target.targetCreated" | "Target.targetInfoChanged") {
                    continue;
                }
                let info = &event["params"]["targetInfo"];
                let Some(id) = info["targetId"].as_str() else {
                    if matches(info) {
                        let message = format!("{name} target did not include targetId");
                        let _ = tx.send(Err(RwError::Message(message)));
                    }
                    continue;
                };
                if method == "Target.targetCreated" {
                    targets.entry(id.to_owned()).or_default();
                }
                let Some(slot @ None) = targets.get_mut(id) else { continue };
                if !matches(info) {
                    continue;
                }
                let id = id.to_owned();
                let limit = BrowserInner::command_timeout(None);
                let info = event["params"]["targetInfo"].take();
                let attach = setup(Arc::clone(&browser), id.clone(), info, limit);
                let (future, handle) = abortable(async move {
                    let deadline = tokio::time::Instant::now() + limit;
                    let result = tokio::time::timeout_at(deadline, attach)
                        .await
                        .unwrap_or_else(|_| Err(RwError::Timeout(limit.as_millis() as u64)));
                    (id, result, deadline)
                });
                *slot = Some(handle);
                setups.push(future);
            }
            // Disconnect during an existence check cannot disprove the original failure.
            if let Some((_, Err(error))) = ready {
                let _ = tx.send(Err(error));
            }
            for error in failures.into_values() {
                let _ = tx.send(Err(error));
            }
        });
        Self {
            name,
            results: tokio::sync::Mutex::new(results),
            reader: SpawnedTaskAbortGuard(task.abort_handle()),
        }
    }

    pub(super) async fn wait(&self, timeout: Duration) -> RwResult<T> {
        let mut results = self
            .results
            .try_lock()
            .map_err(|_| RwError::Message(format!("{} waiter is already waiting", self.name)))?;
        tokio::time::timeout(timeout, results.recv())
            .await
            .map_err(|_| RwError::Timeout(timeout.as_millis() as u64))?
            .ok_or(RwError::Disconnected)?
    }

    pub(super) async fn close(&self) {
        self.reader.0.abort();
        let mut results = self.results.lock().await;
        // Only the reader holds the sender. Drain through its shutdown.
        while results.recv().await.is_some() {}
    }

    pub(super) fn closed(&self) -> bool {
        self.results
            .try_lock()
            .is_ok_and(|rx| rx.is_closed() && rx.is_empty())
    }
}

async fn target_exists(
    client: Arc<CdpClient>,
    id: String,
    deadline: tokio::time::Instant,
) -> (String, bool) {
    let timeout = deadline.saturating_duration_since(tokio::time::Instant::now());
    let params = json!({ "targetId": id });
    let reply = client
        .send("Target.getTargetInfo", params, None, timeout)
        .await;
    let gone = matches!(reply, Err(RwError::Cdp { message, .. })
        if message.contains("No target with given id") || message.contains("No target found for targetId"));
    (id, !gone)
}
