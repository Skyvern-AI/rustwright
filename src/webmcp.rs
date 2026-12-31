//! The CDP reader owns both the initial inventory and invocation replies.
//! A frame drops its tools and calls when its document changes. The session
//! stays enabled across navigations.

use super::{
    lock_unpoisoned, send_private, CdpClient, CdpEventLog, Documents, OperationDeadline,
    PageDocuments, PageInner, RustwrightPage, RwError, RwResult,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use tokio::sync::{oneshot, watch};

pub(super) fn enabled(args: &[String]) -> bool {
    args.iter()
        .filter_map(|arg| arg.strip_prefix("--enable-features="))
        .flat_map(|features| features.split(','))
        .any(|feature| feature == "WebMCP")
}

type Ready = Option<Result<(), String>>;

pub(super) struct Enable {
    command: u64,
    ready: watch::Sender<Ready>,
}

#[derive(Default)]
pub(super) struct Frame {
    tools: Vec<Tool>,
    calls: HashMap<u64, Call>,
}

struct Tool {
    id: Option<String>,
    description: Value,
}

impl Tool {
    fn new(name: &str, tool: &Value) -> Self {
        let mut description = json!({
            "name": name,
            "description": tool["description"].as_str().unwrap_or_default(),
        });
        if tool["inputSchema"].is_object() {
            description["inputSchema"] = tool["inputSchema"].clone();
        }
        for key in ["readOnly", "untrustedContent", "consequential"] {
            if tool["annotations"][key] == true {
                description["annotations"][key] = json!(true);
            }
        }
        Self {
            id: tool["toolId"].as_str().map(str::to_owned),
            description,
        }
    }

    fn name(&self) -> &str {
        self.description["name"].as_str().unwrap()
    }
}

impl Frame {
    fn update(&mut self, name: &str, tool: &Value, added: bool) {
        let id = tool["toolId"].as_str();
        self.tools.retain(|old| {
            old.name() != name || (!added && id.is_some() && old.id.as_deref() != id)
        });
        if added {
            self.tools.push(Tool::new(name, tool));
        }
    }

    fn check_name(&self, name: &str) -> RwResult<()> {
        if self.tools.iter().any(|tool| tool.name() == name) {
            return Ok(());
        }
        let available = self.tools.iter().map(Tool::name).collect::<Vec<_>>();
        let detail = if available.is_empty() {
            "The frame does not register any WebMCP tools.".to_owned()
        } else {
            format!("Available tools: {}.", available.join(", "))
        };
        Err(RwError::Message(format!(
            "No WebMCP tool named \"{name}\". {detail}"
        )))
    }

    fn respond(&mut self, id: &str, params: &Value) -> bool {
        let Some(command) = self
            .calls
            .iter()
            .find_map(|(&key, call)| (call.invocation.as_deref() == Some(id)).then_some(key))
        else {
            return false;
        };
        let mut call = self.calls.remove(&command).unwrap();
        let result = call.deadline.remaining().and_then(|_| {
            call.invocation = None;
            match params["status"].as_str() {
                Some("Completed") => Ok(params["output"].clone()),
                Some("Canceled") => Err(RwError::Message("Tool invocation canceled".into())),
                _ => {
                    let detail = params["errorText"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| params["exception"]["description"].as_str())
                        .unwrap_or("the invocation failed");
                    Err(RwError::JavaScript(format!(
                        "Tool execution failed: {detail}"
                    )))
                }
            }
        });
        call.finish(result);
        true
    }
}

struct Call {
    client: Weak<CdpClient>,
    session: String,
    invocation: Option<String>,
    deadline: OperationDeadline,
    result: Option<oneshot::Sender<RwResult<Value>>>,
}

impl Call {
    fn finish(&mut self, result: RwResult<Value>) {
        if let Some(sender) = self.result.take() {
            let _ = sender.send(result);
        }
    }
}

fn cancel(client: &Weak<CdpClient>, session: &str, id: &str) {
    if let Some(client) = client.upgrade().filter(|c| c.is_connected()) {
        send_private(
            &client,
            Some(session),
            "WebMCP.cancelInvocation",
            json!({"invocationId": id}),
        );
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        if let Some(id) = self.invocation.take() {
            cancel(&self.client, &self.session, &id);
        }
    }
}

// Only the command receipt survives a caller that leaves before Chrome
// assigns an invocation ID. Its late reply must still cancel that invocation.
pub(super) enum Reply {
    Enable(String),
    Invoke {
        client: Weak<CdpClient>,
        session: String,
        frame: String,
    },
}

impl CdpEventLog {
    pub(super) fn webmcp_reply(&mut self, command: u64, payload: &Value) -> bool {
        let Some(reply) = self.webmcp_replies.remove(&command) else {
            return false;
        };
        let error = payload.get("error").map(|error| {
            error["message"]
                .as_str()
                .unwrap_or("unknown CDP error")
                .to_owned()
        });
        match reply {
            Reply::Enable(session) => {
                if let Some((Some(enable), _)) = self.documents.webmcp_session(&session) {
                    if enable.command == command {
                        enable.ready.send_replace(Some(error.map_or(Ok(()), Err)));
                    }
                }
            }
            Reply::Invoke {
                client,
                session,
                frame,
            } => {
                let current = self
                    .documents
                    .webmcp_session(&session)
                    .and_then(|(_, page)| page.webmcp_frame(&frame, &session));
                if let Some(id) = payload["result"]["invocationId"].as_str() {
                    if let Some(call) = current.and_then(|f| f.calls.get_mut(&command)) {
                        call.invocation = Some(id.to_owned());
                    } else {
                        cancel(&client, &session, id);
                    }
                } else if let Some(mut call) = current.and_then(|f| f.calls.remove(&command)) {
                    call.finish(Err(RwError::Cdp {
                        method: "WebMCP.invokeTool".into(),
                        message: error.unwrap_or_else(|| "Missing invocationId".into()),
                    }));
                }
            }
        }
        true
    }
}

impl Documents {
    pub(super) fn webmcp_event(&mut self, event: &Value) {
        let Some(session) = event["sessionId"].as_str() else {
            return;
        };
        let Some((Some(_), page)) = self.webmcp_session(session) else {
            return;
        };
        let params = &event["params"];
        match event["method"].as_str() {
            Some("WebMCP.toolsAdded" | "WebMCP.toolsRemoved") => {
                let added = event["method"] == "WebMCP.toolsAdded";
                for tool in params["tools"].as_array().into_iter().flatten() {
                    if let (Some(id), Some(name)) =
                        (tool["frameId"].as_str(), tool["name"].as_str())
                    {
                        if let Some(frame) = page.webmcp_frame(id, session) {
                            frame.update(name, tool, added);
                        }
                    }
                }
            }
            Some("WebMCP.toolResponded") => {
                if let Some(id) = params["invocationId"].as_str() {
                    for frame in page.webmcp_frames(session) {
                        if frame.respond(id, params) {
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

struct Pending<'a> {
    client: &'a CdpClient,
    session: &'a str,
    frame: &'a str,
    command: u64,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut log = lock_unpoisoned(&self.client.event_log);
        if let Some((_, page)) = log.documents.webmcp_session(self.session) {
            if let Some(frame) = page.webmcp_frame(self.frame, self.session) {
                frame.calls.remove(&self.command);
            }
        }
    }
}

async fn wait_for_inventory(
    page: &PageInner,
    ready: &mut watch::Receiver<Ready>,
    unchanged: &impl Fn(&PageDocuments) -> bool,
) -> RwResult<()> {
    loop {
        let change = {
            let mut log = page.browser.client.event_log.lock().unwrap();
            let docs = log.documents.page(&page.session_id)?;
            if !unchanged(docs) {
                return Err(RwError::ExecutionContextDestroyed);
            }
            docs.changed.clone().notified_owned()
        };
        if let Some(result) = ready.borrow_and_update().clone() {
            result.map_err(|message| RwError::Cdp {
                method: "WebMCP.enable".into(),
                message,
            })?;
            return Ok(());
        }
        tokio::select! {
            _ = change => (),
            state = ready.changed() => state.map_err(|_| RwError::FrameDetached)?,
        }
    }
}

async fn operate(
    page: &Arc<PageInner>,
    frame_id: Option<&str>,
    name: Option<&str>,
    input: Option<&str>,
    deadline: OperationDeadline,
) -> RwResult<Value> {
    let client = &page.browser.client;
    let (session, frame) = if let Some(id) = frame_id {
        let target = page.resolve_frame(Some(id), deadline, true).await?;
        (target.session_id, id.to_owned())
    } else {
        let mut log = client.event_log.lock().unwrap();
        let docs = log.documents.page(&page.session_id)?;
        docs.require_root()?;
        (page.session_id.clone(), docs.main_frame.clone())
    };
    let gate = client.retention_gate();
    let (activation, mut ready, unchanged) = {
        let _guard = gate.lock_for_write().ok_or(RwError::Disconnected)?;
        page.check_route(&session)?;
        let mut log = client.event_log.lock().unwrap();
        let CdpEventLog {
            documents,
            webmcp_replies,
            ..
        } = &mut *log;
        let (slot, docs) = documents
            .webmcp_session(&session)
            .ok_or(RwError::FrameDetached)?;
        let unchanged = docs.pin_documents(&frame, &session)?;
        // The dispatcher takes the same gate, including for events before the reply.
        let enable = match slot {
            Some(enable) => enable,
            None => {
                let (ready, _) = watch::channel(None);
                deadline.remaining()?;
                let command = send_private(client, Some(&session), "WebMCP.enable", json!({}))
                    .ok_or(RwError::Disconnected)?;
                webmcp_replies.insert(command, Reply::Enable(session.clone()));
                slot.insert(Enable { command, ready })
            }
        };
        (enable.command, enable.ready.subscribe(), unchanged)
    };
    wait_for_inventory(page, &mut ready, &unchanged).await?;
    let input = input.map(serde_json::from_str::<Value>).transpose()?;
    let (_pending, result) = {
        let _guard = gate.lock_for_write().ok_or(RwError::Disconnected)?;
        page.check_route(&session)?;
        let mut log = client.event_log.lock().unwrap();
        let Some((Some(enable), docs)) = log.documents.webmcp_session(&session) else {
            return Err(RwError::FrameDetached);
        };
        if enable.command != activation || !unchanged(docs) {
            return Err(RwError::ExecutionContextDestroyed);
        }
        let current = docs
            .webmcp_frame(&frame, &session)
            .ok_or(RwError::FrameDetached)?;
        deadline.remaining()?;
        let Some(name) = name else {
            return Ok(Value::Array(
                current
                    .tools
                    .iter()
                    .map(|tool| tool.description.clone())
                    .collect(),
            ));
        };
        current.check_name(name)?;
        let input = input
            .filter(|value| !value.is_null())
            .unwrap_or_else(|| json!({}));
        if !input.is_object() {
            return Err(RwError::Message(
                "WebMCP tool input must be an object".into(),
            ));
        }
        let command = send_private(
            client,
            Some(&session),
            "WebMCP.invokeTool",
            json!({"frameId":frame,"toolName":name,"input":input}),
        )
        .ok_or(RwError::Disconnected)?;
        let (sender, result) = oneshot::channel();
        current.calls.insert(
            command,
            Call {
                client: Arc::downgrade(client),
                session: session.clone(),
                invocation: None,
                deadline,
                result: Some(sender),
            },
        );
        log.webmcp_replies.insert(
            command,
            Reply::Invoke {
                client: Arc::downgrade(client),
                session: session.clone(),
                frame: frame.clone(),
            },
        );
        let pending = Pending {
            client,
            session: &session,
            frame: &frame,
            command,
        };
        (pending, result)
    };
    match result.await {
        Ok(outcome) => outcome,
        Err(_) => {
            page.check_frame_attached(&frame)?;
            Err(RwError::ExecutionContextDestroyed)
        }
    }
}

pub(super) async fn run(
    page: &Arc<PageInner>,
    frame: Option<&str>,
    name: Option<&str>,
    input: Option<&str>,
    timeout: std::time::Duration,
) -> RwResult<String> {
    if page.browser.owned && !page.browser.identity.webmcp_enabled {
        return Err(RwError::Message(
            "WebMCP is not enabled. Launch the browser with the \"--enable-features=WebMCP\" argument.".into(),
        ));
    }
    let deadline = OperationDeadline::new(timeout);
    let work = std::pin::pin!(operate(page, frame, name, input, deadline));
    let operation = page.until_frame_end(frame, work);
    let value = tokio::time::timeout_at(deadline.at, operation)
        .await
        .map_err(|_| RwError::Timeout(timeout.as_millis() as u64))??;
    Ok(value.to_string())
}

impl RustwrightPage {
    /// List the frame's tools or invoke a named tool with JSON object input.
    pub fn webmcp(
        &self,
        frame: Option<&str>,
        name: Option<&str>,
        input_json: Option<&str>,
        timeout_ms: Option<f64>,
    ) -> RwResult<String> {
        self.inner.browser.block_on(run(
            &self.inner,
            frame,
            name,
            input_json,
            self.action_timeout(timeout_ms),
        ))
    }

    /// Read the frames without running script in the page. The main frame comes first.
    pub fn cached_frame_tree(&self) -> String {
        let mut log = self.inner.browser.client.event_log.lock().unwrap();
        let frames = log
            .documents
            .page(&self.inner.session_id)
            .map_or_else(|_| Vec::new(), |page| page.snapshot());
        Value::Array(frames).to_string()
    }
}
