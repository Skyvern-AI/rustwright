use super::{CallLog, Event};
use std::fmt::{self, Display};
use std::sync::Arc;

// Page checks do not install the selector runtime. Only a mismatch returns root metadata.
pub(crate) type Root = (String, Vec<(String, String)>, bool);

#[derive(PartialEq)]
pub(crate) enum Detail {
    Message(String),
    Document(Box<Root>),
    Count(usize),
    Unexpected(Arc<str>, bool),
    Navigation(Option<String>, bool),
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
            Self::Document(root) => {
                let (tag, attributes, children) = root.as_ref();
                let mut attrs: Vec<_> = attributes
                    .iter()
                    .filter(|(name, _)| name != "style")
                    .map(|(name, value)| format!(" {name}=\"{value}\""))
                    .collect();
                attrs.sort_by_key(|attr| attr.encode_utf16().count());
                let attrs = truncate(&attrs.concat(), 500)
                    .replace('\n', "↵")
                    .replace('\t', "⇆");
                let content = if *children { "…" } else { "" };
                write!(f, "locator resolved to <{tag}{attrs}>{content}</{tag}>")
            }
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
                    write!(f, " \"{}\"", truncate(url, 200))?;
                }
                if *waiting {
                    f.write_str(" navigation to finish...")?;
                }
                Ok(())
            }
        }
    }
}
