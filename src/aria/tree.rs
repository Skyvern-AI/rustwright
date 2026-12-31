use super::{too_large, Limits, MAX_BYTES};
use crate::{RwError, RwResult};
use serde_json::Value;

pub(super) fn tree_limit() -> RwError {
    RwError::Message("Accessibility tree exceeds the 256 MiB size limit".into())
}

#[derive(Default)]
struct Size(usize);

impl Size {
    fn charge(&mut self, bytes: usize) -> RwResult<()> {
        self.0 = self.0.checked_add(bytes).ok_or_else(tree_limit)?;
        if self.0 > crate::CDP_WEBSOCKET_MAX_BYTES {
            return Err(tree_limit());
        }
        Ok(())
    }

    fn grow<T>(&mut self, items: &mut Vec<T>) -> RwResult<()> {
        if items.len() == items.capacity() {
            let extra = items.len().max(1);
            self.charge(extra * std::mem::size_of::<T>())?;
            items.try_reserve_exact(extra).map_err(|_| tree_limit())?;
        }
        Ok(())
    }
}

pub(super) fn units(s: &str) -> usize {
    let mut chars = s.chars();
    let mut n = 0;
    while let Some(c) = chars.next() {
        if c == '\u{e000}' {
            chars.nth(3);
        }
        n += c.len_utf16();
    }
    n
}

pub(super) enum Child {
    Text(String),
    Node(usize),
}

#[derive(Default)]
pub(super) struct Node {
    pub role: String,
    pub name: String,
    pub states: Vec<(&'static str, Value)>,
    pub props: Vec<(&'static str, String)>,
    pub reference: Option<String>,
    pub hidden: bool,
    pub cursor: bool,
    pub contributors: Vec<u64>,
    pub bounds: Option<[i64; 4]>,
    pub children: Vec<Child>,
}

// Index zero is the fragment. Edges are indices so even dropping a very deep tree is iterative.
pub(super) struct Tree {
    pub nodes: Vec<Node>,
    pub agent: bool,
    pub bytes: usize,
    pub sequence: u64,
    pub frames: Vec<(usize, i64)>,
}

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
pub(super) const STATES: [&str; 8] = [
    "checked", "disabled", "expanded", "invalid", "level", "pressed", "required", "selected",
];

impl Node {
    fn read(row: Vec<Value>, strings: &[Value]) -> Option<Self> {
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
                8 => {
                    let v = fields.next()?;
                    let url = if let Some(id) = v.as_u64() {
                        strings.get(id as usize)?.as_str()?.to_owned()
                    } else {
                        string(v)?
                    };
                    node.props.push(("url", url));
                }
                13 => {
                    node.name = strings
                        .get(fields.next()?.as_u64()? as usize)?
                        .as_str()?
                        .to_owned()
                }
                9 => {
                    let text = string(fields.next()?)?;
                    if text != node.name {
                        node.props.push(("placeholder", text));
                    }
                }
                10 => node.reference = Some(format!("e{}", fields.next()?.as_u64()?)),
                12 => node.hidden = true,
                15 => node.cursor = true,
                16 => {
                    let index = node.states.partition_point(|(key, _)| {
                        matches!(*key, "checked" | "disabled" | "expanded")
                    });
                    node.states.insert(index, ("active", true.into()));
                }
                17 => node.contributors.push(fields.next()?.as_u64()?),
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

    fn append(&mut self, text: String, size: &mut Size) -> RwResult<()> {
        if let Some(Child::Text(last)) = self.children.last_mut() {
            if text.len() > last.capacity() - last.len() {
                let target = (last.len() + text.len()).max(last.capacity() * 2);
                size.charge(target - last.capacity())?;
                last.try_reserve_exact(target - last.len())
                    .map_err(|_| tree_limit())?;
            }
            last.push_str(&text);
        } else {
            size.grow(&mut self.children)?;
            self.children.push(Child::Text(text));
        }
        Ok(())
    }

    pub fn text(&self) -> Option<&str> {
        match self.children.as_slice() {
            [Child::Text(text)] => Some(text),
            _ => None,
        }
    }

    pub(super) fn finish(&mut self) -> RwResult<()> {
        for child in &mut self.children {
            if let Child::Text(text) = child {
                normalize(text)?;
            }
        }
        self.children
            .retain(|child| !matches!(child, Child::Text(s) if s.is_empty()));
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
        Self::unpack(wire, agent, limits, &[])
    }

    pub(super) fn unpack(
        wire: &str,
        agent: bool,
        limits: Limits<'_>,
        strings: &[Value],
    ) -> RwResult<Self> {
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
        let mut size = Size(wire.len() + std::mem::size_of::<Node>());
        let mut sequence = 0;
        let mut ai = false;
        while !input.is_empty() {
            limits.check()?;
            let mut stream = serde_json::Deserializer::from_str(input).into_iter::<Value>();
            let token = stream.next().ok_or_else(malformed)??;
            input = &input[stream.byte_offset()..];
            if !input.is_empty() {
                input = input.strip_prefix(',').ok_or_else(malformed)?;
            }
            match token {
                Value::Array(row) if row.first().is_some_and(|tag| tag == &14) => {
                    ai = true;
                    nodes[0].props.push((
                        "baseURI",
                        row.get(1)
                            .and_then(Value::as_str)
                            .ok_or_else(malformed)?
                            .to_owned(),
                    ));
                    sequence = row.get(2).and_then(Value::as_u64).ok_or_else(malformed)?;
                }
                Value::Array(row) => {
                    size.grow(&mut parents)?;
                    parents.push(current);
                    current = nodes.len();
                    size.grow(&mut nodes)?;
                    let node = Node::read(row, strings).ok_or_else(malformed)?;
                    size.charge(
                        node.contributors.capacity() * 8
                            + node.states.capacity() * std::mem::size_of::<(&str, Value)>()
                            + node.props.capacity() * std::mem::size_of::<(&str, String)>()
                            + node.reference.as_ref().map_or(0, String::capacity),
                    )?;
                    if !strings.is_empty() {
                        size.charge(
                            node.name.len()
                                + node.props.iter().map(|(_, s)| s.len()).sum::<usize>(),
                        )?;
                    }
                    nodes.push(node);
                }
                Value::String(text) => nodes[current].append(text, &mut size)?,
                Value::Number(n) if n.as_u64() == Some(1) => {
                    nodes[current].append(" ".into(), &mut size)?
                }
                Value::Number(n) if n.as_u64() == Some(0) => {
                    let id = current;
                    current = parents.pop().ok_or_else(malformed)?;
                    if !ai {
                        nodes[id].finish()?;
                    }
                    let child = &nodes[id];
                    let mut keep = id;
                    if !ai && !agent && child.role == "generic" && child.name.is_empty() {
                        match child.children.as_slice() {
                            [] => continue,
                            [Child::Node(only)] if nodes[*only].reference.is_some() => keep = *only,
                            _ => {}
                        }
                    }
                    size.grow(&mut nodes[current].children)?;
                    nodes[current].children.push(Child::Node(keep));
                }
                Value::Number(n) => {
                    let id = n
                        .as_u64()
                        .and_then(|n| n.checked_sub(2))
                        .ok_or_else(malformed)?;
                    let text = strings
                        .get(id as usize)
                        .and_then(Value::as_str)
                        .ok_or_else(malformed)?;
                    size.charge(text.len())?;
                    nodes[current].append(text.to_owned(), &mut size)?;
                }
                _ => return Err(malformed()),
            }
        }
        if current != 0 {
            return Err(malformed());
        }
        if !ai {
            nodes[0].finish()?;
        }
        limits.check()?;
        Ok(Self {
            nodes,
            agent,
            bytes: size.0,
            sequence,
            frames: Vec::new(),
        })
    }
}
