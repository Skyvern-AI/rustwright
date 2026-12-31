use super::*;

impl PageInner {
    async fn document_resolution(
        self: &Arc<Self>,
        frame_id: Option<&str>,
        frame_path: Option<&str>,
        deadline: OperationDeadline,
        refreshed: &mut bool,
    ) -> RwResult<LocatorSessionResolution> {
        if let Some(path) = frame_path {
            let target = resolve_locator_action_session(Arc::clone(self), path, deadline).await?;
            let remaining: Value = serde_json::from_str(&target.locator_json)?;
            if remaining["kind"] == "frame" {
                return Err(RwError::FrameDetached);
            }
            return Ok(target);
        }

        let force = !std::mem::replace(refreshed, true);
        self.resolve_frame(frame_id, deadline, force).await
    }

    pub(super) async fn resolve_frame(
        self: &Arc<Self>,
        frame_id: Option<&str>,
        deadline: OperationDeadline,
        force_refresh_on_miss: bool,
    ) -> RwResult<LocatorSessionResolution> {
        let mut refreshed = false;
        loop {
            deadline.remaining()?;
            if self.frame_cache_is_behind_received_events() {
                reconcile_frame_cache_invalidations(self);
            }
            let id = frame_id
                .map(str::to_owned)
                .or_else(|| self.main_frame_id.lock().unwrap().clone());
            let pending = {
                let state = self.frame_state.lock().unwrap();
                match id.as_ref() {
                    Some(id)
                        if state.frame_swaps.contains_key(id)
                            && !state.frame_attachment_generations.contains_key(id) =>
                    {
                        Some(id.clone())
                    }
                    Some(id) if state.frame_sessions.contains_key(id) => {
                        let session = &state.frame_sessions[id];
                        if session == &self.session_id || state.page.routable(session) {
                            return Ok(LocatorSessionResolution {
                                frame_scope: None,
                                session_id: session.clone(),
                                frame_id: Some(id.clone()),
                                ownership_generation: state.frame_ownership_generation,
                                locator_json: String::new(),
                            });
                        }
                        Some(
                            state
                                .page
                                .root(session)
                                .cloned()
                                .ok_or(RwError::FrameOwnershipChanged)?,
                        )
                    }
                    _ => None,
                }
            };
            if let Some(root) = pending {
                // Local descendants wait on the session's root. Re-read ownership after a swap.
                if let Some(session) =
                    wait_for_frame_session(self, &root, None, None, deadline).await?
                {
                    let state = self.frame_state.lock().unwrap();
                    // A local return has no Target attachment to advance the swap generation.
                    if id.as_ref() == Some(&root)
                        && state.frame_swaps.contains_key(&root)
                        && !state.frame_attachment_generations.contains_key(&root)
                    {
                        return Ok(LocatorSessionResolution {
                            frame_scope: None,
                            session_id: session,
                            frame_id: id,
                            ownership_generation: state.frame_ownership_generation,
                            locator_json: String::new(),
                        });
                    }
                }
            } else if !refreshed {
                refreshed = true;
                if force_refresh_on_miss {
                    self.frame_state
                        .lock()
                        .unwrap()
                        .mark_frame_cache_dirty(&self.session_id);
                }
                ensure_frame_tree_session_after_reconcile(
                    self,
                    &self.session_id,
                    deadline,
                    deadline.remaining()?,
                )
                .await?;
            } else {
                return Err(RwError::FrameDetached);
            }
        }
    }

    async fn evaluate_in_document(
        self: &Arc<Self>,
        frame_id: Option<&str>,
        frame_path: Option<&str>,
        expression: &str,
        timeout: Duration,
    ) -> RwResult<Value> {
        let deadline = OperationDeadline::new(timeout);
        let mut retries = 0;
        let mut refreshed = false;
        let mut reply = loop {
            if let Some(terminal) = locator_wait_terminal_error(self) {
                return Err(terminal);
            }
            deadline.remaining()?;
            let setup = async {
                let target = self
                    .document_resolution(frame_id, frame_path, deadline, &mut refreshed)
                    .await?;
                let world =
                    execution_context_for_locator_resolution(self, &target, deadline).await?;
                reconcile_frame_cache_invalidations(self);
                if !locator_resolution_ownership_is_current(self, &target) {
                    return Err(RwError::FrameOwnershipChanged);
                }
                Ok((target, world))
            }
            .await;
            if let Some(terminal) = locator_wait_terminal_error(self) {
                return Err(terminal);
            }
            let (target, (world, context_id)) = match setup {
                Ok(ready) => ready,
                Err(RwError::FrameOwnershipChanged) if retries < ACTION_RESOLUTION_RETRY_LIMIT => {
                    retries += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let error = match self
                .browser
                .client
                .send(
                    "Runtime.evaluate",
                    json!({"contextId": context_id, "expression": expression, "returnByValue": true}),
                    Some(&target.session_id),
                    deadline.remaining()?,
                )
                .await
            {
                Ok(reply) => {
                    check_evaluation_reply(
                        &self.browser.client,
                        &target.session_id,
                        &reply,
                        ExceptionStack::Raw,
                    )?;
                    break reply;
                }
                Err(error) if is_locator_wait_context_loss(&error) => error,
                Err(error) => return Err(error),
            };
            self.browser.client.worlds().lock().unwrap().retire(&world);
            if let Some(terminal) = locator_wait_terminal_error(self) {
                return Err(terminal);
            }
            // A missing world rejects the command. Destruction can follow a storage write.
            match action_dispatch_reply_disposition(&error) {
                ActionDispatchReplyDisposition::AmbiguousContextLoss => {
                    return Err(RwError::ExecutionContextDestroyed);
                }
                ActionDispatchReplyDisposition::SafeRetry
                    if retries < ACTION_RESOLUTION_RETRY_LIMIT =>
                {
                    if is_cdp_session_loss(&error) {
                        rearm_locator_action_resolution(self, deadline).await?;
                    }
                }
                _ => return Err(error),
            }
            retries += 1;
        };
        Ok(reply
            .pointer_mut("/result/value")
            .map(Value::take)
            .unwrap_or(Value::Null))
    }

    pub(super) async fn document_content(
        self: &Arc<Self>,
        frame_id: Option<&str>,
        frame_path: Option<&str>,
        include_shadow: bool,
        timeout: Duration,
    ) -> RwResult<String> {
        let expression = format!(
            r#"(() => {{
            const type = document.doctype;
            const prefix = type ? new XMLSerializer().serializeToString(type) : '';
            const html = document.documentElement;
            if (!html) return prefix;
            if (!{include_shadow}) return prefix + html.outerHTML;
            const roots = [];
            const trees = [document];
            while (trees.length) {{
                for (const host of trees.pop().querySelectorAll('*')) {{
                    const root = host.shadowRoot;
                    if (root) {{
                        roots.push(root);
                        trees.push(root);
                    }}
                }}
            }}
            const tags = html.cloneNode(false).outerHTML;
            const end = tags.lastIndexOf('</');
            return prefix + tags.slice(0, end) + html.getHTML({{shadowRoots: roots}}) + tags.slice(end);
        }})()"#
        );
        match self
            .evaluate_in_document(frame_id, frame_path, &expression, timeout)
            .await
        {
            Ok(Value::String(html)) => Ok(html),
            Ok(_) => Err(RwError::Message("Expected HTML from the document".into())),
            Err(error) if is_locator_wait_context_loss(&error) => {
                Err(locator_wait_terminal_error(self).unwrap_or_else(|| RwError::Message(
                    "Unable to retrieve content because the page is navigating and changing the content.".into()
                )))
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(any(feature = "python", test))]
    pub(super) async fn web_storage(
        self: &Arc<Self>,
        session: bool,
        operation: &str,
        name: &str,
        value: &str,
    ) -> RwResult<String> {
        let storage = if session {
            "sessionStorage"
        } else {
            "localStorage"
        };
        let body = match operation {
            "items" => {
                r#"
                const entries = [];
                for (let i = 0; i < store.length; ++i) {
                    const name = store.key(i);
                    if (name !== null) entries.push({name, value: store.getItem(name) ?? ''});
                }
                return entries;"#
            }
            "get_item" => "return store.getItem(key)",
            "set_item" => "store.setItem(key, value)",
            "remove_item" => "store.removeItem(key)",
            "clear" => "store.clear()",
            _ => return Err(RwError::Message("Unknown storage operation".into())),
        };
        let expression = format!(
            "((store, key, value) => {{ {body} }})({storage}, {}, {})",
            json!(name),
            json!(value)
        );
        self.evaluate_in_document(None, None, &expression, DISABLED_ACTION_TIMEOUT)
            .await
            .map(|value| value.to_string())
    }
}
