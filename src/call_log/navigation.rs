use super::{CallLog, Event};
use crate::{LoadState, RustwrightDocumentWatch, RwError, TargetClosedKind};
use std::fmt::{self, Display};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub(crate) fn complete_user_url(url: &str) -> std::borrow::Cow<'_, str> {
    if url.starts_with("localhost") || url.starts_with("127.0.0.1") {
        format!("http://{url}").into()
    } else {
        url.into()
    }
}

impl LoadState {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::DomContentLoaded => "domcontentloaded",
            Self::Load => "load",
            Self::NetworkIdle => "networkidle",
        }
    }
}

#[derive(PartialEq)]
pub(crate) enum Detail {
    Start(String),
    Navigated(Arc<OnceLock<String>>),
    Fired(usize, LoadState),
    Already(LoadState),
}

impl Detail {
    pub(super) fn bytes(&self) -> usize {
        match self {
            Self::Start(line) => line.len(),
            Self::Navigated(url) => url.get().map_or(0, String::len),
            _ => 0,
        }
    }
}

impl Display for Detail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start(line) => f.write_str(line),
            Self::Navigated(url) => write!(f, "navigated to \"{}\"", url.get().unwrap()),
            Self::Fired(_, state) => write!(f, "\"{}\" event fired", state.name()),
            Self::Already(state) => {
                write!(f, "not waiting, \"{}\" event already fired", state.name())
            }
        }
    }
}

// The binding may still be testing a URL when the next load event arrives.
// Keep its navigation index so a rejected candidate cannot contribute load events.
#[derive(Default)]
pub(crate) struct Progress {
    events: CallLog<'static>,
    pub initial: [bool; 4],
}

pub(crate) type SharedProgress = Arc<Mutex<Progress>>;

impl Progress {
    pub fn fired(&mut self, index: usize, state: LoadState) {
        self.events
            .push(Event::Navigation(Detail::Fired(index, state)));
    }

    pub fn navigated(&mut self, url: &Arc<OnceLock<String>>) {
        if url.get().is_some() {
            self.events
                .push(Event::Navigation(Detail::Navigated(url.clone())));
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Budget {
    pub timeout: Duration,
    pub limit: f64,
}

impl From<Duration> for Budget {
    fn from(timeout: Duration) -> Self {
        Self {
            timeout,
            limit: timeout.as_nanos() as f64 / 1_000_000.0,
        }
    }
}

impl Budget {
    // An exhausted preparation budget differs from the public zero (unlimited).
    pub fn new(remaining: Option<f64>, limit: Option<f64>) -> Self {
        let timeout = match remaining {
            Some(ms) if ms <= 0.0 && limit.is_some() => Duration::ZERO,
            _ => crate::BrowserInner::command_timeout(remaining),
        };
        Self {
            timeout,
            limit: limit
                .or(remaining)
                .filter(|v| v.is_finite())
                .unwrap_or(30_000.0),
        }
    }
}

pub(crate) struct Wait {
    method: String,
    state: LoadState,
    pattern: Option<String>,
    pub limit: f64,
    pub progress: SharedProgress,
}

impl Wait {
    pub fn new(method: &str, state: LoadState, pattern: Option<String>, limit: f64) -> Self {
        Self {
            method: method.into(),
            state,
            pattern,
            limit,
            progress: Default::default(),
        }
    }

    pub fn error(&self, error: RwError, index: usize, matching: bool) -> RwError {
        let mut log = CallLog::default();
        let progress = std::mem::take(&mut *self.progress.lock().unwrap());
        let load_only = self.method.ends_with(".wait_for_load_state")
            || (self.method.ends_with(".wait_for_url") && !matching && index == 0);
        if !load_only {
            let to = self
                .pattern
                .as_ref()
                .map_or_else(String::new, |s| format!(" to \"{s}\""));
            log.push(Event::Navigation(Detail::Start(format!(
                "waiting for navigation{to} until \"{}\"",
                self.state.name()
            ))));
            for event in &progress.events.0 {
                if let Event::Navigation(Detail::Navigated(url)) = event {
                    log.push(Event::Navigation(Detail::Navigated(url.clone())));
                }
            }
        }
        if load_only && progress.initial[self.state as usize] {
            log.push(Event::Navigation(Detail::Already(self.state)));
        } else if !matching {
            for event in progress.events.0 {
                if let Event::Navigation(Detail::Fired(at, state)) = event {
                    if at < index {
                        continue;
                    }
                    log.push(Event::Navigation(Detail::Fired(0, state)));
                    if state == self.state {
                        break;
                    }
                }
            }
        }
        navigation_error(error, &self.method, self.limit, log, true)
    }
}

pub(crate) fn command_error(
    error: RwError,
    method: &str,
    state: &str,
    url: Option<&str>,
    limit: f64,
    watch: Option<&RustwrightDocumentWatch>,
) -> RwError {
    let mut log = CallLog::default();
    // A disposed dispatcher rejects the call before it can log the command.
    if watch.is_some()
        || !matches!(
            error,
            RwError::TargetClosed(_) | RwError::Closed | RwError::Disconnected
        )
    {
        let start = match url {
            Some(url) => format!("navigating to \"{url}\", waiting until \"{state}\""),
            None if method.ends_with(".set_content") => {
                format!("setting frame content, waiting until \"{state}\"")
            }
            None => format!("waiting for navigation until \"{state}\""),
        };
        log.push(Event::Navigation(Detail::Start(start)));
        if let Some(url) = watch.and_then(|w| w.selected_url.get()) {
            log.push(Event::Navigation(Detail::Navigated(url.clone())));
        }
    }
    navigation_error(error, method, limit, log, false)
}

fn navigation_error(
    error: RwError,
    method: &str,
    limit: f64,
    log: CallLog<'_>,
    waiter: bool,
) -> RwError {
    let cause = match error {
        RwError::Cancelled | RwError::InvalidInput(_) | RwError::PageCrashed => return error,
        RwError::Closed | RwError::Disconnected => RwError::TargetClosed(TargetClosedKind::Page),
        ref e if crate::reply_says_target_is_gone(e) => {
            RwError::TargetClosed(TargetClosedKind::Page)
        }
        RwError::Timeout(_) | RwError::Connection(crate::ConnectionError::Timeout { .. }) => {
            RwError::Timeout(limit as u64)
        }
        other => other,
    };
    let mut message = match &cause {
        RwError::Timeout(_) => format!("Timeout {limit}ms exceeded."),
        RwError::FrameDetached if waiter => "Navigating frame was detached!".into(),
        _ => cause.to_string(),
    };
    if !log.0.is_empty() {
        message.push_str(&log.render());
    }
    RwError::Navigation {
        method: method.into(),
        message,
        cause: Box::new(cause),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_after_navigation_and_two_load_events() {
        let wait = Wait::new(
            "Page.expect_navigation",
            LoadState::NetworkIdle,
            Some("**/done".into()),
            5000.0,
        );
        let mut progress = wait.progress.lock().unwrap();
        progress.navigated(&Arc::new(OnceLock::from(
            "https://example.test/done".to_owned(),
        )));
        progress.fired(1, LoadState::DomContentLoaded);
        progress.fired(1, LoadState::Load);
        drop(progress);
        let error = wait.error(RwError::Timeout(3), 1, false);
        assert_eq!(
            error.to_string(),
            r#"Page.expect_navigation: Timeout 5000ms exceeded.
Call log:
  - waiting for navigation to "**/done" until "networkidle"
    - navigated to "https://example.test/done"
    - "domcontentloaded" event fired
    - "load" event fired"#
        );
    }
}
