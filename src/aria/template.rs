use super::tree::{normalize, whitespace};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Contain,
    Equal,
    Deep,
}

#[derive(Default)]
pub(super) struct Text {
    pub raw: String,
    pub normalized: String,
    pub regex: Option<usize>,
}

#[derive(Default)]
pub(super) struct Pattern {
    pub role: String,
    pub name: Text,
    pub text: Option<Text>,
    pub props: Vec<(String, Text)>,
    pub states: Vec<(String, Value)>,
    pub children: Vec<usize>,
    pub mode: Option<Mode>,
}

#[derive(Default)]
pub(crate) struct Template {
    pub(super) nodes: Vec<Pattern>,
    pub(super) root: usize,
    sources: Vec<String>,
    indices: std::collections::HashMap<String, usize>,
}

type Parsed<T> = Result<T, String>;

impl Template {
    fn regex(&mut self, source: &str) -> usize {
        if let Some(&id) = self.indices.get(source) {
            return id;
        }
        let id = self.sources.len();
        self.indices.insert(source.to_owned(), id);
        self.sources.push(source.to_owned());
        id
    }

    // Each source carries a field mask (text, URL) and the name filters
    // that can reach it. Other properties are never evaluated.
    pub(crate) fn probes(&self) -> Value {
        let mut specs: Vec<_> = self.sources.iter().map(|s| (s, 0u8, Vec::new())).collect();
        for node in &self.nodes {
            if let Some(id) = node.name.regex {
                let flags: Vec<_> = node
                    .states
                    .iter()
                    .filter_map(|(k, v)| {
                        super::tree::STATES
                            .iter()
                            .position(|s| *s == k.as_str())
                            .map(|i| (i, v))
                    })
                    .collect();
                specs[id].2.push((&node.role, flags));
            }
            if let Some(id) = node.text.as_ref().and_then(|t| t.regex) {
                specs[id].1 |= 1;
            }
            if let Some(id) = node
                .props
                .iter()
                .rev()
                .find(|(k, _)| k == "url")
                .and_then(|(_, t)| t.regex)
            {
                specs[id].1 |= 2;
            }
        }
        serde_json::json!(specs)
    }

    fn text(&mut self, raw: String) -> Parsed<Text> {
        let regex = raw
            .strip_prefix('/')
            .and_then(|s| s.strip_suffix('/'))
            .map(|s| self.regex(s));
        let mut normalized = raw.clone();
        normalize(&mut normalized).map_err(|e| e.to_string())?;
        Ok(Text {
            raw,
            normalized,
            regex,
        })
    }

    fn push(&mut self, parent: usize, child: Pattern) -> usize {
        let index = self.nodes.len();
        self.nodes.push(child);
        self.nodes[parent].children.push(index);
        index
    }

    #[cfg(test)]
    pub(crate) fn parse(source: &str) -> Parsed<Self> {
        Self::prepare(source, None, None)
    }

    pub(crate) fn prepare(
        source: &str,
        deadline: Option<crate::OperationDeadline>,
        cancel: Option<&crate::CancelToken>,
    ) -> Parsed<Self> {
        let limits = super::Limits { deadline, cancel };
        let mut result = Self::default();
        result.nodes.push(Pattern {
            role: "fragment".into(),
            ..Pattern::default()
        });
        // Use the wire's lossless encoding for literals, including a literal marker.
        let escaped;
        let source = if source.contains('\u{e000}') {
            escaped = source.replace('\u{e000}', "\u{e000}e000");
            &escaped
        } else {
            source
        };
        let lines: Vec<_> = source.lines().collect();
        let mut document = false;
        let mut ended = false;
        let mut path: Vec<(usize, Option<usize>)> = Vec::new();
        let base = original_indent(&lines);
        let mut line = 0;
        while line < lines.len() {
            limits.check().map_err(|e| e.to_string())?;
            let original = lines[line];
            let number = line + 1;
            line += 1;
            let item = original.trim_start();
            if item.is_empty() || item.starts_with('#') {
                continue;
            }
            let indent = original.len() - item.len();
            if original[..indent].contains('\t') {
                return Err(yaml_error(
                    original,
                    number,
                    indent,
                    "Tabs are not allowed as indentation",
                ));
            }
            if ended || (item.trim_end() == "---" && document) {
                return Err(yaml_error(
                    original,
                    number,
                    indent,
                    "Multiple YAML documents are not supported",
                ));
            }
            document = true;
            if item.trim_end() == "---" {
                continue;
            }
            if item.trim_end() == "..." {
                ended = true;
                continue;
            }
            if item.starts_with(['[', '{']) {
                return Err(yaml_error(
                    original,
                    number,
                    indent,
                    "Flow collections are not supported",
                ));
            }
            let Some(rest) = item
                .strip_prefix('-')
                .filter(|s| s.is_empty() || s.starts_with(whitespace))
            else {
                return Err(
                    "Aria snapshot must be a YAML sequence, elements starting with \" -\"".into(),
                );
            };
            let mut sibling = None;
            while path.last().is_some_and(|&(col, _)| col >= indent) {
                sibling = path.pop();
            }
            if sibling.is_some_and(|(col, _)| col != indent)
                || path.last().is_some_and(|(col, _)| indent < col + 2)
            {
                return Err(yaml_error(
                    original,
                    number,
                    indent,
                    "All sequence items must start at the same column",
                ));
            }
            let parent = match path.last() {
                Some(&(_, Some(id))) => id,
                Some(_) => {
                    return Err(yaml_error(
                        original,
                        number,
                        indent,
                        "All sequence items must start at the same column",
                    ))
                }
                None if indent == base => 0,
                None => {
                    return Err(yaml_error(
                        original,
                        number,
                        indent,
                        "All sequence items must start at the same column",
                    ))
                }
            };
            let rest = rest.trim_start();
            let column = original.len() - rest.len();
            let mut folded = rest.to_owned();
            let first = split_mapping(rest);
            let scalar_part = first.1.unwrap_or(rest).trim_start();
            let min = if first.1.is_some() { column } else { indent };
            if !scalar_part.is_empty() && !scalar_part.starts_with(['|', '>', '#']) {
                let mut blanks = 0;
                while let Some(&next) = lines.get(line) {
                    limits.check().map_err(|e| e.to_string())?;
                    let part = next.trim_start();
                    if part.is_empty() {
                        blanks += 1;
                        line += 1;
                        continue;
                    }
                    let width = next.len() - part.len();
                    if width <= min
                        || part.starts_with('#')
                        || part == "-"
                        || part.starts_with("- ")
                    {
                        break;
                    }
                    if next[..width].contains('\t') {
                        return Err(yaml_error(
                            next,
                            line + 1,
                            width,
                            "Tabs are not allowed as indentation",
                        ));
                    }
                    if scalar_part.starts_with('"') && folded.ends_with('\\') {
                        folded.pop();
                    } else if blanks == 0 {
                        folded.push(' ');
                    } else {
                        folded.push_str(&"\n".repeat(blanks));
                    }
                    folded.push_str(part.trim_end());
                    blanks = 0;
                    line += 1;
                }
            }
            let rest = folded.as_str();
            let (key, value) = split_mapping(rest);
            let mapped = value.is_some();
            let (key, scalar_key) = scalar(key, &lines, &mut line, indent)?;
            if !scalar_key {
                return Err(if value.is_some() {
                    "Only string keys are supported"
                } else {
                    "Sequence items should be strings or maps"
                }
                .into());
            }
            let mut branch = None;
            let value = if let Some(v) = value {
                let v = v.trim_start();
                if v.starts_with(['[', '{']) {
                    return Err(yaml_error(
                        original,
                        number,
                        column,
                        "Flow collections are not supported",
                    ));
                }
                if split_mapping(v).1.is_some() {
                    return Err(yaml_error(
                        original,
                        number,
                        original.len().saturating_sub(v.len()),
                        "Nested mappings are not allowed in compact mappings",
                    ));
                }
                if v.is_empty() || v.starts_with('#') {
                    None
                } else {
                    Some(scalar(v, &lines, &mut line, column).map_err(|message| {
                        let pos = original.find('\\').unwrap_or(column);
                        yaml_error(original, number, pos, &message)
                    })?)
                }
            } else {
                None
            };

            if mapped && key == "text" {
                let Some((value, true)) = value else {
                    return Err("Text value should be a string".into());
                };
                let text = result.text(value)?;
                result.push(
                    parent,
                    Pattern {
                        text: Some(text),
                        ..Pattern::default()
                    },
                );
            } else if mapped && key.starts_with('/') {
                if key == "/children" {
                    result.nodes[parent].mode =
                        Some(match value.as_ref().map(|(s, _)| s.as_str()) {
                            Some("contain") => Mode::Contain,
                            Some("equal") => Mode::Equal,
                            Some("deep-equal") => Mode::Deep,
                            _ => return Err(
                                "Strict value should be \"contain\", \"equal\" or \"deep-equal\""
                                    .into(),
                            ),
                        });
                } else {
                    let Some((value, true)) = value else {
                        return Err("Property value should be a string".into());
                    };
                    let text = result.text(value)?;
                    result.nodes[parent].props.push((key[1..].to_owned(), text));
                }
            } else {
                let node = Key::new(&key).parse(&mut result)?;
                let index = result.push(parent, node);
                if let Some((value, string)) = value {
                    if !string && matches!(value.as_str(), "null" | "Null" | "NULL" | "~") {
                        return Err("Node value should be a string or a sequence".into());
                    }
                    let text = result.text(value)?;
                    result.push(
                        index,
                        Pattern {
                            text: Some(text),
                            ..Pattern::default()
                        },
                    );
                } else if mapped {
                    let nested = lines[line..]
                        .iter()
                        .find(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#'));
                    if !nested.is_some_and(|s| s.len() - s.trim_start().len() > indent) {
                        return Err("Node value should be a string or a sequence".into());
                    }
                    branch = Some(index);
                }
            }
            path.push((indent, branch));
        }
        if path.is_empty() {
            return Err(
                "Aria snapshot must be a YAML sequence, elements starting with \" -\"".into(),
            );
        }
        if let [id] = result.nodes[0].children.as_slice() {
            if matches!(result.nodes[0].mode, None | Some(Mode::Contain)) {
                result.root = *id;
            }
        }
        Ok(result)
    }
}

fn original_indent(lines: &[&str]) -> usize {
    lines
        .iter()
        .find(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#') && s.trim() != "---")
        .map_or(0, |s| s.len() - s.trim_start().len())
}

fn yaml_error(line: &str, number: usize, offset: usize, message: &str) -> String {
    let column = line.get(..offset).unwrap_or(line).encode_utf16().count();
    format!(
        "{message} at line {number}, column {}:\n\n{line}\n{}^\n",
        column + 1,
        " ".repeat(column)
    )
}

// Only a quote at the start makes the YAML scalar quoted. Quotes inside a
// plain role key belong to the role grammar.
fn split_mapping(input: &str) -> (&str, Option<&str>) {
    let mut quote = input.chars().next().filter(|c| matches!(*c, '\'' | '"'));
    let mut escaped = false;
    let mut previous_space = true;
    let mut chars = input.char_indices().peekable();
    if quote.is_some() {
        chars.next();
    }
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if q == '"' && c == '\\' {
                escaped = true;
            } else if c == q {
                if q == '\'' && chars.peek().is_some_and(|(_, ch)| *ch == q) {
                    chars.next();
                } else {
                    quote = None;
                }
            }
        } else if c == ':' && chars.peek().is_none_or(|(_, ch)| whitespace(*ch)) {
            return (input[..i].trim_end(), Some(&input[i + 1..]));
        } else if c == '#' && previous_space {
            return (input[..i].trim_end(), None);
        }
        previous_space = whitespace(c);
    }
    (input.trim_end(), None)
}

fn scalar(input: &str, lines: &[&str], at: &mut usize, indent: usize) -> Parsed<(String, bool)> {
    let s = split_mapping(input).0;
    if s.starts_with(['[', '{']) {
        return Err("Flow collections are not supported".into());
    }
    if s.starts_with(['|', '>']) {
        let mut number = false;
        let mut chomp = false;
        for c in s[1..].chars() {
            match c {
                '1'..='9' if !number => number = true,
                '+' | '-' if !chomp => chomp = true,
                _ => return Err("Invalid block scalar header".into()),
            }
        }
        let folded = s.starts_with('>');
        let mut text = String::new();
        let mut margin = s
            .chars()
            .find_map(|c| c.to_digit(10))
            .map(|n| indent + n as usize);
        let mut previous_blank = true;
        while let Some(&line) = lines.get(*at) {
            let blank = line.trim().is_empty();
            let width = line.len() - line.trim_start_matches(' ').len();
            if !blank && (width <= indent || margin.is_some_and(|m| m > width)) {
                break;
            }
            *at += 1;
            if !text.is_empty() {
                text.push(if folded && !previous_blank && !blank {
                    ' '
                } else {
                    '\n'
                });
            }
            if !blank {
                text.push_str(&line[*margin.get_or_insert(width)..]);
            }
            previous_blank = blank;
        }
        if !s.contains('+') {
            text.truncate(text.trim_end_matches('\n').len());
        }
        if !s.contains('-') && !text.is_empty() {
            text.push('\n');
        }
        return Ok((text, true));
    }
    if let Some(inner) = s.strip_prefix('\'') {
        let body = inner.strip_suffix('\'').ok_or("Missing closing 'quote")?;
        return Ok((body.replace("''", "'"), true));
    }
    if s.starts_with('"') {
        let mut chars = s
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .ok_or("Missing closing \"quote")?
            .chars();
        let mut decoded = String::new();
        while let Some(c) = chars.next() {
            if c != '\\' {
                decoded.push(c);
                continue;
            }
            let escaped = chars.next().ok_or("Invalid escape sequence")?;
            let value = match escaped {
                '0' => '\0',
                'a' => '\x07',
                'b' => '\x08',
                't' => '\t',
                'n' => '\n',
                'v' => '\x0b',
                'f' => '\x0c',
                'r' => '\r',
                'e' => '\x1b',
                'N' => '\u{85}',
                '_' => '\u{a0}',
                'L' => '\u{2028}',
                'P' => '\u{2029}',
                ' ' | '"' | '/' | '\\' => escaped,
                'x' | 'u' | 'U' => {
                    let count = if escaped == 'x' {
                        2
                    } else if escaped == 'u' {
                        4
                    } else {
                        8
                    };
                    let digits: String = chars.by_ref().take(count).collect();
                    if digits.len() != count {
                        return Err("Invalid Unicode escape".into());
                    }
                    let mut code =
                        u32::from_str_radix(&digits, 16).map_err(|_| "Invalid Unicode escape")?;
                    if (0xd800..=0xdbff).contains(&code) {
                        if let Some(low) = chars
                            .as_str()
                            .strip_prefix(r"\u")
                            .and_then(|s| s.get(..4))
                            .and_then(|s| u32::from_str_radix(s, 16).ok())
                            .filter(|n| (0xdc00..=0xdfff).contains(n))
                        {
                            chars.nth(5);
                            code = 0x10000 + ((code - 0xd800) << 10) + low - 0xdc00;
                        }
                    }
                    if code == 0xe000 || (0xd800..=0xdfff).contains(&code) {
                        decoded.push_str(&format!("\u{e000}{code:04x}"));
                        continue;
                    }
                    char::from_u32(code).ok_or("Invalid Unicode escape")?
                }
                _ => return Err(format!("Invalid escape sequence \\{escaped}")),
            };
            decoded.push(value);
        }
        return Ok((decoded, true));
    }
    let numeric = s.parse::<f64>().ok();
    let typed = numeric.is_some()
        || matches!(
            s,
            "" | "true"
                | "True"
                | "TRUE"
                | "false"
                | "False"
                | "FALSE"
                | "~"
                | "null"
                | "Null"
                | "NULL"
        );
    let value = if let Some(n) = numeric {
        n.to_string()
    } else if typed {
        s.to_ascii_lowercase()
    } else {
        s.to_owned()
    };
    Ok((value, !typed))
}

struct Key<'a> {
    whole: &'a str,
    rest: &'a str,
}

impl<'a> Key<'a> {
    fn new(s: &'a str) -> Self {
        Self { whole: s, rest: s }
    }

    fn error(&self, msg: &str, pos: &str) -> String {
        let offset = self.whole[..self.whole.len() - pos.len()]
            .encode_utf16()
            .count();
        format!("{msg}:\n\n{}\n{}^\n", self.whole, " ".repeat(offset))
    }

    fn take(&mut self, test: impl Fn(char) -> bool) -> &'a str {
        let old = self.rest;
        self.rest = old.trim_start_matches(test);
        &old[..old.len() - self.rest.len()]
    }

    fn quoted(&mut self, delimiter: char) -> Parsed<String> {
        let mut out = String::new();
        let mut class = false;
        while let Some(c) = self.rest.chars().next() {
            self.rest = &self.rest[c.len_utf8()..];
            if c == delimiter && !class {
                return Ok(out);
            }
            if c == '\\' {
                if delimiter == '/' {
                    out.push(c);
                }
                if let Some(next) = self.rest.chars().next() {
                    out.push(next);
                    self.rest = &self.rest[next.len_utf8()..];
                }
            } else {
                if delimiter == '/' && matches!(c, '[' | ']') {
                    class = c == '[';
                }
                out.push(c);
            }
        }
        Err(self.error(
            if delimiter == '/' {
                "Unterminated regex"
            } else {
                "Unterminated string"
            },
            self.rest,
        ))
    }

    fn parse(mut self, template: &mut Template) -> Parsed<Pattern> {
        self.take(whitespace);
        if self.rest.is_empty() {
            return Err(self.error("Unexpected end of input when expecting role", self.rest));
        }
        let mut node = Pattern {
            role: self.take(|c| c.is_ascii_alphabetic()).into(),
            ..Pattern::default()
        };
        self.take(whitespace);
        if let Some(rest) = self.rest.strip_prefix('"') {
            self.rest = rest;
            node.name.normalized = self.quoted('"')?;
            normalize(&mut node.name.normalized).map_err(|e| e.to_string())?;
        } else if let Some(rest) = self.rest.strip_prefix('/') {
            self.rest = rest;
            node.name.regex = Some(template.regex(&self.quoted('/')?));
        }
        loop {
            self.take(whitespace);
            if self.rest.is_empty() {
                return Ok(node);
            }
            let Some(rest) = self.rest.strip_prefix('[') else {
                return Err(self.error("Unexpected input", self.rest));
            };
            self.rest = rest;
            self.take(whitespace);
            if self.rest.is_empty() {
                return Err(self.error(
                    "Unexpected end of input when expecting attribute",
                    self.rest,
                ));
            }
            let mut pos = self.rest;
            let key = self.take(|c| c.is_ascii_alphabetic());
            self.take(whitespace);
            let mut value = "";
            if let Some(rest) = self.rest.strip_prefix('=') {
                self.rest = rest;
                self.take(whitespace);
                pos = self.rest;
                value = self.take(|c| c != ']' && !whitespace(c));
                self.take(whitespace);
            }
            self.rest = self
                .rest
                .strip_prefix(']')
                .ok_or_else(|| self.error("Expected ]", self.rest))?;
            let value = if value.is_empty() { "true" } else { value };
            let required = match key {
                "level" => "a number",
                "checked" | "pressed" => "a boolean or \"mixed\"",
                "invalid" => "a boolean, \"grammar\" or \"spelling\"",
                "active" | "disabled" | "expanded" | "required" | "selected" => "a boolean",
                _ => return Err(self.error(&format!("Unsupported attribute [{key}]"), pos)),
            };
            let state = match (key, value) {
                ("level", n) => n
                    .parse::<f64>()
                    .ok()
                    .filter(|n| !n.is_nan())
                    .map(Value::from),
                (_, "true") => Some(true.into()),
                (_, "false") => Some(false.into()),
                ("checked" | "pressed", "mixed") | ("invalid", "grammar" | "spelling") => {
                    Some(value.into())
                }
                _ => None,
            }
            .ok_or_else(|| {
                self.error(
                    &format!("Value of \"{key}\" attribute must be {required}"),
                    pos,
                )
            })?;
            node.states.retain(|(k, _)| k != key);
            node.states.push((key.to_owned(), state));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_error_positions_follow_the_original_template() {
        for (key, reason, pos) in [
            ("heading \"title", "Unterminated string", 14),
            ("heading /title", "Unterminated regex", 14),
            (
                "heading [level=a]",
                "Value of \"level\" attribute must be a number",
                15,
            ),
            (
                "heading [level=]",
                "Value of \"level\" attribute must be a number",
                15,
            ),
            (
                "heading [expanded=FALSE]",
                "Value of \"expanded\" attribute must be a boolean",
                18,
            ),
            (
                "heading [checked=foo]",
                "Value of \"checked\" attribute must be a boolean or \"mixed\"",
                17,
            ),
            ("heading [bogus]", "Unsupported attribute [bogus]", 9),
            ("heading invalid", "Unexpected input", 8),
        ] {
            let error = Template::parse(&format!("\n    - {key}\n")).err().unwrap();
            assert_eq!(error, format!("{reason}:\n\n{key}\n{}^\n", " ".repeat(pos)));
        }
        assert_eq!(
            Template::parse("- list:\n- button").err().unwrap(),
            "Node value should be a string or a sequence"
        );
        let error = Template::parse("\n      - heading: a:\n").err().unwrap();
        assert_eq!(error, "Nested mappings are not allowed in compact mappings at line 2, column 18:\n\n      - heading: a:\n                 ^\n");
    }

    #[test]
    fn strings_and_slash_patterns_keep_their_distinct_grammars() {
        for invalid in [
            "- group:\n\t- button",
            "- group:\n - button",
            "- button\n---\n- link",
            "- text: []",
            "- text: {a: b}",
            "- text: |bogus\n    abc",
        ] {
            assert!(Template::parse(invalid).is_err(), "{invalid}");
        }
        for (source, expected) in [
            ("- text: hello\n    world", "hello world"),
            ("- text: \"hello\n    world\"", "hello world"),
            ("- text: |2-\n    /^A/", "/^A/"),
            ("- text: >1\n   my\n   text", "my text"),
            (r#"- text: "\uD83D\uDE00""#, "😀"),
            (r#"- text: "\uD800""#, "\u{e000}d800"),
            ("- text: \u{e000}", "\u{e000}e000"),
        ] {
            let t = Template::parse(source).unwrap();
            assert_eq!(t.nodes[t.root].text.as_ref().unwrap().normalized, expected);
        }
        for (source, name) in [
            (r#"- 'button "Click: me"'"#, "Click: me"),
            (r#"- 'button "Click '' me"'"#, "Click ' me"),
            (r#"- button "/docs/""#, "/docs/"),
            (r#"- button "Click \" me""#, "Click \" me"),
            ("- |\n    heading \"A\" [\n      level = 1 ]", "A"),
        ] {
            let template = Template::parse(source).unwrap();
            assert_eq!(template.nodes[template.root].name.normalized, name);
            assert!(template.sources.is_empty());
        }
        let template = Template::parse(
            r#"- heading /Issues 1[/]2/
- button /Click \/ me/
- link:
  - /url: /[a/"#,
        )
        .unwrap();
        assert_eq!(template.sources, ["Issues 1[/]2", r"Click \/ me", "[a"]);
    }
}
