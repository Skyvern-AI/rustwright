use super::*;

impl PageInner {
    pub(super) async fn resolve_frame(
        self: &Arc<Self>,
        frame_id: Option<&str>,
        deadline: OperationDeadline,
        force_refresh_on_miss: bool,
    ) -> RwResult<LocatorSessionResolution> {
        let mut refreshed = false;
        let mut verified: Option<(String, String)> = None;
        let mut handoffs = 0;
        loop {
            deadline.remaining()?;
            if self.frame_cache_is_behind_received_events() {
                reconcile_frame_cache_invalidations(self);
            }
            let (change, mut updates, known, pending) = {
                let mut log = self.browser.client.event_log.lock().unwrap();
                let docs = log.documents.page(&self.session_id)?;
                let id = frame_id.unwrap_or(&docs.main_frame);
                let state = self.frame_state.lock().unwrap();
                if let Some(error) = state.frame_session_errors.get(id) {
                    return Err(error.error());
                }
                let returning = state.frame_swaps.contains_key(id)
                    && !state.frame_attachment_generations.contains_key(id);
                let mut pending = returning.then(|| id.to_owned());
                if let Some(session) = docs.session(id) {
                    if (returning
                        && verified
                            .as_ref()
                            .is_some_and(|(root, owner)| root == id && owner == session)
                        && docs.confirmed_local(id, session))
                        || (!returning
                            && state.frame_sessions.get(id).is_some_and(|s| s == session))
                        || (id == docs.main_frame
                            && session == self.session_id
                            && (refreshed
                                || (frame_id.is_some() && docs.confirmed_local(id, session))))
                    {
                        if session == self.session_id || state.page.routable(session) {
                            return Ok(LocatorSessionResolution {
                                session_id: session.to_owned(),
                                frame_id: id.to_owned(),
                                attachment_generation: state
                                    .frame_attachment_generations
                                    .get(id)
                                    .copied(),
                                locator_json: String::new(),
                                chain: FrameChain::pin(docs, &state, id, session)?,
                            });
                        }
                        pending = state.page.root(session).cloned();
                    }
                }
                (
                    docs.changed.clone().notified_owned(),
                    state.subscribe_session_updates(),
                    !docs.detached(id),
                    pending,
                )
            };
            if let Some(root) = pending {
                if handoffs >= ACTION_RESOLUTION_RETRY_LIMIT {
                    return Err(RwError::FrameOwnershipChanged);
                }
                handoffs += 1;
                // A verified local return has no Target attachment. Re-pin its document
                // under the same locks as other routes before using the returned session.
                let result = {
                    let wait =
                        std::pin::pin!(wait_for_frame_session(self, &root, None, None, deadline));
                    self.until_frame_end(frame_id, wait).await
                };
                match result {
                    Ok(session) => verified = session.map(|owner| (root, owner)),
                    Err(RwError::AttachmentLost { .. }) => verified = None,
                    Err(error) => return Err(error),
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
            } else if !known {
                return Err(RwError::FrameDetached);
            } else {
                // A lost session can have no successor pin yet. Only removal ends the frame.
                self.until_closed(async {
                    tokio::select! {
                        _ = change => Ok(()),
                        _ = updates.changed() => Ok(()),
                        _ = tokio::time::sleep_until(deadline.at) => Err(locator_wait_timeout(deadline.timeout)),
                    }
                }).await?;
            }
        }
    }

    async fn evaluate_in_document(
        self: &Arc<Self>,
        frame_id: Option<&str>,
        expression: &str,
        read: bool,
        timeout: Duration,
    ) -> RwResult<Value> {
        let deadline = OperationDeadline::new(timeout);
        if let Some(error) = locator_wait_terminal_error(self) {
            return Err(error);
        }
        let target = self.resolve_frame(frame_id, deadline, true).await?;
        let (world, context_id) =
            execution_context_for_locator_resolution(self, &target, deadline).await?;
        reconcile_frame_cache_invalidations(self);
        target.check(self)?;
        let client = &self.browser.client;
        let result = client
            .send(
                "Runtime.evaluate",
                json!({"contextId":context_id, "expression":expression, "returnByValue":true}),
                Some(&target.session_id),
                deadline.remaining()?,
            )
            .await;
        if let Some(error) = locator_wait_terminal_error(self) {
            return Err(error);
        }
        if let Some(id) = frame_id {
            self.check_frame_attached(id)?;
        }
        let reply = result.map_err(|error| {
            if is_locator_wait_context_loss(&error) {
                client.worlds().lock().unwrap().retire(&world);
                if action_dispatch_reply_disposition(&error)
                    == ActionDispatchReplyDisposition::AmbiguousContextLoss
                {
                    return RwError::ExecutionContextDestroyed;
                }
            }
            error
        })?;
        let remote =
            check_evaluation_reply(client, &target.session_id, &reply, ExceptionStack::Raw)?;
        if read {
            target.check(self)?;
        }
        Ok(remote["value"].clone())
    }

    pub(super) async fn document_content(
        self: &Arc<Self>,
        frame_id: Option<&str>,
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
            .evaluate_in_document(frame_id, &expression, true, timeout)
            .await
        {
            Ok(Value::String(html)) => Ok(html),
            Err(error @ (RwError::TargetClosed(_) | RwError::ClosedWithReason(_) | RwError::Disconnected | RwError::PageCrashed | RwError::FrameDetached)) => Err(error),
            _ => Err(locator_wait_terminal_error(self).unwrap_or_else(|| RwError::Message(
                "Unable to retrieve content because the page is navigating and changing the content.".into()
            ))),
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
        self.evaluate_in_document(
            None,
            &expression,
            matches!(operation, "items" | "get_item"),
            DISABLED_ACTION_TIMEOUT,
        )
        .await
        .map(|value| value.to_string())
    }
}
