use super::*;

pub(super) mod any;

// A navigation may leave a live context in a renderer that no longer answers.
// Listen before submitting work, including while creating a lazy utility world.
pub(super) async fn stalled(
    page: &PageInner,
    id: &str,
    session: &str,
    cursor: u64,
) -> RwResult<()> {
    loop {
        let change = {
            let mut log = page.browser.client.event_log.lock().unwrap();
            if log.active_dialogs.contains_key(session)
                || log.active_dialogs.contains_key(&page.session_id)
            {
                return Ok(());
            }
            let docs = log.documents.page(&page.session_id)?;
            if docs.local_frame_revision(id, session).is_none()
                || docs.evaluation_stalled(id, &docs.main_frame, cursor)
            {
                return Ok(());
            }
            docs.changed.clone().notified_owned()
        };
        change.await;
    }
}

#[derive(Clone)]
struct Owner {
    child: String,
    parent: String,
    session: String,
    generation: Option<u64>,
    backend: Option<i64>,
    visible: Option<bool>,
}

#[derive(Clone, Default)]
pub(super) struct FrameChain {
    owners: Vec<Owner>,
    current: Option<Arc<dyn Fn(&PageDocuments) -> bool + Send + Sync>>,
    pub(super) root: Option<Value>,
    pub(super) missing: bool,
    pub(super) any_frame: bool,
    pub(super) main_world: bool,
}

impl FrameChain {
    pub(super) fn pin(
        docs: &PageDocuments,
        state: &PageFrameState,
        frame: &str,
        session: &str,
    ) -> RwResult<Self> {
        let mut owners = Vec::new();
        let mut child = frame;
        while let Some(parent) = docs.parent(child) {
            owners.push(Owner {
                child: child.into(),
                parent: parent.into(),
                session: docs
                    .session(parent)
                    .ok_or(RwError::FrameOwnershipChanged)?
                    .into(),
                generation: state.frame_attachment_generations.get(parent).copied(),
                backend: None,
                visible: None,
            });
            child = parent;
        }
        Ok(Self {
            owners,
            current: Some(Arc::new(docs.pin_documents(frame, session)?)),
            ..Self::default()
        })
    }

    pub(super) fn framed(&self) -> bool {
        self.missing || !self.owners.is_empty()
    }

    async fn while_current<T>(
        &self,
        page: &PageInner,
        operation: impl Future<Output = RwResult<T>>,
    ) -> RwResult<T> {
        page.until_scope_end(None, false, Some(self), std::pin::pin!(operation))
            .await
    }

    pub(super) fn current(&self, docs: &PageDocuments) -> bool {
        self.current.as_ref().is_none_or(|check| check(docs))
    }
}

impl LocatorSessionResolution {
    pub(super) fn owns_chain(&self, state: &PageFrameState) -> bool {
        // A sibling can attach while this document is still current.
        let current = |id: &str, session: &str, generation: Option<u64>| {
            state.frame_attachment_generations.get(id).copied() == generation
                && !state.frame_session_errors.contains_key(id)
                && (generation.is_none()
                    || state.frame_sessions.get(id).is_some_and(|s| s == session))
                && (session == state.main_session_id || state.page.routable(session))
        };
        current(&self.frame_id, &self.session_id, self.attachment_generation)
            && self
                .chain
                .owners
                .iter()
                .all(|o| current(&o.parent, &o.session, o.generation))
    }

    pub(super) fn has_local_owner(&self) -> bool {
        self.chain
            .owners
            .first()
            .is_some_and(|owner| owner.session == self.session_id)
    }

    pub(super) fn check(&self, page: &PageInner) -> RwResult<()> {
        page.check_route(&self.session_id)?;
        if !locator_resolution_ownership_is_current(page, self) {
            return Err(RwError::FrameOwnershipChanged);
        }
        Ok(())
    }

    pub(super) async fn owners_hidden(
        &self,
        page: &PageInner,
        deadline: OperationDeadline,
    ) -> RwResult<bool> {
        if self.chain.owners.iter().all(|o| o.visible.is_some()) {
            return Ok(self.chain.owners.iter().any(|o| o.visible == Some(false)));
        }
        Ok(self.owner_layout(page, false, deadline).await?.hidden)
    }

    pub(super) async fn owner_layout(
        &self,
        page: &PageInner,
        scroll: bool,
        deadline: OperationDeadline,
    ) -> RwResult<Layout> {
        if self.chain.owners.is_empty() {
            self.check(page)?;
            return Ok(Layout::default());
        }
        let read = self.measure_owners(page, scroll, deadline);
        self.chain.while_current(page, read).await
    }

    async fn measure_owners(
        &self,
        page: &PageInner,
        scroll: bool,
        deadline: OperationDeadline,
    ) -> RwResult<Layout> {
        let mut layout = Layout::default();
        let mut outside_target = false;
        for owner in &self.chain.owners {
            self.check(page)?;
            let client = &page.browser.client;
            let mut temp = TemporaryObjects::new(client, &owner.session);
            let node = owner
                .node(page, false, Some(temp.group()), deadline)
                .await?;
            self.check(page)?;
            let reply = client
                .send(
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId":node["objectId"], "functionDeclaration":OWNER_LAYOUT,
                        "arguments":[{"value":scroll}], "returnByValue":true
                    }),
                    Some(&owner.session),
                    deadline.remaining()?,
                )
                .await?;
            let value =
                &check_evaluation_reply(client, &owner.session, &reply, ExceptionStack::Raw)?
                    ["value"];
            let number = |key: &str| value[key].as_f64().ok_or(RwError::FrameOwnershipChanged);
            layout.x += number("x")?;
            layout.y += number("y")?;
            layout.hidden |= value["visible"] != true;
            layout.scroll_x = number("scrollX")?;
            layout.scroll_y = number("scrollY")?;
            outside_target |= owner.session != self.session_id;
            if outside_target {
                layout.page_x += number("x")?;
                layout.page_y += number("y")?;
            }
        }
        self.check(page)?;
        Ok(layout)
    }
}

#[derive(Default)]
pub(super) struct Layout {
    pub x: f64,
    pub y: f64,
    pub page_x: f64,
    pub page_y: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub hidden: bool,
}

const OWNER_LAYOUT: &str = r#"function(scroll) {
  if (!this.isConnected || this.ownerDocument !== document) return null;
  if (scroll) this.scrollIntoView({block:'nearest', inline:'nearest', behavior:'instant'});
  const b = this.getBoundingClientRect(), s = getComputedStyle(this);
  return {x:b.x + this.clientLeft + (parseFloat(s.paddingLeft)||0),
          y:b.y + this.clientTop + (parseFloat(s.paddingTop)||0),
          visible:s.visibility === 'visible' && b.width > 0 && b.height > 0, scrollX, scrollY};
}"#;

impl Owner {
    async fn node(
        &self,
        page: &PageInner,
        main: bool,
        group: Option<&str>,
        deadline: OperationDeadline,
    ) -> RwResult<Value> {
        let client = &page.browser.client;
        let session = &self.session;
        page.check_route(session)?;
        let backend = match self.backend {
            Some(id) => id,
            None => client
                .send(
                    "DOM.getFrameOwner",
                    json!({"frameId":self.child}),
                    Some(session),
                    deadline.remaining()?,
                )
                .await?["backendNodeId"]
                .as_i64()
                .ok_or(RwError::FrameOwnershipChanged)?,
        };
        let mut params = json!({"backendNodeId":backend});
        if let Some(group) = group {
            params["objectGroup"] = json!(group);
        }
        let kind = if main {
            WorldKind::Main
        } else {
            WorldKind::Utility
        };
        let (_, context) =
            selector_world(page, session, Some(&self.parent), Some(kind), deadline).await?;
        if let Some(context) = context {
            params["executionContextId"] = context;
        }
        page.check_route(session)?;
        let mut reply = client
            .send(
                "DOM.resolveNode",
                params,
                Some(session),
                deadline.remaining()?,
            )
            .await?;
        let mut node = reply["object"].take();
        if !node["objectId"].is_string() {
            return Err(RwError::FrameOwnershipChanged);
        }
        node["backendNodeId"] = json!(backend);
        node["__rustwright_session_id"] = json!(session);
        node["__rustwright_frame_id"] = json!(self.parent);
        Ok(node)
    }
}

#[cfg(feature = "python")]
pub(super) async fn frame_element(
    page: &Arc<PageInner>,
    id: &str,
    deadline: OperationDeadline,
) -> RwResult<String> {
    let route = page.resolve_frame(Some(id), deadline, false).await?;
    let owner = route.chain.owners.first().ok_or(RwError::FrameDetached)?;
    let node = route
        .chain
        .while_current(page, owner.node(page, true, None, deadline))
        .await?;
    if let Err(error) = route.check(page) {
        page.browser
            .client
            .release_object(&owner.session, node["objectId"].as_str().unwrap().into());
        return Err(error);
    }
    Ok(node.to_string())
}

impl std::fmt::Debug for FrameChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameChain")
            .field("depth", &self.owners.len())
            .field("missing", &self.missing)
            .finish()
    }
}

#[cfg(test)]
pub(super) async fn resolve_locator_session(
    page: Arc<PageInner>,
    wire: &str,
    deadline: OperationDeadline,
) -> RwResult<LocatorSessionResolution> {
    resolve_selector(page, wire, deadline, false).await
}

pub(super) fn resolve_selector(
    page: Arc<PageInner>,
    wire: &str,
    deadline: OperationDeadline,
    visibility: bool,
) -> impl Future<Output = RwResult<LocatorSessionResolution>> + '_ {
    // Keep the complete walk, including retries, out of the caller's future.
    Box::pin(async move {
        let spec = selector::lowered(wire)?;
        for attempt in 0..=LOCATOR_RESOLUTION_RERESOLVE_LIMIT {
            let walk = std::pin::pin!(async {
                if spec["any_frame"] == true {
                    return Box::pin(any::resolve(&page, &spec, deadline)).await;
                }
                let route = starting_route(&page, &spec, deadline).await?;
                resolve_chain(&page, &spec, route, deadline, visibility, None).await
            });
            let result = tokio::time::timeout_at(
                deadline.at,
                page.until_frame_end(spec["start"].as_str(), walk),
            )
            .await
            .map_err(|_| locator_wait_timeout(deadline.timeout))?;
            match result {
                Err(error)
                    if attempt < LOCATOR_RESOLUTION_RERESOLVE_LIMIT
                        && selector::engine_world(&spec).is_none()
                        && (EvaluationKind::EngineRead.can_retry(&error)
                            || stale_evaluation_object(&error)) =>
                {
                    #[cfg(test)]
                    page.frame_state
                        .lock()
                        .unwrap()
                        .record_locator_resolution_reresolve();
                    if !matches!(error, RwError::FrameOwnershipChanged) {
                        page.frame_state
                            .lock()
                            .unwrap()
                            .mark_frame_cache_dirty(&page.session_id);
                        let refresh = ensure_frame_tree_session_after_reconcile(
                            &page,
                            &page.session_id,
                            deadline,
                            deadline.remaining()?,
                        );
                        page.until_frame_end(spec["start"].as_str(), std::pin::pin!(refresh))
                            .await?;
                    }
                }
                result => return result.map_err(|e| normalize_timeout(e, deadline)),
            }
        }
        unreachable!()
    })
}

pub(super) async fn resolve_locator_action_session(
    page: Arc<PageInner>,
    wire: &str,
    deadline: OperationDeadline,
) -> RwResult<LocatorSessionResolution> {
    let mut route = resolve_selector(page, wire, deadline, false).await?;
    route.chain.main_world = false;
    Ok(route)
}

async fn starting_route(
    page: &Arc<PageInner>,
    spec: &Value,
    deadline: OperationDeadline,
) -> RwResult<LocatorSessionResolution> {
    let mut route = page
        .resolve_frame(spec["start"].as_str(), deadline, false)
        .await?;
    route.chain.main_world = spec["start"].is_null();
    if let Some(root) = spec.get("root") {
        if root["subtype"] != "node" || !root["objectId"].is_string() {
            return Err(RwError::InvalidInput("Expected an element handle".into()));
        }
        if root["__rustwright_frame_id"]
            .as_str()
            .is_some_and(|id| id != route.frame_id)
        {
            return Err(RwError::FrameDetached);
        }
        route.chain.root = Some(root.clone());
    }
    Ok(route)
}

async fn resolve_chain(
    page: &Arc<PageInner>,
    spec: &Value,
    mut route: LocatorSessionResolution,
    deadline: OperationDeadline,
    visibility: bool,
    candidates: Option<&HashMap<String, LocatorSessionResolution>>,
) -> RwResult<LocatorSessionResolution> {
    let mut part = spec;
    loop {
        if let Some(id) = aria::reference_frame(page, part)? {
            if route.frame_id != id {
                if let Some(routes) = candidates {
                    let Some(target) = routes.get(&id) else {
                        route.chain.missing = true;
                        break;
                    };
                    route = target.clone();
                } else if spec.get("start").is_some() || !std::ptr::eq(part, spec) {
                    return Err(RwError::InvalidSelector(
                        "Reference belongs to another frame".into(),
                    ));
                } else {
                    route = page.resolve_frame(Some(&id), deadline, false).await?;
                }
            }
        }
        if part["kind"] != "frame" {
            break;
        }
        let lookup = route.chain.while_current(
            page,
            describe_owner(page, &route, part, deadline, visibility),
        );
        let found = if candidates.is_some() {
            any::responsive(page, &route, lookup).await?.flatten()
        } else {
            lookup.await?
        };
        let Some((id, backend, visible)) = found else {
            route.chain.missing = true;
            break;
        };
        route.check(page)?;
        if let Some(routes) = candidates {
            let Some(child) = routes.get(&id).filter(|child| {
                child
                    .chain
                    .owners
                    .first()
                    .is_some_and(|o| o.parent == route.frame_id)
            }) else {
                route.chain.missing = true;
                break;
            };
            route = child.clone();
            route.chain.owners[0].backend = backend;
            part = &part["inner"];
            continue;
        }
        if !known_child(page, &id, &route, deadline).await? {
            route.chain.missing = true;
            break;
        }
        let resolve = page.resolve_frame(Some(&id), deadline, false);
        let mut child = match route.chain.while_current(page, resolve).await {
            Ok(route) => route,
            Err(RwError::FrameDetached) => {
                route.chain.missing = true;
                break;
            }
            Err(error) => return Err(error),
        };
        route.check(page)?;
        let owner = child
            .chain
            .owners
            .first_mut()
            .filter(|o| o.parent == route.frame_id && o.session == route.session_id)
            .ok_or(RwError::FrameOwnershipChanged)?;
        owner.backend = backend;
        owner.visible = visible;
        for (link, previous) in child
            .chain
            .owners
            .iter_mut()
            .skip(1)
            .zip(&route.chain.owners)
        {
            link.backend = previous.backend;
            link.visible = previous.visible;
        }
        route = child;
        part = &part["inner"];
    }
    let mut query = if route.chain.missing {
        json!({"kind":"return-empty"})
    } else {
        part.clone()
    };
    if let Some(map) = query.as_object_mut() {
        map.remove("start");
        map.remove("root");
        if candidates.is_some() {
            map.remove("any_frame");
            map.remove("relaxed");
        }
    }
    route.locator_json = query.to_string();
    Ok(route)
}

// The parent can navigate while Chrome is attaching a child session.
async fn known_child(
    page: &Arc<PageInner>,
    id: &str,
    parent: &LocatorSessionResolution,
    deadline: OperationDeadline,
) -> RwResult<bool> {
    let session = &parent.session_id;
    let attach_until = deadline
        .at
        .min(tokio::time::Instant::now() + Duration::from_millis(20));
    loop {
        let change = {
            let mut log = page.browser.client.event_log.lock().unwrap();
            let docs = log.documents.page(&page.session_id)?;
            if !parent.chain.current(docs) {
                return Err(RwError::FrameOwnershipChanged);
            }
            if !docs.detached(id) {
                if docs.parent(id) != Some(parent.frame_id.as_str()) {
                    return Err(RwError::FrameOwnershipChanged);
                }
                if docs.confirmed_local(id, session) {
                    return Ok(true);
                }
                break;
            }
            docs.changed.clone().notified_owned()
        };
        if tokio::time::Instant::now() >= attach_until
            || tokio::time::timeout_at(attach_until, change).await.is_err()
        {
            return Ok(false);
        }
    }
    if frame_session_for_frame(page, id, Some(session))?.is_some() {
        return Ok(true);
    }
    let wait = wait_for_frame_session(page, id, Some(session), None, deadline);
    match parent.chain.while_current(page, wait).await {
        Ok(session) => Ok(session.is_some()),
        Err(RwError::FrameDetached) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn describe_owner(
    page: &PageInner,
    route: &LocatorSessionResolution,
    part: &Value,
    deadline: OperationDeadline,
    visibility: bool,
) -> RwResult<Option<(String, Option<i64>, Option<bool>)>> {
    let client = &page.browser.client;
    let session = &route.session_id;
    let label = part["frame_selector"].as_str().unwrap_or("iframe,frame");
    let owner = part
        .get("frame_selector_spec")
        .cloned()
        .unwrap_or_else(|| json!({"kind":"css","selector":label}));
    let strict = part["frame_strict"] == true;
    let body = format!(
        r#"
if ({strict} && matches.length > 1) return matches.length;
if (!el || !el.isConnected) return null;
if (!['IFRAME', 'FRAME'].includes(el.tagName.toUpperCase()))
  throw new Error('Selector ' + {} + ' resolved to ' + String(el.outerHTML).slice(0,160) + ', <iframe> was expected');
return el;"#,
        json!(json!(label).to_string())
    );
    let mut lookup = route.clone();
    lookup.locator_json = owner.to_string();
    let mut temp = TemporaryObjects::new(client, session);
    let script = lookup.node_script(0, &body);
    let remote =
        evaluate_handle_locator_resolution(page, &lookup, script, Some(temp.group()), deadline)
            .await;
    if matches!(
        remote,
        Err(RwError::Cdp { .. } | RwError::FrameOwnershipChanged)
    ) {
        temp.group = None;
    }
    let remote = remote?;
    let Some(object) = remote["objectId"].as_str() else {
        if route.chain.root.is_none() {
            temp.group = None;
        }
        if let Some(count) = remote["value"].as_u64().filter(|&n| n > 1) {
            return Err(frame_strict_violation_error(label, count));
        }
        return Ok(None);
    };
    let describe = client.send(
        "DOM.describeNode",
        json!({"objectId":object,"depth":0}),
        Some(session),
        deadline.remaining()?,
    );
    let measure = async {
        if !visibility {
            return Ok::<_, RwError>(None);
        }
        let reply = client
            .send(
                "Runtime.callFunctionOn",
                json!({"objectId":object,
            "functionDeclaration":OWNER_LAYOUT,"returnByValue":true}),
                Some(session),
                deadline.remaining()?,
            )
            .await?;
        Ok(Some(
            check_evaluation_reply(client, session, &reply, ExceptionStack::Raw)?["value"]
                ["visible"]
                == true,
        ))
    };
    let (reply, visible) = tokio::join!(biased; describe, measure);
    let reply = reply?;
    let visible = visible?;
    let node = &reply["node"];
    Ok(node["frameId"]
        .as_str()
        .map(|id| (id.into(), node["backendNodeId"].as_i64(), visible)))
}

async fn described_frame(
    client: &CdpClient,
    session: &str,
    object: &str,
    content: bool,
    deadline: OperationDeadline,
) -> RwResult<Option<String>> {
    let reply = client
        .send(
            "DOM.describeNode",
            json!({"objectId":object,"depth":0}),
            Some(session),
            deadline.remaining()?,
        )
        .await?;
    let node = &reply["node"];
    if content && !matches!(node["localName"].as_str(), Some("iframe" | "frame")) {
        return Ok(None);
    }
    Ok(node["frameId"].as_str().map(String::from))
}

#[cfg(feature = "python")]
pub(super) async fn node_frame(
    page: &PageInner,
    session: &str,
    object: &str,
    content: bool,
    owner_id: Option<&str>,
    deadline: OperationDeadline,
) -> RwResult<Option<String>> {
    page.check_route(session)?;
    let client = &page.browser.client;
    if content {
        let parent = owner_id.ok_or(RwError::FrameDetached)?;
        let current = client
            .event_log
            .lock()
            .unwrap()
            .documents
            .page(&page.session_id)?
            .pin_documents(parent, session)?;
        let Some(id) = described_frame(client, session, object, true, deadline).await? else {
            return Ok(None);
        };
        loop {
            let change = {
                let mut log = client.event_log.lock().unwrap();
                let docs = log.documents.page(&page.session_id)?;
                if !current(docs) {
                    return Err(RwError::FrameDetached);
                }
                if !docs.detached(&id) {
                    return Ok((docs.parent(&id) == Some(parent)).then_some(id));
                }
                if docs.was_removed(&id) {
                    return Ok(None);
                }
                docs.changed.clone().notified_owned()
            };
            if tokio::time::timeout_at(deadline.at, change).await.is_err() {
                return Ok(None);
            }
        }
    }
    let mut temp = TemporaryObjects::new(client, session);
    let reply = client
        .send(
            "Runtime.callFunctionOn",
            json!({"objectId":object,
        "functionDeclaration":"function(){return (this.ownerDocument || this).documentElement}",
        "objectGroup":temp.group()}),
            Some(session),
            deadline.remaining()?,
        )
        .await?;
    let remote = check_evaluation_reply(client, session, &reply, ExceptionStack::Raw)?;
    let Some(root) = remote["objectId"].as_str() else {
        return Ok(None);
    };
    described_frame(client, session, root, false, deadline).await
}

pub(super) async fn binding_frame(
    page: &PageInner,
    session: &str,
    context: i64,
    deadline: OperationDeadline,
) -> RwResult<Option<String>> {
    let client = &page.browser.client;
    if let Some(frame) = client
        .worlds()
        .lock()
        .unwrap()
        .frames
        .get(&(session.into(), context.to_string()))
    {
        return Ok(Some(frame.clone()));
    }
    let mut temp = TemporaryObjects::new(client, session);
    let reply = client
        .send(
            "Runtime.evaluate",
            json!({"contextId":context, "expression":"document.documentElement",
        "objectGroup":temp.group()}),
            Some(session),
            deadline.remaining()?,
        )
        .await?;
    let remote = check_evaluation_reply(client, session, &reply, ExceptionStack::Raw)?;
    let Some(object) = remote["objectId"].as_str() else {
        return Ok(None);
    };
    described_frame(client, session, object, false, deadline).await
}
