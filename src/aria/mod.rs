mod distill;
mod frames;
#[cfg(any(feature = "python", test))]
mod matches;
#[cfg(any(feature = "python", test))]
pub(crate) use frames::contains_ref;
pub(crate) use frames::{bind, call_params, has_ref, resolve_from, Sequences};
mod reader;
mod render;
pub(crate) mod rules;
#[cfg(any(feature = "python", test))]
mod template;
mod tree;
#[cfg(any(feature = "python", test))]
pub(crate) use reader::PROBE;
#[cfg(any(feature = "python", test))]
pub(crate) use template::Template;

use super::{
    compile_selector, ensure_not_cancelled, evaluate_locator_resolution, locator_template,
    named_strict_error, resolve_locator_action_session, run_locator_wait_with_backoff,
    ActionPollHook, CancelToken, EvaluationExpression, EvaluationKind, OperationDeadline,
    PageInner, RustwrightPage, RwError, RwResult,
};
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "python")]
pub(crate) use reader::AGENT;
pub(crate) use reader::{IDENTITIES, SNAPSHOT};

#[derive(Clone, Copy, Debug, Default)]
pub struct AriaSnapshotOptions {
    pub ai: bool,
    pub boxes: bool,
    pub depth: Option<i64>,
    pub timeout_ms: Option<f64>,
}

// Leave space for the wire data and binding copies within a browser message budget.
const MAX_BYTES: usize = crate::CDP_WEBSOCKET_MAX_BYTES / 4;

fn too_large() -> RwError {
    RwError::Message(format!(
        "Accessibility snapshot exceeds the {} MiB size limit",
        MAX_BYTES >> 20
    ))
}

#[derive(Clone, Copy, Default)]
struct Limits<'a> {
    deadline: Option<OperationDeadline>,
    cancel: Option<&'a CancelToken>,
}

impl Limits<'_> {
    fn check(self) -> RwResult<()> {
        ensure_not_cancelled(self.cancel)?;
        if let Some(deadline) = self.deadline {
            deadline.remaining()?;
        }
        Ok(())
    }
}

pub(super) enum Poll {
    Sync(ActionPollHook),
    #[cfg(feature = "python")]
    Async(pyo3::Py<pyo3::types::PyAny>),
}

#[cfg(feature = "python")]
#[pyo3::pyclass]
struct Resume(std::sync::Mutex<Option<tokio::sync::oneshot::Sender<RwResult<()>>>>);

#[cfg(feature = "python")]
#[pyo3::pymethods]
impl Resume {
    #[pyo3(signature = (error=None))]
    fn __call__(&self, error: Option<String>) {
        if let Some(tx) = self.0.lock().unwrap().take() {
            let _ = tx.send(match error {
                Some(s) => Err(RwError::Message(s)),
                None => Ok(()),
            });
        }
    }
}

impl Poll {
    async fn run(&self, deadline: OperationDeadline, cancel: Option<&CancelToken>) -> RwResult<()> {
        ensure_not_cancelled(cancel)?;
        match self {
            Self::Sync(callback) => {
                let callback = Arc::clone(callback);
                let token = cancel.cloned();
                tokio::task::spawn_blocking(move || {
                    ensure_not_cancelled(token.as_ref())?;
                    callback(deadline.remaining()?)
                })
                .await
                .map_err(|e| RwError::Message(e.to_string()))?
            }
            #[cfg(feature = "python")]
            Self::Async(callback) => {
                use pyo3::prelude::*;
                let (tx, rx) = tokio::sync::oneshot::channel();
                let ms = deadline.remaining()?.as_secs_f64() * 1000.0;
                Python::attach(|py| {
                    let resume = Py::new(py, Resume(std::sync::Mutex::new(Some(tx))))?;
                    callback.call1(py, (ms, resume)).map(|_| ())
                })
                .map_err(|e| RwError::Message(e.to_string()))?;
                rx.await.map_err(|_| RwError::Cancelled)?
            }
        }
    }
}

impl RustwrightPage {
    /// Capture the document, or one strict locator in the specified frame path.
    /// JSON is returned as a string so bindings can decode it without a depth-limited Rust DOM.
    pub fn aria_snapshot(
        &self,
        selector: Option<&str>,
        frame: &[String],
        options: AriaSnapshotOptions,
        json: bool,
    ) -> RwResult<String> {
        self.inner
            .browser
            .block_on_raw(self.capture_aria(selector, frame, options, json, None, None))
    }

    pub(super) async fn capture_aria(
        &self,
        selector: Option<&str>,
        frame: &[String],
        options: AriaSnapshotOptions,
        json: bool,
        hook: Option<Poll>,
        cancel: Option<&CancelToken>,
    ) -> RwResult<String> {
        let strict = selector.is_some();
        let source = selector.unwrap_or("body,frameset,:root:not(html)");
        let compiled = compile_selector(source, frame)?;
        let ms = self.resolve_timeout(options.timeout_ms, false);
        let timeout = crate::BrowserInner::command_timeout(ms);
        let deadline = (ms != Some(0.0)).then(|| OperationDeadline::new(timeout));
        let limits = Limits { deadline, cancel };
        let delays: &[u64] = if strict && !options.ai {
            &[20, 50, 100, 100, 500]
        } else {
            &[1000, 2000, 4000, 8000]
        };
        let mut delays = delays
            .iter()
            .copied()
            .filter(|&ms| !strict || options.ai || Duration::from_millis(ms) <= timeout / 5);
        let mut delay = 0;
        let page = &self.inner;
        let locator = compiled.wire(strict);
        let wait = run_locator_wait_with_backoff(
            Arc::clone(page),
            deadline,
            |budget| read(page, locator, selector, options, budget, &hook, cancel),
            |error| {
                if matches!(
                    error,
                    RwError::LocatorMissing
                        | RwError::FrameNotReady(_)
                        | RwError::AttachmentLost { .. }
                ) || (deadline.is_none() && matches!(error, RwError::Timeout(_)))
                    || EvaluationKind::EngineRead.can_retry(error)
                {
                    delay = delays.next().unwrap_or(delay);
                    Some(Duration::from_millis(delay))
                } else {
                    None
                }
            },
        );
        let (wire, frame_id) = match deadline {
            Some(d) => tokio::time::timeout_at(d.at, wait)
                .await
                .map_err(|_| crate::locator_wait_timeout(timeout))?,
            None => wait.await,
        }
        .map_err(|e| named_strict_error(e, source))?;
        let limit = options.depth.and_then(|n| usize::try_from(n).ok());
        let mut tree = tree::Tree::decode(&wire, false, limits)?;
        drop(wire);
        if options.ai {
            tree.distill(options.depth, limits)?;
            tree.stitch(page, frame_id, options, limits).await?;
        }
        tree.write_tree(
            json,
            if options.ai { None } else { limit },
            limits,
            |_, _| {},
        )
    }
}

async fn read(
    page: &Arc<PageInner>,
    locator: &str,
    selector: Option<&str>,
    options: AriaSnapshotOptions,
    deadline: OperationDeadline,
    hook: &Option<Poll>,
    cancel: Option<&CancelToken>,
) -> RwResult<(String, String)> {
    if let Some(callback) = page
        .locator_handler_hook(hook)
        .filter(|_| selector.is_some() && !options.ai)
    {
        callback.run(deadline, cancel).await?;
        ensure_not_cancelled(cancel)?;
    }
    let resolution = resolve_locator_action_session(Arc::clone(page), locator, deadline).await?;
    let wire = observe(page, &resolution, selector, options, deadline).await?;
    Ok((wire, resolution.frame_id.ok_or(RwError::FrameDetached)?))
}

async fn observe(
    page: &Arc<PageInner>,
    resolution: &crate::LocatorSessionResolution,
    selector: Option<&str>,
    options: AriaSnapshotOptions,
    deadline: OperationDeadline,
) -> RwResult<String> {
    let frame = resolution
        .frame_id
        .as_deref()
        .ok_or(RwError::FrameDetached)?;
    let seq = if options.ai {
        page.frame_state.lock().unwrap().aria_sequences.get(frame)
    } else {
        0
    };
    let guard = if selector.is_some() {
        "if(matches.length!==1)return matches.length;"
    } else {
        "if(!el)return 0;"
    };
    let body = format!(
        "{guard}\nreturn ariaSnapshot(el,{},{},null,null,{seq});",
        options.ai, options.boxes
    );
    let spec = &resolution.locator_json;
    let template = locator_template(spec, &body);
    let runtime = template.runtime();
    let script = template.script(spec, 0, &body, "document", Some(runtime));
    let wire = evaluate_locator_resolution(
        EvaluationKind::EngineRead,
        page,
        resolution,
        EvaluationExpression::Snapshot(script, runtime),
        deadline,
        Duration::ZERO,
    )
    .await?;
    match wire.parse::<u64>() {
        Ok(0) => match selector {
            Some(s) if options.ai => Err(RwError::Message(format!(
                "Selector \"{s}\" does not match any element"
            ))),
            _ => Err(RwError::LocatorMissing),
        },
        Ok(count) => Err(RwError::AmbiguousLocator {
            count,
            action: "aria snapshot".into(),
        }),
        Err(_) => Ok(wire),
    }
}

// The agent reserves its own reference range. Record line positions while writing
// so markup that looks like a reference can never create one.
#[cfg(feature = "python")]
#[pyo3::pyfunction]
pub(super) fn _render_agent_snapshot(
    wire: &str,
    partial: bool,
    first: u64,
    max_refs: u64,
    max_chars: usize,
) -> pyo3::PyResult<String> {
    use serde_json::json;
    let limits = Limits::default();
    let tree = tree::Tree::decode(wire, true, limits).map_err(super::py_err)?;
    let mut entries = Vec::new();
    let mut text = tree
        .write_tree(false, None, limits, |id, offset| {
            let node = &tree.nodes[id];
            if let Some(key) = &node.reference {
                let number = key[1..].parse::<u64>().unwrap_or(0);
                entries.push((offset, number, node));
            }
        })
        .map_err(super::py_err)?;
    let mut truncated = partial;
    if let Some((offset, _, _)) = entries
        .iter()
        .find(|(_, n, _)| !(*n >= first && *n - first < max_refs))
    {
        text.truncate(text[..*offset].rfind('\n').unwrap_or(0));
        truncated = true;
    }
    truncated |= text.encode_utf16().count() > max_chars;
    if truncated {
        let suffix = "... [snapshot truncated]";
        let mut left = max_chars.saturating_sub(suffix.len());
        let mut keep = 0;
        for line in text.lines() {
            let Some(rest) = left.checked_sub(line.encode_utf16().count() + 1) else {
                break;
            };
            left = rest;
            keep += line.len() + 1;
        }
        text.truncate(keep.saturating_sub(1));
        entries.retain(|(offset, _, _)| *offset <= text.len());
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&suffix[..max_chars.min(suffix.len())]);
    }
    entries.sort_unstable_by_key(|(_, n, _)| *n);
    let refs: Vec<_> = entries
        .into_iter()
        .map(|(_, _, node)| json!({"ref": node.reference, "role": node.role, "name": node.name}))
        .collect();
    Ok(json!({"text": text, "refs": refs, "truncated": truncated}).to_string())
}

#[cfg(any(feature = "python", test))]
pub(crate) fn diagnostic(wire: &str, deadline: OperationDeadline) -> RwResult<String> {
    let limits = Limits {
        deadline: Some(deadline),
        cancel: None,
    };
    tree::Tree::decode(wire, false, limits)?.write_tree(false, None, limits, |_, _| {})
}

// Keep the caller's indentation, including leading and trailing blank lines.
#[cfg(feature = "python")]
pub(crate) fn failure(
    input: &serde_json::Value,
    selector: Option<&str>,
    negated: bool,
    ms: f64,
    received: Option<&str>,
    error: Option<&str>,
    count: usize,
) -> String {
    let subject = if selector.is_some() {
        "Locator"
    } else {
        "Page"
    };
    let negative = if negated { "not " } else { "" };
    let method = if negated {
        "not_to_match_aria_snapshot"
    } else {
        "to_match_aria_snapshot"
    };
    let expected = input["expected"].as_str().unwrap_or_default();
    let mut message = if let Some(custom) = input["custom"].as_str().filter(|s| !s.is_empty()) {
        format!("{custom}\nExpected value: '{expected}'")
    } else {
        format!("{subject} expected {negative}to match Aria snapshot '{expected}'")
    };
    message.push_str("\nActual value: ");
    message.push_str(received.unwrap_or("None"));
    if let Some(reason) = error {
        message.push_str("\nError: ");
        message.push_str(reason);
    } else if count > 1 {
        message.push_str(&format!(
            "\nError: strict mode violation: locator resolved to {count} elements"
        ));
    }
    message.push_str(&format!(" \nCall log:\n  - Expect \"{method}\""));
    if ms > 0.0 {
        message.push_str(&format!(" with timeout {ms}ms"));
    }
    message.push('\n');
    if let Some(selector) = selector {
        message.push_str(&format!(
            "  - waiting for {}\n",
            crate::selector::render(selector)
        ));
    }
    if let Some(raw) = received {
        message.push_str("    - unexpected value \"");
        message.push_str(raw);
        message.push_str("\"\n");
    }
    message
}
