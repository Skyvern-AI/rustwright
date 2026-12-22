use super::error::{SelectorError::Syntax, FRAME_CAPTURE, NTH_CAPTURE};
use super::{attribute, json, Part, Selector, SelectorError, Value};
use std::collections::HashMap;

pub(super) fn space(c: char) -> bool {
    c == '\u{feff}' || c.is_whitespace() && c != '\u{85}'
}

fn quoted(s: &str) -> bool {
    s.len() >= 2 && s.starts_with(['\'', '"']) && s.as_bytes()[0] == s.as_bytes()[s.len() - 1]
}

fn engine(s: &str) -> (&str, &str) {
    let s = s.trim_matches(space);
    if let Some((name, body)) = s.split_once('=') {
        let name = name.trim_matches(space);
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-+:*".contains(&b))
        {
            return (name, body);
        }
    }
    if quoted(s) {
        ("text", s)
    } else if s.starts_with("..") || s.trim_start_matches('(').starts_with("//") {
        ("xpath", s)
    } else {
        ("css", s)
    }
}

fn split(s: &str) -> Vec<(&str, &str)> {
    let mut parts = Vec::new();
    let mut start = 0;
    if s.contains(">>") {
        let mut chars = s.char_indices().peekable();
        let mut quote = None;
        let mut text_start = None;
        let mut saw_eq = false;
        while let Some((i, c)) = chars.next() {
            if c == '\\' {
                chars.next();
            } else if quote == Some(c) {
                quote = None;
            } else if quote.is_none() {
                if c == '=' && !saw_eq {
                    saw_eq = true;
                    if s[start..i].trim_matches(space) == "text" {
                        text_start = Some(i + 1);
                    }
                } else if matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}') {
                    text_start = None;
                } else if matches!(c, '"' | '\'' | '`') && !text_start.is_some_and(|n| i > n) {
                    quote = Some(c);
                } else if c == '>' && chars.next_if(|(_, next)| *next == '>').is_some() {
                    text_start = None;
                    saw_eq = false;
                    parts.push(engine(&s[start..i]));
                    start = i + 2;
                }
            }
        }
    }
    parts.push(engine(&s[start..]));
    parts
}

fn text(body: &str, internal: bool) -> Result<(Value, bool), SelectorError> {
    if let Some((pattern, flags)) = body.strip_prefix('/').and_then(|s| s.rsplit_once('/')) {
        return Ok((
            json!({"kind":"regex","pattern":pattern,"flags":flags}),
            false,
        ));
    }
    if internal && body.starts_with('\'') && quoted(body) {
        let preview = if body.encode_utf16().count() > 20 {
            format!("\"{}\"...", body.chars().take(10).collect::<String>())
        } else {
            format!("\"{body}\"")
        };
        return Err(Syntax(format!(
            "SyntaxError: Unexpected token ''', {preview} is not valid JSON"
        )));
    }
    if internal && body.starts_with('"') {
        let raw = body.strip_suffix(['s', 'i']).unwrap_or(body);
        if quoted(raw) {
            let value = serde_json::from_str::<String>(raw)
                .map_err(|_| Syntax(format!("Malformed selector: {body}")))?;
            return Ok((value.into(), !body.ends_with('i')));
        }
    }
    if !quoted(body) {
        return Ok((body.into(), false));
    }
    let mut chars = body[1..body.len() - 1].chars();
    let mut value = String::new();
    while let Some(mut c) = chars.next() {
        if c == '\\' {
            c = chars.next().unwrap_or(c);
        }
        value.push(c);
    }
    Ok((value.into(), true))
}

pub(crate) fn parse(s: &str) -> Result<Selector, SelectorError> {
    parse_with(s, &HashMap::new())
}

pub(crate) fn parse_with(
    s: &str,
    engines: &HashMap<String, String>,
) -> Result<Selector, SelectorError> {
    parse_inner(s, engines, None)
}

fn parse_inner(
    s: &str,
    engines: &HashMap<String, String>,
    outer: Option<&str>,
) -> Result<Selector, SelectorError> {
    let mut result = Selector::default();
    let mut captured_owner = false;
    let parts = split(s);
    let composite = |label: &str| {
        Syntax(format!(
            "{label} not allowed inside composite locators, while querying \"{}\"",
            outer.unwrap_or(s)
        ))
    };
    if parts.iter().filter(|(k, _)| k.starts_with('*')).count() > 1 {
        return Err(Syntax(
            "Only one of the selectors can capture using * modifier".into(),
        ));
    }
    for (i, (name, body)) in parts.into_iter().enumerate() {
        let name = if let Some(name) = name.strip_prefix('*') {
            result.capture = Some(result.parts.len());
            name
        } else {
            name
        };
        if outer.is_some() && name == "internal:control" && body == "any-frame" {
            return Err(composite("frameLocator() is"));
        }
        if name == "internal:control" && body == "enter-frame" {
            if outer.is_some() && result.parts.is_empty() {
                return Err(composite("Frame locators are"));
            }
            if result.parts.is_empty() {
                return Err(Syntax(
                    "Selector cannot start with entering frame, select the iframe first".into(),
                ));
            }
            captured_owner |= result.capture.take().is_some();
            result.frames.push(std::mem::take(&mut result.parts));
            continue;
        }
        let part = match name {
            "nth" => Part::Nth(
                body.parse::<i64>()
                    .map(Value::from)
                    .unwrap_or_else(|_| body.into()),
            ),
            "visible" => Part::Filter("visible", (body == "true").into()),
            "internal:has-text" | "internal:has-not-text" => {
                let (value, exact) = text(body, true)?;
                let key = if name == "internal:has-text" {
                    "has_text"
                } else {
                    "has_not_text"
                };
                Part::Filter(key, json!({"kind":"matcher","text":value,"exact":exact}))
            }
            "internal:has" | "internal:has-not" | "internal:chain" | "internal:and"
            | "internal:or" | "left-of" | "right-of" | "above" | "below" | "near" => {
                let layout = !name.starts_with("internal:");
                let malformed = || Syntax(format!("Malformed selector: {name}={body}"));
                let args: Vec<Value> =
                    serde_json::from_str(&format!("[{body}]")).map_err(|_| malformed())?;
                if args.len() != 1 && !(layout && args.len() == 2 && args[1].is_number()) {
                    return Err(malformed());
                }
                let mut nested = parse_inner(
                    args[0].as_str().ok_or_else(malformed)?,
                    engines,
                    Some(outer.unwrap_or(s)),
                )?;
                if i == 0 {
                    return Err(Syntax(format!("\"{name}\" selector cannot be first")));
                }
                if !result.frames.starts_with(&nested.frames) {
                    return Err(composite("Frame locators are"));
                }
                nested.frames.clear();
                let inner = nested.lower()?;
                match name {
                    "internal:has" => Part::Filter("has", inner),
                    "internal:has-not" => Part::Filter("has_not", inner),
                    "internal:chain" => Part::Scoped(inner),
                    "internal:and" | "internal:or" => Part::Combine(name[9..].into(), inner),
                    _ => {
                        let mut condition =
                            json!({"kind":name.replace('-', "_"),"distance":args.get(1)});
                        condition["selector"] = inner;
                        Part::Layout(condition)
                    }
                }
            }
            _ => Part::Query(query(name, body, s, engines)?),
        };
        result.parts.push(part);
    }
    if outer.is_some() && result.parts.is_empty() {
        return Err(composite("Frame locators are"));
    }
    if result.parts.is_empty() {
        return Err(Syntax(format!(
            "Selector cannot end with entering frame, while parsing selector {s}"
        )));
    }
    if captured_owner {
        return Err(Syntax(FRAME_CAPTURE.into()));
    }
    if result.capture.is_some() && result.parts.iter().any(|p| matches!(p, Part::Nth(_))) {
        return Err(Syntax(NTH_CAPTURE.into()));
    }
    Ok(result)
}

fn css_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> char {
    let mut value = 0;
    for i in 0..6 {
        let Some(digit) = chars.peek().and_then(|c| c.to_digit(16)) else {
            if i == 0 {
                return chars.next().unwrap_or(char::REPLACEMENT_CHARACTER);
            }
            break;
        };
        value = value * 16 + digit;
        chars.next();
    }
    if chars.next_if(|&c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')) == Some('\r') {
        chars.next_if_eq(&'\n');
    }
    char::from_u32(value).unwrap_or(char::REPLACEMENT_CHARACTER)
}

// Descend only into pseudo-classes whose arguments we interpret as selectors.
fn extended_css(body: &str) -> bool {
    if !body.contains(':') {
        return false;
    }
    let mut chars = body.chars().peekable();
    let (mut depth, mut has_depth, mut opaque) = (0usize, 0, 0);
    let mut attribute = false;
    let (mut pseudo, mut arm_start) = (false, false);
    while let Some(&c) = chars.peek() {
        if c == '/' && chars.clone().nth(1) == Some('*') {
            chars.next();
            chars.next();
            while let Some(ch) = chars.next() {
                if ch == '*' && chars.next_if_eq(&'/').is_some() {
                    break;
                }
            }
            continue;
        }
        if std::mem::take(&mut pseudo) {
            let mut name = String::new();
            while let Some(ch) = chars.next_if(|&c| {
                !c.is_ascii() || c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '\\')
            }) {
                let ch = if ch == '\\' {
                    css_escape(&mut chars)
                } else {
                    ch
                };
                name.push(ch.to_ascii_lowercase());
            }
            const EXTENDED: &[&str] = &[
                "visible",
                "text",
                "text-is",
                "text-matches",
                "has-text",
                "light",
                "nth-match",
                "near",
                "above",
                "below",
                "left-of",
                "right-of",
            ];
            if EXTENDED.contains(&name.as_str()) {
                return true;
            }
            if chars.next_if_eq(&'(').is_some() {
                depth += 1;
                match name.as_str() {
                    "has" if has_depth != 0 => return true,
                    "has" => has_depth = depth,
                    "is" | "not" | "where" => arm_start = true,
                    _ => opaque = depth,
                }
            }
            continue;
        }
        chars.next();
        if arm_start {
            if matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0c') {
                continue;
            }
            // Native :not rejects relative arms. :is and :where silently drop them.
            if matches!(c, '>' | '+' | '~') {
                return true;
            }
            arm_start = false;
        }
        match c {
            '\\' => {
                chars.next();
            }
            '"' | '\'' => {
                while let Some(ch) = chars.next() {
                    if ch == c {
                        break;
                    }
                    if ch == '\\' {
                        chars.next();
                    }
                }
            }
            '[' => attribute = true,
            ']' => attribute = false,
            _ if attribute => (),
            '(' => depth += 1,
            ')' if depth > 0 => {
                if depth == opaque {
                    opaque = 0;
                }
                if depth == has_depth {
                    has_depth = 0;
                }
                depth -= 1;
            }
            ',' if opaque == 0 && depth > 0 && depth != has_depth => arm_start = true,
            ':' if opaque == 0 => pseudo = true,
            _ => (),
        }
    }
    false
}

fn query(
    name: &str,
    body: &str,
    source: &str,
    engines: &HashMap<String, String>,
) -> Result<Value, SelectorError> {
    let light = name.ends_with(":light");
    let mut spec = match name {
        "css" | "css:light" => {
            if body.trim_matches(space).is_empty() {
                return Err(Syntax(format!("Unexpected token \"\" while parsing css selector \"{body}\". Did you mean to CSS.escape it?")));
            }
            let extended = extended_css(body);
            json!({"kind":if extended {"css_ext"} else {"css"},"selector":body})
        }
        "xpath" | "xpath:light" => json!({"kind":"xpath","selector":body}),
        "text" | "text:light" | "internal:text" | "internal:label" => {
            let internal = name.starts_with("internal:");
            let (value, exact) = text(body, internal)?;
            if name == "internal:label" {
                json!({"kind":"label","value":value,"exact":exact})
            } else {
                json!({"kind":"text_selector","text":value,"exact":exact,"internal":internal})
            }
        }
        "id" | "data-testid" | "data-test-id" | "data-test" | "id:light" | "data-testid:light"
        | "data-test-id:light" | "data-test:light" => {
            json!({"kind":"attribute","attribute":name.trim_end_matches(":light"),"value":body})
        }
        "role" | "internal:role" | "internal:attr" | "internal:testid" => {
            attribute::parse(name, body)?
        }
        "internal:control" if body == "any-frame" => {
            return Err(Syntax("internal:control=any-frame is not supported".into()))
        }
        "internal:control" if matches!(body, "component" | "return-empty") => json!({"kind":body}),
        "internal:control" => {
            return Err(Syntax(format!(
                "Internal error, unknown internal:control selector {body}"
            )))
        }
        "aria-ref" => json!({"kind":"return-empty"}),
        "aria-template" => return Err(Syntax("aria-template selectors are not supported".into())),
        "internal:describe" => json!({"kind":"describe"}),
        _ if engines.contains_key(name) => {
            json!({"kind":"custom","source":engines[name],"engine":name,"selector":body})
        }
        _ => {
            return Err(Syntax(format!(
                "Unknown engine \"{name}\" while parsing selector {source}"
            )))
        }
    };
    if light {
        spec["light"] = name.into();
    }
    Ok(spec)
}
