mod distill;
mod frames;
#[cfg(any(feature = "python", test))]
mod matches;
pub(crate) use frames::{bind, call_params, has_ref, reference_frame, Sequences};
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
    named_strict_error, resolve_locator_action_session, run_locator_wait_with_backoff, CancelToken,
    EvaluationExpression, EvaluationKind, OperationDeadline, PageInner, RustwrightPage, RwError,
    RwResult,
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

impl RustwrightPage {
    /// Capture the document, or one strict locator in the specified frame.
    /// JSON is returned as a string so bindings can decode it without a depth-limited Rust DOM.
    pub fn aria_snapshot(
        &self,
        selector: Option<&str>,
        frame: &[String],
        options: AriaSnapshotOptions,
        json: bool,
    ) -> RwResult<String> {
        let scope = match frame {
            [] => None,
            [id] => Some((id.clone(), None)),
            _ => {
                return Err(RwError::InvalidSelector(
                    "Expected one starting frame id".into(),
                ))
            }
        };
        self.inner.browser.block_on_raw(self.capture_aria(
            selector,
            scope.as_ref(),
            options,
            json,
            None,
        ))
    }

    pub(super) async fn capture_aria(
        &self,
        selector: Option<&str>,
        frame: Option<&super::FrameScope>,
        options: AriaSnapshotOptions,
        json: bool,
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
        let wait = Box::pin(run_locator_wait_with_backoff(
            Arc::clone(page),
            deadline,
            |budget| read(page, locator, selector, options, budget, cancel),
            |error| {
                if matches!(
                    error,
                    RwError::LocatorMissing | RwError::AttachmentLost { .. }
                ) || (deadline.is_none()
                    && matches!(error, RwError::Timeout(_) | RwError::WaitTimeout(..)))
                    || EvaluationKind::EngineRead.can_retry(error)
                {
                    delay = delays.next().unwrap_or(delay);
                    Some(Duration::from_millis(delay))
                } else {
                    None
                }
            },
        ));
        let wait = page.until_frame_end(frame.map(|f| f.0.as_str()), wait);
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
            page.until_closed(tree.stitch(page, frame_id, options, limits))
                .await?;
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
    cancel: Option<&CancelToken>,
) -> RwResult<(String, String)> {
    if selector.is_some() && !options.ai {
        let mut log = crate::call_log::CallLog::default();
        crate::checkpoint::check(page, Some(deadline), cancel, &mut log)
            .await
            .map_err(|e| crate::checkpoint::with_log(e, &log))?;
    }
    let (route, result) = if let Some(plan) = crate::frames::any::plan(locator)? {
        let (route, value) =
            crate::frames::any::search(page, &plan, deadline, |route| async move {
                match observe(page, &route, selector, options, deadline).await {
                    Ok(wire) => Ok((true, Some(wire))),
                    Err(RwError::LocatorMissing) => Ok((false, None)),
                    Err(error) => Err(error),
                }
            })
            .await?;
        (route, value.flatten().ok_or(RwError::LocatorMissing))
    } else {
        let route = resolve_locator_action_session(Arc::clone(page), locator, deadline).await?;
        let result = observe(page, &route, selector, options, deadline).await;
        (route, result)
    };
    match (result, selector) {
        (Err(RwError::LocatorMissing), Some(s)) if options.ai => Err(RwError::Message(format!(
            "Selector \"{s}\" does not match any element"
        ))),
        (result, _) => Ok((result?, route.frame_id)),
    }
}

async fn observe(
    page: &Arc<PageInner>,
    resolution: &crate::LocatorSessionResolution,
    selector: Option<&str>,
    options: AriaSnapshotOptions,
    deadline: OperationDeadline,
) -> RwResult<String> {
    let frame = &resolution.frame_id;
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
    let script = template.script(spec, 0, &body, resolution.root_argument(), Some(runtime));
    let wire = evaluate_locator_resolution(
        EvaluationKind::EngineRead,
        page,
        resolution,
        EvaluationExpression::Snapshot(script, runtime, options.ai),
        deadline,
        Duration::ZERO,
    )
    .await?;
    match wire.parse::<u64>() {
        Ok(0) => Err(RwError::LocatorMissing),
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
pub(crate) fn diagnostic(
    wire: &str,
    depth: Option<usize>,
    deadline: OperationDeadline,
) -> RwResult<String> {
    let limits = Limits {
        deadline: Some(deadline),
        cancel: None,
    };
    tree::Tree::decode(wire, false, limits)?.write_tree(false, depth, limits, |_, _| {})
}
