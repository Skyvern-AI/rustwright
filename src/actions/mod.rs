use super::*;
use crate::call_log::{CallLog, Event};

mod dispatch;
mod geometry;
mod probe;
mod runner;

pub(super) use dispatch::InputState;
#[cfg(any(feature = "python", test))]
pub(super) use probe::PREVIEW;
pub(super) use runner::run;

#[derive(Clone, Copy, Debug)]
pub(super) enum Operation {
    Click,
    Hover,
    Tap,
    ScrollIntoView,
    SetChecked(bool),
}

pub(super) struct ActionTarget {
    pub compiled: Arc<Compiled>,
    pub strict: bool,
    pub handle: Option<Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Options {
    pub position: Option<Value>,
    pub modifiers: Option<Vec<String>>,
    pub button: Option<String>,
    pub click_count: Option<i64>,
    pub delay: f64,
    pub steps: Option<u32>,
    pub force: bool,
    pub trial: bool,
    pub scroll: Option<String>,
    pub no_wait_after: bool,
    pub checked: bool,
    pub timeout: Option<f64>,
    pub frame_id: Option<String>,
}

pub(super) struct ActionPlan {
    target: ActionTarget,
    operation: Operation,
    name: &'static str,
    options: Options,
    timeout: Duration,
    pub(super) on_poll: Option<ActionPollHook>,
}

impl ActionPlan {
    fn waits_for_navigation(&self) -> bool {
        matches!(self.operation, Operation::Click)
            && self.name == "click"
            && !self.options.no_wait_after
    }

    pub(super) fn new(
        target: ActionTarget,
        method: &str,
        mut options: Options,
        timeout: Duration,
    ) -> RwResult<Self> {
        let (operation, name) = match method {
            "click" => (Operation::Click, "click"),
            "dblclick" => {
                options.click_count = Some(2);
                (Operation::Click, "dblclick")
            }
            "hover" => (Operation::Hover, "hover"),
            "tap" => (Operation::Tap, "tap"),
            "scroll_into_view_if_needed" => (Operation::ScrollIntoView, "scroll into view"),
            "check" => (Operation::SetChecked(true), "click"),
            "uncheck" => (Operation::SetChecked(false), "click"),
            "set_checked" => (Operation::SetChecked(options.checked), "click"),
            _ => return Err(RwError::InvalidInput("unknown pointer action".into())),
        };
        if !matches!(options.scroll.as_deref(), None | Some("none"))
            || !matches!(
                options.button.as_deref(),
                None | Some("left" | "right" | "middle")
            )
            || options.delay > 86_400_000.0
            || options
                .modifiers
                .iter()
                .flatten()
                .any(|key| key != "ControlOrMeta" && native_modifier_mask(key).is_none())
        {
            return Err(RwError::InvalidInput("invalid pointer option".into()));
        }
        Ok(Self {
            target,
            operation,
            name,
            options,
            timeout,
            on_poll: None,
        })
    }

    #[cfg(feature = "python")]
    pub(super) fn python(
        selector: &str,
        strict: bool,
        method: &str,
        options: &str,
        frame: Option<Vec<String>>,
        handle: Option<&str>,
    ) -> RwResult<Self> {
        let options: Options = serde_json::from_str(options)?;
        let timeout = BrowserInner::command_timeout(options.timeout);
        let frame = frame.unwrap_or_default();
        let compiled = compile_selector(selector, &frame)?;
        let target = ActionTarget {
            compiled,
            strict,
            handle: handle.map(serde_json::from_str).transpose()?,
        };
        Self::new(target, method, options, timeout)
    }
}
