use super::{too_large, Limits, MAX_BYTES};
use crate::{RwError, RwResult};
use serde_json::Value;

pub(super) enum Child {
    Text(String, usize),
    Node(usize),
}

#[derive(Default)]
pub(super) struct Node {
    pub role: String,
    pub name: String,
    pub slot: usize,
    pub states: Vec<(&'static str, Value)>,
    pub props: Vec<(&'static str, String)>,
    pub reference: Option<String>,
    pub hidden: bool,
    pub bounds: Option<[i64; 4]>,
    pub children: Vec<Child>,
}

// Index zero is the fragment. Edges are indices so even dropping a very deep tree is iterative.
pub(super) struct Tree(pub Vec<Node>, pub bool);

pub(super) fn whitespace(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

pub(super) fn normalize(text: &mut String) -> RwResult<()> {
    if !text.contains(|c| whitespace(c) || matches!(c, '\u{200b}' | '\u{ad}')) {
        return Ok(());
    }
    let mut space = false;
    let mut result = String::new();
    result.try_reserve(text.len()).map_err(|_| too_large())?;
    for c in text.chars() {
        if matches!(c, '\u{200b}' | '\u{ad}') {
            continue;
        }
        if whitespace(c) {
            space = !result.is_empty();
        } else {
            if space {
                result.push(' ');
                space = false;
            }
            result.push(c);
        }
    }
    *text = result;
    Ok(())
}

pub(super) fn malformed() -> RwError {
    RwError::Message("Invalid accessibility snapshot data".into())
}

// In the order of the shared state readers. A negative tag encodes an applicable
// false state in one slot, distinct from an unsupported or absent state.
const STATES: [&str; 8] = [
    "checked", "disabled", "expanded", "invalid", "level", "pressed", "required", "selected",
];

impl Node {
    fn read(row: Vec<Value>) -> Option<Self> {
        let string = |value| match value {
            Value::String(s) => Some(s),
            _ => None,
        };
        let mut fields = row.into_iter().peekable();
        let mut node = Self {
            role: string(fields.next()?)?,
            ..Self::default()
        };
        if fields.peek().is_some_and(Value::is_string) {
            node.name = string(fields.next()?)?;
        }
        while let Some(tag) = fields.next() {
            match tag.as_i64()? {
                i @ -8..=-1 => {
                    let key = STATES[(-1 - i) as usize];
                    let value = if key == "level" {
                        0.into()
                    } else {
                        false.into()
                    };
                    node.states.push((key, value));
                }
                i @ 0..=7 => {
                    let mut value = fields.next()?;
                    if !value.is_number()
                        && !matches!(value.as_str(), Some("mixed" | "grammar" | "spelling"))
                    {
                        return None;
                    }
                    if value == 1 && i != 4 {
                        value = true.into();
                    }
                    node.states.push((STATES[i as usize], value));
                }
                8 => node.props.push(("url", string(fields.next()?)?)),
                9 => {
                    let text = string(fields.next()?)?;
                    if text != node.name {
                        node.props.push(("placeholder", text));
                    }
                }
                10 => node.reference = Some(format!("e{}", fields.next()?.as_u64()?)),
                12 => node.hidden = true,
                11 => {
                    let mut rect = [0; 4];
                    for coord in &mut rect {
                        let n = fields.next()?.as_f64()?;
                        *coord = (n.floor() + if n - n.floor() >= 0.5 { 1.0 } else { 0.0 }) as i64;
                    }
                    node.bounds = Some(rect);
                }
                _ => return None,
            }
        }
        Some(node)
    }

    fn append(&mut self, text: String, slot: usize) -> RwResult<()> {
        if let Some(Child::Text(last, _)) = self.children.last_mut() {
            last.try_reserve(text.len()).map_err(|_| too_large())?;
            last.push_str(&text);
        } else {
            self.children.try_reserve(1).map_err(|_| too_large())?;
            self.children.push(Child::Text(text, slot));
        }
        Ok(())
    }

    pub fn text(&self) -> Option<&str> {
        match self.children.as_slice() {
            [Child::Text(text, _)] => Some(text),
            _ => None,
        }
    }

    fn finish(&mut self) -> RwResult<()> {
        for child in &mut self.children {
            if let Child::Text(text, _) = child {
                normalize(text)?;
            }
        }
        self.children
            .retain(|child| !matches!(child, Child::Text(s, _) if s.is_empty()));
        if self.text() == Some(self.name.as_str()) {
            self.children.clear();
        }
        Ok(())
    }
}

impl Tree {
    #[cfg(test)]
    pub fn read(wire: &str) -> RwResult<Self> {
        Self::decode(wire, false, Limits::default())
    }

    // Read one shallow token at a time. A flat stream of tiny values should
    // never allocate a second DOM-sized Vec<Value>.
    pub(super) fn decode(wire: &str, agent: bool, limits: Limits<'_>) -> RwResult<Self> {
        if wire.len() > MAX_BYTES {
            return Err(too_large());
        }
        let mut input = wire
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .ok_or_else(malformed)?;
        let mut nodes = vec![Node {
            role: "fragment".into(),
            ..Node::default()
        }];
        let mut parents = Vec::new();
        let mut current = 0usize;
        let mut memory = wire.len();
        let mut slot = 0;
        while !input.is_empty() {
            limits.check()?;
            let mut stream = serde_json::Deserializer::from_str(input).into_iter::<Value>();
            let token = stream.next().ok_or_else(malformed)??;
            input = &input[stream.byte_offset()..];
            if !input.is_empty() {
                input = input.strip_prefix(',').ok_or_else(malformed)?;
            }
            let current_slot = slot;
            slot += 2;
            match token {
                Value::Array(row) => {
                    memory +=
                        std::mem::size_of::<Node>() + row.len() * std::mem::size_of::<Value>();
                    parents.try_reserve(1).map_err(|_| too_large())?;
                    parents.push(current);
                    current = nodes.len();
                    nodes.try_reserve(1).map_err(|_| too_large())?;
                    let mut node = Node::read(row).ok_or_else(malformed)?;
                    node.slot = current_slot;
                    nodes.push(node);
                }
                Value::String(text) => nodes[current].append(text, current_slot)?,
                Value::Number(n) if n.as_u64() == Some(1) => {
                    nodes[current].append(" ".into(), current_slot)?
                }
                Value::Number(n) if n.as_u64() == Some(0) => {
                    let id = current;
                    current = parents.pop().ok_or_else(malformed)?;
                    nodes[id].finish()?;
                    let child = &nodes[id];
                    let mut keep = id;
                    if !agent && child.role == "generic" && child.name.is_empty() {
                        match child.children.as_slice() {
                            [] => continue,
                            [Child::Node(only)] if nodes[*only].reference.is_some() => keep = *only,
                            _ => {}
                        }
                    }
                    nodes[current]
                        .children
                        .try_reserve(1)
                        .map_err(|_| too_large())?;
                    nodes[current].children.push(Child::Node(keep));
                }
                _ => return Err(malformed()),
            }
            if memory > crate::CDP_WEBSOCKET_MAX_BYTES {
                return Err(too_large());
            }
        }
        if current != 0 {
            return Err(malformed());
        }
        nodes[0].finish()?;
        limits.check()?;
        Ok(Self(nodes, agent))
    }
}
