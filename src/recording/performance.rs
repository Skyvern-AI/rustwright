use super::stream;
use crate::{page_end_for_ids, BrowserInner, PageInner, RwError, RwResult, TargetClosedKind};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::oneshot;

const CATEGORIES: &[&str] = &[
    "-*",
    "devtools.timeline",
    "v8.execute",
    "disabled-by-default-devtools.timeline",
    "disabled-by-default-devtools.timeline.frame",
    "toplevel",
    "blink.console",
    "blink.user_timing",
    "latencyInfo",
    "disabled-by-default-devtools.timeline.stack",
    "disabled-by-default-v8.cpu_profiler",
    "disabled-by-default-v8.cpu_profiler.hires",
];

const CONTEXT_CATEGORIES: &[&str] = &[
    "devtools.timeline",
    "disabled-by-default-devtools.timeline",
    "v8.execute",
    "blink.user_timing",
    "loading",
];

struct Trace {
    page: Option<(String, String)>,
    path: Option<PathBuf>,
    // The legacy context recorder also collects a raw trace for its ZIP.
    context: Option<String>,
}

impl Trace {
    fn session(&self) -> Option<&str> {
        self.page.as_ref().map(|(session, _)| session.as_str())
    }

    fn params(&self, screenshots: bool, categories: Option<Vec<String>>) -> Value {
        let mut params = json!({"transferMode": "ReturnAsStream"});
        let mut categories = if self.context.is_some() {
            // Keep the raw attachment in existing context archives unchanged.
            params["options"] = json!("sampling-frequency=10000");
            CONTEXT_CATEGORIES.join(",")
        } else {
            categories.map_or_else(|| CATEGORIES.join(","), |names| names.join(","))
        };
        if screenshots {
            if !categories.is_empty() {
                categories.push(',');
            }
            categories.push_str("disabled-by-default-devtools.screenshot");
        }
        params["categories"] = Value::String(categories);
        params
    }
}

enum Phase {
    Starting,
    Recording,
    Stopping(Option<oneshot::Sender<Option<String>>>),
}

pub(crate) struct Performance {
    trace: Arc<Trace>,
    phase: Phase,
}

impl Performance {
    // Capture completion on the reader, before the bounded event queue can lose it.
    pub(crate) fn observe(slot: &mut Option<Self>, event: &Value) {
        let Some(active) = slot else { return };
        if let Some((session, target)) = &active.trace.page {
            if page_end_for_ids(session, target, event).is_some() {
                *slot = None;
                return;
            }
        }
        if event["method"] == "Tracing.tracingComplete"
            && event["sessionId"].as_str() == active.trace.session()
        {
            if let Phase::Stopping(sender) = &mut active.phase {
                if let Some(sender) = sender.take() {
                    let _ = sender.send(event["params"]["stream"].as_str().map(str::to_owned));
                }
            }
        }
    }
}

struct Release<'a> {
    browser: &'a BrowserInner,
    keep: bool,
    trace: Arc<Trace>,
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        // A detach may already have freed the slot for a new trace.
        let mut state = self.browser.state();
        if state
            .performance
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(&active.trace, &self.trace))
        {
            state.performance = None;
        }
    }
}

impl BrowserInner {
    pub(crate) async fn start_tracing(
        &self,
        page: Option<&PageInner>,
        path: Option<PathBuf>,
        screenshots: bool,
        categories: Option<Vec<String>>,
        context: Option<String>,
    ) -> RwResult<()> {
        self.ensure_open()?;
        if let Some(page) = page {
            if !std::ptr::eq(self, page.browser.as_ref()) {
                return Err(RwError::InvalidInput(
                    "Page belongs to another browser".into(),
                ));
            }
            if page.has_ended() || page.lifecycle.is_closing_or_closed() {
                return Err(RwError::TargetClosed(TargetClosedKind::Page));
            }
        }
        let trace = Arc::new(Trace {
            page: page.map(|p| (p.session_id.clone(), p.target_id.clone())),
            path,
            context,
        });
        {
            let mut state = self.state();
            if state.performance.is_some() {
                return Err(RwError::Message(
                    "Cannot start recording trace while already recording trace.".into(),
                ));
            }
            state.performance = Some(Performance {
                trace: trace.clone(),
                phase: Phase::Starting,
            });
        }
        let mut release = Release {
            browser: self,
            trace,
            keep: false,
        };
        self.client
            .send(
                "Tracing.start",
                release.trace.params(screenshots, categories),
                release.trace.session(),
                Self::command_timeout(None),
            )
            .await?;
        let mut state = self.state();
        let active = state
            .performance
            .as_mut()
            .filter(|active| Arc::ptr_eq(&active.trace, &release.trace))
            .ok_or(RwError::TargetClosed(TargetClosedKind::Target))?;
        active.phase = Phase::Recording;
        release.keep = true;
        Ok(())
    }

    pub(crate) async fn stop_tracing(&self, context: Option<&str>) -> RwResult<Vec<u8>> {
        self.ensure_open()?;
        let (sender, receiver) = oneshot::channel();
        let trace = {
            let mut state = self.state();
            let active = state
                .performance
                .as_mut()
                .filter(|active| {
                    active.trace.context.as_deref() == context
                        && matches!(active.phase, Phase::Recording)
                })
                .ok_or_else(|| RwError::Message("Must start tracing before stopping".into()))?;
            active.phase = Phase::Stopping(Some(sender));
            active.trace.clone()
        };
        let release = Release {
            browser: self,
            trace,
            keep: false,
        };
        let timeout = Self::command_timeout(None);
        let session = release.trace.session();
        self.client
            .send("Tracing.end", json!({}), session, timeout)
            .await?;
        let handle = tokio::time::timeout(timeout, receiver)
            .await
            .map_err(|_| RwError::Timeout(crate::duration_millis_u64(timeout)))?
            .map_err(|_| RwError::TargetClosed(TargetClosedKind::Target))?
            .ok_or_else(|| RwError::Message("Missing trace stream".into()))?;
        stream::read(&self.client, session, &handle, release.trace.path.clone()).await
    }
}
