use super::*;
use crate::url_glob::UrlGlob;

pub(crate) struct Rule {
    id: u64,
    key: u64,
    page: Option<String>,
    glob: Option<UrlGlob>,
    times: Option<u64>,
    internal: bool,
    redirects: bool,
}

impl Rule {
    #[cfg(test)]
    pub(crate) fn all(id: u64) -> Self {
        Self {
            id,
            key: id,
            page: None,
            glob: None,
            times: None,
            internal: false,
            redirects: false,
        }
    }

    fn applies(&self, page: &str) -> bool {
        self.page.as_deref().is_none_or(|s| s == page) && self.times != Some(0)
    }
}

#[derive(Default)]
pub(crate) struct Router {
    pub(super) state: Mutex<State>,
    updates: tokio::sync::Mutex<()>,
}

#[derive(Default)]
pub(super) struct State {
    pub pages: HashMap<String, (Weak<PageInner>, Arc<CloseLifecycle>)>,
    pub runtime: Option<tokio::runtime::Handle>,
    pub port: Weak<delivery::Delivery>,
    pub retiring: bool,
    pub auth: Option<context_state::Auth>,
    pub closing: Arc<AtomicBool>,
    pub attempts: HashSet<(SessionKey, String, bool)>,
    pub pending: HashMap<u64, Pending>,
    // Keep interception enabled through the decision reply, including the last use.
    pub held: HashMap<u64, (Arc<str>, SessionKey, String)>,
    rules: Vec<Rule>,
    active: HashMap<(u64, u64), Arc<Invocation>>,
}

impl State {
    pub fn enabled(&self, page: &str) -> bool {
        self.rules.iter().any(|r| r.applies(page))
    }

    fn candidates(&self, page: &str, redirect: bool) -> Vec<u64> {
        // Pop from the back. A later registration cannot join this chain.
        let rules = self
            .rules
            .iter()
            .filter(|r| r.applies(page) && (!redirect || r.redirects));
        rules
            .clone()
            .filter(|r| r.page.is_none())
            .chain(rules.filter(|r| r.page.is_some()))
            .map(|r| r.id)
            .collect()
    }

    // The transport holds the event log here. Dropping a last PageInner under
    // that lock would re-enter the log from page teardown.
    pub fn live(&self, id: &str) -> bool {
        !self.closing.load(Ordering::Acquire)
            && self
                .pages
                .get(id)
                .is_some_and(|(_, life)| !life.is_closing_or_closed())
    }

    fn start(&mut self, id: u64) -> bool {
        let Some(rule) = self
            .rules
            .iter_mut()
            .find(|r| r.id == id && r.times != Some(0))
        else {
            return false;
        };
        if let Some(left) = &mut rule.times {
            *left -= 1;
            self.retiring |= *left == 0;
        }
        true
    }
}

impl Router {
    pub(crate) fn register(&self, rule: Rule) {
        self.state.lock().unwrap().rules.push(rule);
    }

    pub(crate) fn preflight(&self, owner: &Owner, id: u64, early: Option<bool>) -> bool {
        let mut state = self.state.lock().unwrap();
        let active = early.unwrap_or_else(|| state.enabled(&owner.page));
        if active && early.is_none() {
            state
                .held
                .insert(id, (owner.page.clone(), owner.key.clone(), String::new()));
        }
        active
    }

    pub(crate) fn enroll(
        &self,
        page: &Arc<PageInner>,
        auth: Option<context_state::Auth>,
        closing: Arc<AtomicBool>,
    ) -> bool {
        let mut state = self.state.lock().unwrap();
        state.pages.insert(
            page.session_id.clone(),
            (Arc::downgrade(page), page.lifecycle.clone()),
        );
        state.runtime = Some(page.browser.runtime.handle().clone());
        state.port = Arc::downgrade(&page.browser.client.delivery);
        state.auth = auth;
        state.closing = closing;
        state.enabled(&page.session_id)
    }

    pub(crate) fn enabled(&self, page: &str) -> bool {
        self.state.lock().unwrap().enabled(page)
    }

    pub(crate) fn detach(self: &Arc<Self>, session: &SessionKey) {
        let aliases = self
            .state
            .lock()
            .unwrap()
            .held
            .iter()
            .filter_map(|(&alias, (_, key, _))| (key == session).then_some(alias))
            .collect::<Vec<_>>();
        for alias in aliases {
            self.cancel(alias);
        }
    }

    pub(crate) fn close(&self, page: &str) {
        let mut state = self.state.lock().unwrap();
        state.pages.remove(page);
        state.rules.retain(|r| r.page.as_deref() != Some(page));
        state.pending.retain(|_, p| &*p.page != page);
        state.held.retain(|_, (id, _, _)| &**id != page);
        state.attempts.retain(|(key, _, _)| &*key.id != page);
    }

    pub(super) async fn refresh(&self) -> RwResult<()> {
        let _update = self.updates.lock().await;
        let pages = {
            let mut state = self.state.lock().unwrap();
            state.retiring = state.held.values().any(|(p, _, _)| !state.enabled(p));
            state
                .pages
                .iter()
                .map(|(id, (page, _))| {
                    let enabled = state.enabled(id)
                        || (state.auth.is_none()
                            && state.held.values().any(|(p, _, _)| &**p == id));
                    (page.clone(), enabled, state.auth.is_some())
                })
                .collect::<Vec<_>>()
        };
        let mut commands = Vec::new();
        for (page, enabled, auth) in pages {
            if let Some(page) = page.upgrade() {
                commands.extend(page.queue_fetch(enabled, auth));
            }
        }
        let mut error = None;
        for command in commands {
            let result = match command {
                Ok(cmd) => cmd.wait().await.map(|_| ()),
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                if !gone(&e) {
                    error.get_or_insert(e);
                }
            }
        }
        error.map_or(Ok(()), Err)
    }

    pub(super) fn advance(self: &Arc<Self>, alias: u64) {
        let mut state = self.state.lock().unwrap();
        let Some(mut p) = state.pending.remove(&alias) else {
            return;
        };
        if !state.live(&p.page) {
            return;
        }
        let Some(port) = state.port.upgrade() else {
            return;
        };
        let Some(handle) = &p.handle else { return };
        let url = p.plan["url"].as_str().unwrap_or(&p.url);
        while let Some(id) = p.candidates.pop() {
            let Some(rule) = state
                .rules
                .iter()
                .find(|r| r.id == id && r.applies(&p.page))
            else {
                continue;
            };
            if rule.glob.as_ref().is_some_and(|g| !g.is_match(url)) {
                continue;
            }
            let offer = Offer {
                id,
                alias,
                page_key: p.page_key,
                router: self.clone(),
                handle: handle.clone(),
                invocation: Arc::default(),
                internal: rule.internal,
            };
            let key = rule.key;
            state.pending.insert(alias, p);
            drop(state);
            port.push(delivery::Item::Route(key, Box::new(offer)));
            return;
        }
        drop(state);
        self.automatic(alias, p, "exhausted", Value::Null);
    }

    pub(super) fn joined(self: &Arc<Self>, alias: u64, handle: Option<NetworkHandle>) {
        let (preflight, headers) = handle
            .as_ref()
            .map(NetworkHandle::route_info)
            .unwrap_or_default();
        let mut state = self.state.lock().unwrap();
        let Some(mut p) = state.pending.remove(&alias) else {
            return;
        };
        if let Some(h) = handle.as_ref().filter(|_| preflight.is_some()) {
            state.held.remove(&h.id);
        }
        let active = state.enabled(&p.page);
        let favicon = active && url_without_fragment(&p.url).ends_with("/favicon.ico");
        if preflight.is_some() || favicon || handle.as_ref().is_none_or(|h| h.kind.is_none()) {
            drop(state);
            let action = if preflight == Some(true) {
                "preflight"
            } else if favicon {
                "favicon"
            } else {
                "continue"
            };
            self.automatic(alias, p, action, Value::Null);
            return;
        }
        p.redirect |= handle.as_ref().is_some_and(|h| h.previous.is_some());
        p.handle = handle;
        if let Some(headers) = headers {
            p.plan["headers"] = headers;
        }
        p.candidates = state.candidates(&p.page, p.redirect);
        state.pending.insert(alias, p);
        drop(state);
        self.advance(alias);
    }

    pub(crate) async fn remove(
        self: &Arc<Self>,
        ids: &[u64],
        behavior: &str,
        current: Option<u64>,
    ) -> RwResult<()> {
        let mut waits = Vec::new();
        let mut failed = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            state.rules.retain(|r| !ids.contains(&r.id));
            let abandoned = state
                .pending
                .iter()
                .filter_map(|(&alias, p)| p.failed.filter(|id| ids.contains(id)).map(|_| alias))
                .collect::<Vec<_>>();
            for alias in abandoned {
                failed.push((alias, state.pending.remove(&alias).unwrap()));
            }
            for (&(alias, id), active) in &state.active {
                if ids.contains(&id) {
                    if behavior == "ignoreErrors" {
                        active.ignore.store(true, Ordering::Release);
                    } else if behavior == "wait" && current != Some(alias) {
                        waits.push(active.clone());
                    }
                }
            }
        }
        for (alias, pause) in failed {
            self.automatic(alias, pause, "abort", json!({"errorReason":"Failed"}));
        }
        for active in waits {
            active.done.cancelled().await;
        }
        self.refresh().await
    }
}

#[derive(Default)]
struct Invocation {
    used: AtomicBool,
    ignore: AtomicBool,
    done: CancelToken,
}

#[derive(Clone)]
#[cfg_attr(feature = "python", pyclass(name = "_RouteOffer"))]
pub(crate) struct Offer {
    pub(crate) id: u64,
    pub(crate) page_key: u64,
    pub(crate) handle: NetworkHandle,
    router: Arc<Router>,
    alias: u64,
    invocation: Arc<Invocation>,
    internal: bool,
}

impl Offer {
    pub(crate) fn accept(&self, matches: bool) -> bool {
        let mut state = self.router.state.lock().unwrap();
        if !state.pending.contains_key(&self.alias) || !state.live(&self.handle.page) {
            return false;
        }
        if !matches || !state.start(self.id) {
            drop(state);
            self.router.advance(self.alias);
            return false;
        }
        // Expiring a context rule can leave other pages with no registrations.
        if state.retiring && state.pages.len() > 1 && !state.enabled(&self.handle.page) {
            if let Some(runtime) = &state.runtime {
                let router = self.router.clone();
                runtime.spawn(async move {
                    let _ = router.refresh().await;
                });
            }
        }
        state
            .active
            .insert((self.alias, self.id), self.invocation.clone());
        drop(state);
        self.handle.route_plan(&Value::Null);
        true
    }

    pub(crate) fn decide(&self, action: &str, args: Value, timeout: Duration) -> RwResult<()> {
        if self.invocation.used.swap(true, Ordering::AcqRel) {
            return Err(RwError::Message("Route is already handled!".into()));
        }
        let mut state = self.router.state.lock().unwrap();
        if !state.live(&self.handle.page) {
            return Ok(());
        }
        let Some(p) = state.pending.get(&self.alias) else {
            return Ok(());
        };
        if let Some(url) = args["url"].as_str() {
            if let Err(e) = validate(&p.url, url) {
                self.invocation.used.store(false, Ordering::Release);
                return Err(e);
            }
        }
        let Some(page) = state.pages[&*p.page].0.upgrade() else {
            return Ok(());
        };
        let mut p = state.pending.remove(&self.alias).unwrap();
        drop(state);
        p.internal = self.internal;
        if matches!(action, "continue" | "fallback") {
            if let Value::Object(delta) = args {
                p.plan.as_object_mut().unwrap().extend(delta);
            }
            self.handle.route_plan(&p.plan);
            if action == "fallback" {
                let mut state = self.router.state.lock().unwrap();
                if !state.held.contains_key(&self.alias) {
                    return Ok(());
                }
                state.pending.insert(self.alias, p);
                drop(state);
                self.router.advance(self.alias);
                return Ok(());
            }
            page.browser.block_internal(self.router.send(
                self.alias,
                p,
                action,
                Value::Null,
                timeout,
            ))
        } else {
            page.browser
                .block_internal(self.router.send(self.alias, p, action, args, timeout))
        }
    }

    pub(crate) fn complete(&self, failed: bool) -> (bool, bool) {
        let mut state = self.router.state.lock().unwrap();
        state.active.remove(&(self.alias, self.id));
        let report = !self.invocation.ignore.load(Ordering::Acquire);
        let last = !failed
            && !state.active.keys().any(|(_, id)| *id == self.id)
            && state
                .rules
                .iter()
                .any(|r| r.id == self.id && r.times == Some(0));
        if last {
            state.rules.retain(|r| r.id != self.id);
        }
        if failed && !self.invocation.used.swap(true, Ordering::AcqRel) {
            // A failed handler leaves navigation pending until its own timeout.
            // Cleanup reports the exception and releases any surviving pause.
            if state.rules.iter().any(|r| r.id == self.id) {
                if let Some(p) = state.pending.get_mut(&self.alias) {
                    p.failed = Some(self.id);
                }
            } else if let Some(p) = state.pending.remove(&self.alias) {
                drop(state);
                self.router
                    .automatic(self.alias, p, "abort", json!({"errorReason":"Failed"}));
            }
        }
        self.invocation.done.cancel();
        (report, last)
    }
}

#[cfg(feature = "python")]
#[pymethods]
impl Offer {
    #[getter]
    fn token(&self) -> u64 {
        self.alias
    }

    #[getter]
    fn handled(&self) -> bool {
        self.invocation.used.load(Ordering::Acquire)
    }

    #[getter]
    fn ignored(&self) -> bool {
        self.invocation.ignore.load(Ordering::Acquire)
    }

    fn begin(&self, matches: bool) -> bool {
        self.accept(matches)
    }

    fn decision(&self, action: &str, args: &str, timeout: f64) -> PyResult<()> {
        let args = serde_json::from_str(args).map_err(|e| PyValueError::new_err(e.to_string()))?;
        self.decide(action, args, BrowserInner::command_timeout(Some(timeout)))
            .map_err(py_err)
    }

    fn finish(&self, failed: bool) -> (bool, bool) {
        self.complete(failed)
    }
}

#[cfg(feature = "python")]
#[pyclass(name = "_RouteRegistry")]
pub(crate) struct Registry {
    browser: Arc<BrowserInner>,
    router: Arc<Router>,
    page: Option<String>,
}

#[cfg(feature = "python")]
pub(crate) fn registry(
    browser: &Arc<BrowserInner>,
    context: &Option<String>,
    page: Option<String>,
) -> PyResult<Registry> {
    let state = browser.state();
    let ctx = state
        .contexts
        .get(context)
        .ok_or_else(|| py_err(RwError::TargetClosed(TargetClosedKind::Context)))?;
    Ok(Registry {
        browser: browser.clone(),
        router: ctx.routes.clone(),
        page,
    })
}

#[cfg(feature = "python")]
#[pymethods]
impl Registry {
    fn next_id(&self) -> u64 {
        self.browser.client.delivery.object()
    }

    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (id, key, pattern, base, times, internal, redirects))]
    fn add(
        &self,
        id: u64,
        key: u64,
        pattern: Option<&str>,
        base: Option<&str>,
        times: Option<u64>,
        internal: bool,
        redirects: bool,
    ) -> PyResult<()> {
        let glob = pattern
            .map(|s| UrlGlob::new(s, base, false))
            .transpose()
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        self.router.register(Rule {
            id,
            key,
            page: self.page.clone(),
            glob,
            times,
            internal,
            redirects,
        });
        if let Err(e) = self.browser.block_internal(self.router.refresh()) {
            let _ = self
                .browser
                .block_internal(self.router.remove(&[id], "default", None));
            return Err(py_err(e));
        }
        Ok(())
    }

    #[pyo3(signature = (ids, behavior, current=None))]
    fn remove(&self, ids: Vec<u64>, behavior: &str, current: Option<u64>) -> PyResult<()> {
        self.browser
            .block_internal(self.router.remove(&ids, behavior, current))
            .map_err(py_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_order_expiry_and_removal() {
        let mut state = State::default();
        for (id, page) in [
            (1, Some("p")),
            (2, None),
            (3, Some("p")),
            (4, Some("other")),
        ] {
            state.rules.push(Rule {
                id,
                key: id,
                page: page.map(str::to_owned),
                glob: None,
                times: (id == 3).then_some(1),
                internal: false,
                redirects: false,
            });
        }
        assert_eq!(state.candidates("p", false), [2, 1, 3]);
        assert!(state.start(3));
        assert!(!state.start(3));
        state.rules.retain(|r| r.id != 1);
        assert!(!state.start(1));
        assert_eq!(state.candidates("p", false), [2]);
        assert!(state.candidates("p", true).is_empty());
    }
}
