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
            if leading_frame_spec_for_point_translation(&remaining).is_some() {
                return Err(RwError::Message("Frame was detached".into()));
            }
            return Ok(target);
        }

        reconcile_frame_cache_invalidations(self);
        let cached_target = || {
            let id = frame_id
                .map(str::to_owned)
                .or_else(|| self.main_frame_id.lock().unwrap().clone())?;
            let state = self.frame_state.lock().unwrap();
            let session = state.frame_sessions.get(&id)?;
            let pending = if session == &state.main_session_id
                || state.iframe_sessions_routable.contains(session)
            {
                None
            } else {
                Some(state.session_frames.get(session)?.clone())
            };
            let target = LocatorSessionResolution {
                frame_scope: None,
                session_id: session.clone(),
                frame_id: Some(id),
                ownership_generation: state.frame_ownership_generation,
                locator_json: String::new(),
            };
            Some((target, pending))
        };
        let mut resolved = cached_target();
        // Initial attachment tolerates a failed frame-tree read. Recover once on a miss.
        if resolved.is_none() && !*refreshed {
            *refreshed = true;
            self.frame_state
                .lock()
                .unwrap()
                .mark_frame_cache_dirty(&self.session_id);
            ensure_frame_tree_session_after_reconcile(
                self,
                &self.session_id,
                deadline,
                deadline.remaining()?,
            )
            .await?;
            resolved = cached_target();
        }
        let Some((target, pending)) = resolved else {
            if let Some(id) = frame_id {
                let state = self.frame_state.lock().unwrap();
                if !state.frames.contains_key(id) && !state.frame_swaps.contains_key(id) {
                    return Err(RwError::Message("Frame was detached".into()));
                }
            }
            return Err(frame_ownership_changed_error());
        };
        if let Some(root) = pending {
            let owner = wait_for_frame_session(self, &root, None, None, deadline).await?;
            if owner.as_deref() != Some(target.session_id.as_str()) {
                return Err(frame_ownership_changed_error());
            }
        }
        Ok(target)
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
                    return Err(frame_ownership_changed_error());
                }
                Ok((target, world))
            }
            .await;
            if let Some(terminal) = locator_wait_terminal_error(self) {
                return Err(terminal);
            }
            let (target, world) = match setup {
                Ok(ready) => ready,
                Err(error)
                    if retries < ACTION_RESOLUTION_RETRY_LIMIT
                        && is_frame_ownership_changed(&error) =>
                {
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
                    json!({"contextId": world, "expression": expression, "returnByValue": true}),
                    Some(&target.session_id),
                    deadline.remaining()?,
                )
                .await
            {
                Ok(reply) => break reply,
                Err(error) if is_locator_wait_context_loss(&error) => error,
                Err(error) => return Err(error),
            };
            self.frame_state
                .lock()
                .unwrap()
                .invalidate_execution_context(&target.session_id, &world);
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
        if let Some(exception) = reply.get("exceptionDetails") {
            return Err(RwError::Message(runtime_exception_message(exception)));
        }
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
