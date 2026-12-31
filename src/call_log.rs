use std::fmt::Write;

pub(crate) mod navigation;
const MAX_EVENTS: usize = 2048;

#[cfg(any(feature = "python", test))]
pub(crate) mod assertion;

#[derive(PartialEq)]
pub(crate) enum Event<'a> {
    Waiting(&'a str),
    Resolved(String),
    Checkpoint(String),
    WaitState(String),
    Detached,
    Navigation(navigation::Detail),
    #[cfg(any(feature = "python", test))]
    Assertion(assertion::Detail),
    Attempt(&'static str, bool, bool),
    Delay(u64),
    Detail(&'static str),
    Blocked(String),
    Performing(&'static str),
}

// Finite assertions retain every repetition. Unlimited waits must stay bounded.
#[derive(Default)]
pub(crate) struct CallLog<'a>(Vec<Event<'a>>, usize, bool);

// Prefer the shortest period when two blocks cover the same number of lines.
fn block(lines: &[Event<'_>]) -> (usize, usize) {
    let mut best = (1, 1);
    for width in 1..=lines.len() / 2 {
        let unit = &lines[..width];
        let count = lines.chunks_exact(width).take_while(|b| *b == unit).count();
        if count > 1 && count * width > best.0 * best.1 {
            best = (width, count);
        }
    }
    best
}

impl Event<'_> {
    fn bytes(&self) -> usize {
        match self {
            Self::Resolved(s) | Self::Blocked(s) | Self::Checkpoint(s) | Self::WaitState(s) => {
                s.len()
            }
            Self::Navigation(detail) => detail.bytes(),
            #[cfg(any(feature = "python", test))]
            Self::Assertion(detail) => detail.bytes(),
            Self::Waiting(_)
            | Self::Detached
            | Self::Attempt(..)
            | Self::Delay(_)
            | Self::Detail(_)
            | Self::Performing(_) => 0,
        }
    }
}

impl<'a> CallLog<'a> {
    pub fn push(&mut self, event: Event<'a>) {
        if self.2 {
            self.0.push(event);
            return;
        }
        // Keep a full minute of ordinary retries and cap variable-length previews.
        let bytes = event.bytes();
        if bytes > 1024 * 1024 {
            return;
        }
        while self.0.len() >= MAX_EVENTS || self.1 + bytes > 1024 * 1024 {
            let start = usize::from(matches!(
                self.0.first(),
                Some(
                    Event::Waiting(_)
                        | Event::WaitState(_)
                        | Event::Navigation(navigation::Detail::Start(_))
                )
            ));
            if start == self.0.len() {
                return;
            }
            let end = self
                .0
                .iter()
                .enumerate()
                .skip(start + 1)
                .find(|(_, e)| matches!(e, Event::Attempt(..)))
                .map_or(start + 1, |(index, _)| index);
            for old in self.0.drain(start..end) {
                self.1 -= old.bytes();
            }
        }
        self.1 += bytes;
        self.0.push(event);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn append(&mut self, other: Self) {
        for event in other.0 {
            self.push(event);
        }
    }

    pub fn render(&self) -> String {
        let mut out = String::from("\nCall log:");
        let mut rest = self.0.as_slice();
        while !rest.is_empty() {
            let (width, count) = block(rest);
            let prefix = format!("{count} × ");
            for (index, event) in rest[..width].iter().enumerate() {
                let outer = matches!(
                    event,
                    Event::Waiting(_)
                        | Event::WaitState(_)
                        | Event::Attempt(..)
                        | Event::Detached
                        | Event::Navigation(navigation::Detail::Start(_))
                );
                #[cfg(any(feature = "python", test))]
                let outer =
                    outer || matches!(event, Event::Assertion(assertion::Detail::Message(_)));
                out.push_str(if outer { "\n  " } else { "\n    " });
                if count > 1 && index == 0 {
                    out.push_str(&prefix);
                } else {
                    if count > 1 {
                        out.push_str(&" ".repeat(prefix.chars().count() - 2));
                    }
                    out.push_str("- ");
                }
                match event {
                    Event::Navigation(detail) => {
                        let _ = write!(out, "{detail}");
                    }
                    Event::Waiting(selector) => {
                        let _ = write!(out, "waiting for {}", crate::selector::render(selector));
                    }
                    Event::Checkpoint(text) | Event::WaitState(text) => out.push_str(text),
                    Event::Detached => out.push_str("element was detached from the DOM, retrying"),
                    Event::Resolved(node) => {
                        let _ = write!(out, "locator resolved to {node}");
                    }
                    #[cfg(any(feature = "python", test))]
                    Event::Assertion(detail) => {
                        let _ = write!(out, "{detail}");
                    }
                    Event::Attempt(name, retry, trial) => {
                        out.push_str(if *retry { "retrying " } else { "attempting " });
                        let _ = write!(out, "{name} action");
                        if *trial {
                            out.push_str(" (trial run)");
                        }
                    }
                    Event::Delay(ms) => {
                        let _ = write!(out, "waiting {ms}ms");
                    }
                    Event::Detail(detail) => out.push_str(detail),
                    Event::Blocked(node) => {
                        let _ = write!(out, "{node} intercepts pointer events");
                    }
                    Event::Performing(name) => {
                        let _ = write!(out, "performing {name} action");
                    }
                }
            }
            rest = &rest[width * count..];
        }
        out
    }
}
