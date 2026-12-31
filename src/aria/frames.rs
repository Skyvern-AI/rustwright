use super::{
    tree::{Child, Tree},
    AriaSnapshotOptions, Limits,
};
use crate::*;
use futures_util::{stream::FuturesUnordered, StreamExt};

// Sequences belong to frames, independently of CDP process and session swaps.
#[derive(Debug, Default)]
pub(crate) struct Sequences {
    last: u64,
    ids: HashMap<String, u64>,
}

impl Sequences {
    pub(crate) fn add(&mut self, id: &str, child: bool) {
        if !self.ids.contains_key(id) {
            if child {
                self.last += 1;
            }
            self.ids
                .insert(id.to_owned(), if child { self.last } else { 0 });
        }
    }

    pub(crate) fn forget(&mut self, id: &str) {
        self.ids.remove(id);
    }

    pub(crate) fn navigate(&mut self, id: &str) {
        self.last += 1;
        self.ids.insert(id.to_owned(), self.last);
    }

    pub(crate) fn seed(&mut self, tree: &AuthoritativeFrameTree, main: bool) {
        let mut queue = VecDeque::from([&tree.root_frame_id]);
        while let Some(frame) = queue.pop_front() {
            self.add(frame, !main || frame != &tree.root_frame_id);
            if let Some(children) = tree.child_order.get(frame) {
                queue.extend(children);
            }
        }
    }

    pub(super) fn get(&self, id: &str) -> u64 {
        self.ids.get(id).copied().unwrap_or_default()
    }
}

pub(crate) fn has_ref(s: &str) -> bool {
    s.contains("\"kind\":\"aria-ref\"")
}

fn first_ref(mut spec: &Value) -> Option<&str> {
    loop {
        match spec["kind"].as_str()? {
            "frame" => spec = &spec["frame_selector_spec"],
            "chain" => spec = &spec["steps"][0],
            "scoped" => spec = &spec["inner"],
            "aria-ref" => return spec["ref"].as_str(),
            _ => return None,
        }
    }
}

pub(crate) fn reference_frame(page: &PageInner, spec: &Value) -> RwResult<Option<String>> {
    let Some(key) = first_ref(spec) else {
        return Ok(None);
    };
    let Some(seq) = key
        .strip_prefix('f')
        .and_then(|k| k.split_once('e'))
        .filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|(s, _)| s.parse::<u64>().ok())
    else {
        return Ok(None);
    };
    page.frame_state
        .lock()
        .unwrap()
        .aria_sequences
        .ids
        .iter()
        .find(|(_, v)| **v == seq)
        .map(|(k, _)| Some(k.clone()))
        .ok_or_else(|| {
            RwError::InvalidSelector(format!(
                "Invalid frame in aria-ref selector \"aria-ref={key}\""
            ))
        })
}

// A handle query needs the existing closure. A fresh inline runtime would
// have an empty lookup table.
pub(crate) async fn call_params(
    client: &CdpClient,
    world: &World,
    script: String,
    deadline: OperationDeadline,
) -> RwResult<Value> {
    let codec = world_codec(client, world, None, None, deadline).await?;
    let runtime = full_locator_template(true).runtime();
    let script = script.replacen(&runtime.inline, &runtime.declarations, 1);
    let install = if world.state.lock().unwrap().confirmed_locator_kinds & runtime.bit == 0 {
        runtime.installer.as_str()
    } else {
        ""
    };
    let function = format!("function(){{{install}return ({script});}}");
    Ok(
        json!({"objectId":codec, "functionDeclaration":function, "arguments":[{"objectId":codec}], "returnByValue":false}),
    )
}

// Caller callbacks run in the page world. Resolve each reference privately,
// then pass the adopted DOM node as a protocol argument to that query.
pub(crate) async fn bind(
    temp: &mut TemporaryObjects<'_>,
    target: &World,
    route: &LocatorSessionResolution,
    args: &mut Vec<Value>,
    script: &mut String,
    deadline: OperationDeadline,
) -> RwResult<()> {
    let frame = &route.frame_id;
    let (utility, _) = utility_context(temp.client, temp.session, frame, deadline).await?;
    let codec = world_codec(temp.client, &utility, None, None, deadline).await?;
    let spec = selector::lowered(&route.locator_json)?;
    let mut work = vec![(spec.as_ref(), String::from("spec"))];
    let mut setup = String::new();
    let given = args.len();
    while let Some((v, path)) = work.pop() {
        if v.get("kind").is_some_and(|k| k == "aria-ref") {
            let params = json!({"objectId":codec, "functionDeclaration":"function(k){return this.locators?.[7]?.(document).ariaSnapshot.lookup(k) || null}",
                "arguments":[{"value":v["ref"]}], "objectGroup":temp.group()});
            let reply = temp
                .client
                .send(
                    "Runtime.callFunctionOn",
                    params,
                    Some(temp.session),
                    deadline.remaining()?,
                )
                .await?;
            let node =
                check_evaluation_reply(temp.client, temp.session, &reply, ExceptionStack::Raw)?;
            setup.push_str(&format!("{path}.bound=arguments[{}];", args.len()));
            args.push(adopt(temp, target, node, deadline).await?);
        } else if let Some(fields) = v.as_object() {
            for (k, child) in fields {
                if child.is_object() || child.is_array() {
                    work.push((child, format!("{path}[{}]", json!(k))));
                }
            }
        } else if let Some(items) = v.as_array() {
            for (i, child) in items.iter().enumerate() {
                work.push((child, format!("{path}[{i}]")));
            }
        }
    }
    if let Some(i) = script.rfind("  const matches = all(spec);") {
        script.insert_str(i, &setup);
    } else if let Some(i) = script.rfind("return this.compare") {
        // The comparison takes its own arguments only, not the bound nodes.
        script.insert_str(
            i,
            &format!("const spec=arguments[0];{setup}arguments.length={given};"),
        );
    } else if let Some(i) = script.rfind("const nodes=spec?api.all(spec)") {
        script.insert_str(i, &setup);
    } else {
        return Err(RwError::EvaluationNotDispatched);
    }
    Ok(())
}

struct ChildRead {
    owner: usize,
    parent: String,
    key: String,
    depth: Option<i64>,
}

async fn child(
    page: &Arc<PageInner>,
    mut options: AriaSnapshotOptions,
    read: ChildRead,
    limits: Limits<'_>,
) -> RwResult<(usize, String, Tree, Option<i64>)> {
    let deadline = limits
        .deadline
        .unwrap_or_else(|| OperationDeadline::new(BrowserInner::command_timeout(None)));
    let source = format!(
        "aria-ref={} >> internal:control=enter-frame >> body,frameset,:root:not(html)",
        read.key
    );
    let compiled = compile_selector(&source, Some(&(read.parent.clone(), None)))?;
    let route =
        resolve_locator_action_session(page.clone(), compiled.wire(false), deadline).await?;
    if route.chain.missing || route.frame_id == read.parent {
        return Err(RwError::FrameDetached);
    }
    options.depth = read.depth;
    let wire = super::observe(page, &route, None, options, deadline).await?;
    if page.frame_cache_is_behind_received_events() {
        reconcile_frame_cache_invalidations(page);
    }
    if !locator_resolution_ownership_is_current(page, &route) {
        return Err(RwError::FrameOwnershipChanged);
    }
    let mut tree = Tree::decode(&wire, false, limits)?;
    tree.distill(read.depth, limits)?;
    Ok((read.owner, route.frame_id, tree, read.depth))
}

impl Tree {
    pub(super) async fn stitch(
        &mut self,
        page: &Arc<PageInner>,
        frame: String,
        options: AriaSnapshotOptions,
        limits: Limits<'_>,
    ) -> RwResult<()> {
        let mut pending = FuturesUnordered::new();
        for read in self.children_to_read(&frame, 0, options.depth) {
            pending.push(child(page, options, read, limits));
        }
        while let Some(result) = pending.next().await {
            limits.check()?;
            if let Some(error) = crate::locator_wait_terminal_error(page) {
                return Err(error);
            }
            let (owner, frame, mut doc, depth) = match result {
                Err(
                    RwError::FrameDetached
                    | RwError::FrameOwnershipChanged
                    | RwError::AttachmentLost { .. }
                    | RwError::ExecutionContextDestroyed,
                ) => continue,
                Err(error) if crate::is_protocol_context_loss(&error) => continue,
                other => other?,
            };
            let offset = self.nodes.len();
            self.bytes = self.bytes.saturating_add(doc.bytes);
            if self.bytes > crate::CDP_WEBSOCKET_MAX_BYTES {
                return Err(super::tree::tree_limit());
            }
            for read in doc.children_to_read(&frame, offset, depth) {
                pending.push(child(page, options, read, limits));
            }
            for n in &mut doc.nodes {
                limits.check()?;
                for c in &mut n.children {
                    if let Child::Node(id) = c {
                        *id += offset;
                    }
                }
            }
            let root = &mut doc.nodes[0];
            self.nodes[owner].props.append(&mut root.props);
            if !root.children.is_empty() {
                self.nodes[owner].children = std::mem::take(&mut root.children);
            }
            self.nodes
                .try_reserve_exact(doc.nodes.len())
                .map_err(|_| super::tree::tree_limit())?;
            self.nodes.append(&mut doc.nodes);
        }
        Ok(())
    }

    fn children_to_read(&self, parent: &str, offset: usize, limit: Option<i64>) -> Vec<ChildRead> {
        self.frames
            .iter()
            .filter_map(|&(id, depth)| {
                Some(ChildRead {
                    owner: id + offset,
                    parent: parent.to_owned(),
                    key: self.nodes[id].reference.clone()?,
                    depth: limit
                        .filter(|d| *d != 0)
                        .map(|d| d.saturating_sub(depth + 1)),
                })
            })
            .collect()
    }
}
