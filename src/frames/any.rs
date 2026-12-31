use super::*;
use futures_util::future::join_all;

pub(crate) fn plan(wire: &str) -> RwResult<Option<Arc<Value>>> {
    if !wire.contains("\"any_frame\":true") {
        return Ok(None);
    }
    let spec = selector::lowered(wire)?;
    Ok((spec["any_frame"] == true).then_some(spec))
}

// Deep serialization identifies a WindowProxy by its CDP frame id, including
// cross-origin windows. Never infer identity from attachment order or URL.
const OWNERS: &str = r#"
const rows = matches.flatMap(owner => [owner.contentWindow, visible(owner)]);
for (const query of queries) {
  const found = all(query);
  const invalid = found.find(node => !['IFRAME','FRAME'].includes(node.tagName.toUpperCase()));
  rows.push(found.length, invalid ? String(invalid.outerHTML).slice(0,160) : matches.indexOf(found[0]));
}
return rows;
"#;

// A document can start a plan and continue plans from several ancestors.
// The index names the next owner chunk for that starting frame.
type Starts = Vec<(usize, String)>;
struct Candidate {
    route: LocatorSessionResolution,
    starts: Starts,
}

async fn owners(
    page: &PageInner,
    parent: &Candidate,
    chunks: &[&Value],
    deadline: OperationDeadline,
) -> RwResult<Vec<(String, bool, Starts)>> {
    let route = &parent.route;
    let client = &page.browser.client;
    let session = &route.session_id;
    let (world, _) = execution_context_for_locator_resolution(page, route, deadline).await?;
    let mut temp = TemporaryObjects::new(client, session);
    let codec = world_codec(client, &world, None, None, deadline).await?;
    let mut args = vec![json!({"objectId":codec})];
    if let Some(root) = &route.chain.root {
        args.push(adopt(&mut temp, &world, root, deadline).await?);
    }
    let queries: Vec<_> = parent
        .starts
        .iter()
        .map(|(i, _)| &chunks[*i]["frame_selector_spec"])
        .collect();
    let css = r#"{"kind":"css","selector":"frame,iframe"}"#;
    let template = if queries.iter().all(|q| simple_css_locator_spec(q)) {
        locator_template(css, OWNERS)
    } else {
        full_locator_template(false)
    };
    let runtime = template.runtime();
    let body = format!("const queries = arguments[{}];{OWNERS}", args.len());
    args.push(json!({"value":queries}));
    let script = template.script(css, 0, &body, route.root_argument(), Some(runtime));
    let install = world.state.lock().unwrap().confirmed_locator_kinds & runtime.bit == 0;
    let mut guard = LocatorCommandGuard {
        realm: &world,
        object_id: &codec,
        installed: if install { runtime.bit } else { 0 },
        succeeded: false,
    };
    let setup = if install {
        runtime.installer.as_str()
    } else {
        ""
    };
    let params = json!({
        "objectId":codec,"arguments":args,"objectGroup":temp.group(),
        "functionDeclaration":format!("function(){{{setup}return ({script})}}"),
        "serializationOptions":{"serialization":"deep","maxDepth":2}
    });
    route.check(page)?;
    let reply = world
        .until_retired(client.send(
            "Runtime.callFunctionOn",
            params,
            Some(session),
            deadline.remaining()?,
        ))
        .await?;
    let remote = check_evaluation_reply(client, session, &reply, ExceptionStack::Raw)?;
    guard.succeeded = true;
    let rows = remote["deepSerializedValue"]["value"]
        .as_array()
        .ok_or_else(|| RwError::Message("Missing frame owner list".into()))?;
    let split = rows
        .len()
        .checked_sub(2 * parent.starts.len())
        .ok_or(RwError::FrameOwnershipChanged)?;
    let (pairs, selected) = rows.split_at(split);
    let mut paths = vec![Vec::new(); pairs.len() / 2];
    for ((index, start), selection) in parent.starts.iter().zip(selected.chunks_exact(2)) {
        let part = chunks[*index];
        let label = part["frame_selector"].as_str().unwrap_or("frame,iframe");
        let count = selection[0]["value"]
            .as_u64()
            .ok_or(RwError::FrameOwnershipChanged)?;
        if part["frame_strict"] == true && count > 1 {
            return Err(frame_strict_violation_error(label, count));
        }
        if let Some(preview) = selection[1]["value"].as_str() {
            return Err(RwError::InvalidSelector(format!(
                "Selector {} resolved to {preview}, <iframe> was expected",
                json!(label)
            )));
        }
        if let Some(i) = selection[1]["value"].as_u64() {
            if let Some(next) = paths.get_mut(i as usize) {
                next.push((index + 1, start.clone()));
            }
        }
    }
    let mut children = Vec::new();
    for (pair, starts) in pairs.chunks_exact(2).zip(paths) {
        if pair[0]["type"] == "null" {
            continue;
        }
        let id = pair[0]["value"]["context"]
            .as_str()
            .ok_or_else(|| RwError::Message("Missing frame owner identity".into()))?;
        children.push((id.to_owned(), pair[1]["value"] == true, starts));
    }
    Ok(children)
}

pub(super) async fn responsive<T>(
    page: &PageInner,
    route: &LocatorSessionResolution,
    query: impl Future<Output = RwResult<T>>,
) -> RwResult<Option<T>> {
    let cursor = page.browser.client.event_cursor();
    let result = tokio::select! {
        biased;
        event = stalled(page, &route.frame_id, &route.session_id, cursor) => {
            event?;
            return Ok(None);
        }
        result = route.chain.while_current(page, query) => result,
    };
    match result {
        Err(e)
            if EvaluationKind::EngineRead.can_retry(&e)
                || stale_evaluation_object(&e)
                || is_cdp_session_loss(&e)
                || matches!(e, RwError::FrameDetached | RwError::AttachmentLost { .. }) =>
        {
            Ok(None)
        }
        other => other.map(Some),
    }
}

async fn children(
    page: &PageInner,
    candidate: &Candidate,
    chunks: &[&Value],
    deadline: OperationDeadline,
) -> RwResult<Vec<Candidate>> {
    let parent = &candidate.route;
    let client = &page.browser.client;
    if chunks.is_empty() {
        let mut log = client.event_log.lock().unwrap();
        let docs = log.documents.page(&page.session_id)?;
        if docs.children(&parent.frame_id).is_empty() {
            return Ok(Vec::new());
        }
    }
    let Some(pairs) = responsive(page, parent, owners(page, candidate, chunks, deadline)).await?
    else {
        return Ok(Vec::new());
    };
    let mut log = client.event_log.lock().unwrap();
    let docs = log.documents.page(&page.session_id)?;
    if !parent.chain.current(docs) {
        return Ok(Vec::new());
    }
    let state = page.frame_state.lock().unwrap();
    let mut children = Vec::new();
    for (id, visible, starts) in pairs {
        if docs.parent(&id) != Some(parent.frame_id.as_str()) {
            continue;
        }
        let Some(session) = docs.session(&id) else {
            continue;
        };
        let Ok(mut chain) = FrameChain::pin(docs, &state, &id, session) else {
            continue;
        };
        chain.any_frame = true;
        chain.owners[0].visible = Some(visible);
        for (link, previous) in chain.owners.iter_mut().skip(1).zip(&parent.chain.owners) {
            link.visible = previous.visible;
        }
        let child = LocatorSessionResolution {
            session_id: session.to_owned(),
            attachment_generation: state.frame_attachment_generations.get(&id).copied(),
            frame_id: id,
            locator_json: String::new(),
            chain,
        };
        if child.owns_chain(&state) {
            let committed = docs.has_document(&child.frame_id);
            children.push((
                Candidate {
                    route: child,
                    starts,
                },
                committed,
            ));
        }
    }
    drop(state);
    drop(log);
    Ok(children
        .into_iter()
        .filter_map(|(candidate, committed)| {
            ready(page, &candidate.route, committed).then_some(candidate)
        })
        .collect())
}

// Runtime events are opt-in. With a lazy utility world a committed
// document is the readiness signal until context tracking starts.
fn ready(page: &PageInner, route: &LocatorSessionResolution, committed: bool) -> bool {
    let session = &route.session_id;
    let tracking = page
        .console_capture
        .enabled_sessions
        .try_lock()
        .is_ok_and(|set| set.contains(session));
    if !tracking && committed {
        return true;
    }
    let worlds = page.browser.client.worlds();
    let registry = worlds.lock().unwrap();
    [WorldKind::Utility, WorldKind::Main]
        .into_iter()
        .any(|kind| {
            registry
                .by_frame
                .get(&(session.clone(), route.frame_id.clone(), kind))
                .is_some_and(|world| {
                    let state = world.state.lock().unwrap();
                    !state.gone && (state.context_id.is_some() || state.token.is_some())
                })
        })
}

async fn candidates(
    page: &Arc<PageInner>,
    start: &LocatorSessionResolution,
    spec: &Value,
    deadline: OperationDeadline,
) -> RwResult<Vec<LocatorSessionResolution>> {
    // Built-in owner chunks share the enumeration read. References and
    // custom engines need the usual world and node adoption in resolve_chain.
    let mut chunks = Vec::new();
    let mut leaf = spec;
    while leaf["kind"] == "frame" {
        let owner = &leaf["frame_selector_spec"];
        if selector::engine_world(owner).is_some() || aria::has_ref(&owner.to_string()) {
            chunks.clear();
            leaf = spec;
            break;
        }
        chunks.push(leaf);
        leaf = &leaf["inner"];
    }
    let mut routes = HashMap::new();
    let mut links = HashMap::new();
    let mut destinations = HashMap::new();
    let mut level = vec![Candidate {
        route: start.clone(),
        starts: Vec::new(),
    }];
    while !level.is_empty() {
        for candidate in &mut level {
            let id = &candidate.route.frame_id;
            candidate.starts.push((0, id.clone()));
            candidate.starts.retain(|(index, origin)| {
                if *index == chunks.len() {
                    destinations.insert(origin.clone(), id.clone());
                    false
                } else {
                    true
                }
            });
        }
        let replies = join_all(level.iter().map(|r| children(page, r, &chunks, deadline))).await;
        let mut next = Vec::new();
        for (candidate, reply) in level.into_iter().zip(replies) {
            let children = reply?;
            let route = candidate.route;
            links.insert(
                route.frame_id.clone(),
                children
                    .iter()
                    .map(|r| r.route.frame_id.clone())
                    .collect::<Vec<_>>(),
            );
            routes.insert(route.frame_id.clone(), route);
            next.extend(children);
        }
        level = next;
    }
    // Restore depth-first order by starting frame, even for explicit hops.
    let mut stack = vec![start.frame_id.clone()];
    let mut ordered = Vec::with_capacity(routes.len());
    while let Some(id) = stack.pop() {
        if let Some(children) = links.remove(&id) {
            stack.extend(children.into_iter().rev());
        }
        if let Some(target) = destinations.get(&id) {
            ordered.push(&routes[target]);
        }
    }
    let plans = ordered
        .into_iter()
        .map(|route| resolve_chain(page, leaf, route.clone(), deadline, false, Some(&routes)));
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for plan in join_all(plans).await {
        let route = plan?;
        if !route.chain.missing && seen.insert(route.frame_id.clone()) {
            result.push(route);
        }
    }
    Ok(result)
}

// A read reports presence separately from its value. False, null, and an
// empty string can all be successful observations of the matching frame.
pub(crate) async fn search<T, F, Fut>(
    page: &Arc<PageInner>,
    spec: &Value,
    deadline: OperationDeadline,
    read: F,
) -> RwResult<(LocatorSessionResolution, Option<T>)>
where
    F: Fn(LocatorSessionResolution) -> Fut,
    Fut: Future<Output = RwResult<(bool, T)>>,
{
    let operation = async {
        let mut start = starting_route(page, spec, deadline).await?;
        start.chain.main_world = false;
        start.chain.any_frame = true;
        let routes = candidates(page, &start, spec, deadline).await?;
        let replies = join_all(routes.iter().map(|route| {
            let query = read(route.clone());
            let first = route.frame_id == start.frame_id;
            async move {
                if first {
                    query.await.map(Some)
                } else {
                    responsive(page, route, query).await
                }
            }
        }))
        .await;
        start.check(page)?;
        let mut winner = None;
        let mut empty = None;
        for (route, reply) in routes.into_iter().zip(replies) {
            let Some((found, value)) = reply? else {
                continue;
            };
            if !found {
                if empty.is_none() {
                    empty = Some(value);
                }
                continue;
            }
            if !locator_resolution_ownership_is_current(page, &route) {
                continue;
            }
            if winner.is_some() {
                return Err(RwError::StrictViolation(
                    "frameLocator() matched elements in multiple frames.".into(),
                ));
            }
            winner = Some((route, Some(value)));
        }
        if let Some((route, value)) = winner {
            route.check(page)?;
            return Ok((route, value));
        }
        start.chain.missing = true;
        start.locator_json = r#"{"kind":"return-empty"}"#.into();
        Ok((start, empty))
    };
    tokio::time::timeout_at(
        deadline.at,
        page.until_frame_end(spec["start"].as_str(), Box::pin(operation)),
    )
    .await
    .map_err(|_| locator_wait_timeout(deadline.timeout))?
}

fn check_count(spec: &Value, count: u64) -> RwResult<bool> {
    if count > 1 && spec["relaxed"] != true {
        return Err(RwError::StrictViolation(format!(
            "strict mode violation: frame_locator() resolved to {count} elements"
        )));
    }
    Ok(count != 0)
}

pub(super) async fn resolve(
    page: &Arc<PageInner>,
    spec: &Value,
    deadline: OperationDeadline,
) -> RwResult<LocatorSessionResolution> {
    let (route, _) = search(page, spec, deadline, |route| async move {
        let expression = route.script(0, "return matches.length;");
        let count = evaluate_locator_resolution(
            EvaluationKind::EngineRead,
            page,
            &route,
            expression,
            deadline,
            Duration::ZERO,
        )
        .await?;
        Ok((check_count(spec, serde_json::from_str(&count)?)?, ()))
    })
    .await?;
    Ok(route)
}

// Keep each read in the same JavaScript turn as its selector. The codec
// serializes just the result, so reference numbers and null values survive.
pub(crate) async fn read(
    page: &Arc<PageInner>,
    spec: &Value,
    index: usize,
    body: &str,
    deadline: OperationDeadline,
) -> RwResult<String> {
    let observe = |route: LocatorSessionResolution| async move {
        let hidden = (body.contains("visible(el)") || body.contains("visible(current)"))
            && route.owners_hidden(page, deadline).await?;
        let mask = if hidden {
            "const visible = () => false;"
        } else {
            ""
        };
        let script = format!(
            r#"
return (async () => {{
  try {{
    const value = (() => {{ {mask}
{body}
    }})();
    return [matches.length, await arguments[0].finish(value, false)];
  }} catch (error) {{
    if (matches.length) throw error;
    return [0, null, String(error)];
  }}
}})();
"#
        );
        let template = locator_template(&route.locator_json, body);
        let runtime = template.runtime();
        let source = template.script(
            &route.locator_json,
            index,
            &script,
            route.root_argument(),
            Some(runtime),
        );
        let result = evaluate_locator_resolution(
            EvaluationKind::EngineRead,
            page,
            &route,
            EvaluationExpression::Snapshot(source, runtime, false),
            deadline,
            Duration::ZERO,
        )
        .await?;
        let mut result: Value = serde_json::from_str(&result)?;
        let count = result[0]
            .as_u64()
            .ok_or(RwError::ExecutionContextDestroyed)?;
        let found = check_count(spec, count)?;
        let value = match result[1].take() {
            Value::String(value) => Ok(value),
            _ => Err(RwError::JavaScript(
                result[2].as_str().unwrap_or_default().to_owned(),
            )),
        };
        Ok((found, value))
    };
    let (route, value) = search(page, spec, deadline, observe).await?;
    match value {
        Some(value) => value,
        None => Box::pin(observe(route)).await?.1,
    }
}

// Keep the exact nodes until the winning callback receives its arguments.
// Losing frames, cancellation and ambiguity release their groups as well.
pub(crate) struct Matches {
    client: Arc<CdpClient>,
    session: String,
    group: Option<String>,
    pub(crate) remote: Value,
}

impl Drop for Matches {
    fn drop(&mut self) {
        let mut objects = TemporaryObjects::new(&self.client, &self.session);
        objects.group = self.group.take();
    }
}

pub(crate) async fn nodes(
    page: &Arc<PageInner>,
    spec: &Value,
    request: &EvaluationRequest,
    deadline: OperationDeadline,
) -> RwResult<(LocatorSessionResolution, Option<Matches>)> {
    let (route, matches) = search(page, spec, deadline, |route| async move {
        let body = if request.all {
            "return matches.length ? matches : null;"
        } else if request.strict {
            "return matches.length > 1 ? matches.length : el;"
        } else {
            "return el;"
        };
        let script = route.node_script(request.index, body);
        let client = &page.browser.client;
        let mut temp = TemporaryObjects::new(client, &route.session_id);
        let remote =
            evaluate_handle_locator_resolution(page, &route, script, Some(temp.group()), deadline)
                .await?;
        if let Some(count) = remote["value"].as_u64() {
            return Err(frame_strict_violation_error(
                request.locator.as_deref().unwrap_or_default(),
                count,
            ));
        }
        if !remote["objectId"].is_string() {
            return Ok((false, None));
        }
        Ok((
            true,
            Some(Matches {
                client: Arc::clone(client),
                session: route.session_id.clone(),
                group: temp.group.take(),
                remote,
            }),
        ))
    })
    .await?;
    Ok((route, matches.flatten()))
}
