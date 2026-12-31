use super::{CallLog, Event};
use std::fmt::{self, Display};
use std::sync::Arc;

#[derive(PartialEq)]
pub(crate) enum Detail {
    Message(String),
    Count(usize),
    Unexpected(Arc<str>, bool),
    Navigation(Option<String>, bool),
}

impl Detail {
    pub fn navigation(url: Option<&str>, waiting: bool) -> Self {
        Self::Navigation(url.map(|s| truncate(s, 200)), waiting)
    }

    pub(super) fn bytes(&self) -> usize {
        match self {
            Self::Message(s) | Self::Navigation(Some(s), _) => s.len(),
            Self::Unexpected(value, _) => value.len(),
            Self::Count(_) | Self::Navigation(None, _) => 0,
        }
    }
}

impl CallLog<'_> {
    pub fn for_assertion(finite: bool) -> Self {
        Self(Vec::new(), 0, finite)
    }

    pub fn detail(&mut self, detail: Detail) {
        self.push(Event::Assertion(detail));
    }

    // A resolution precedes each unexpected value. Share repeated large values.
    pub fn unexpected(&mut self, raw: &str, quoted: bool) {
        let value = match self.0.iter().rev().nth(1) {
            Some(Event::Assertion(Detail::Unexpected(previous, _))) if previous.as_ref() == raw => {
                previous.clone()
            }
            _ => raw.into(),
        };
        self.detail(Detail::Unexpected(value, quoted));
    }

    #[cfg(feature = "python")]
    pub fn append(&mut self, other: Self) {
        self.0.extend(other.0);
        self.1 += other.1;
    }
}

fn truncate(text: &str, limit: usize) -> String {
    let mut short = text.chars().take(limit).collect::<String>();
    if short.len() != text.len() {
        short.pop();
        short.push('…');
    }
    short
}

impl Display for Detail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(message) => f.write_str(message.trim()),
            Self::Count(n) => {
                let plural = if *n == 1 { "" } else { "s" };
                write!(f, "locator resolved to {n} element{plural}")
            }
            Self::Unexpected(raw, quoted) => {
                let decoded = if *quoted {
                    serde_json::from_str::<String>(raw).ok()
                } else {
                    None
                };
                let value = decoded.as_deref().unwrap_or(raw);
                write!(f, "unexpected value \"{value}\"")
            }
            Self::Navigation(url, waiting) => {
                f.write_str(if *waiting {
                    "waiting for"
                } else {
                    "navigated to"
                })?;
                if let Some(url) = url {
                    write!(f, " \"{url}\"")?;
                }
                if *waiting {
                    f.write_str(" navigation to finish...")?;
                }
                Ok(())
            }
        }
    }
}
