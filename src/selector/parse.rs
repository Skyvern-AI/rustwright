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
        let mut name = None;
        while let Some((i, c)) = chars.next() {
            if c == '\\' {
                chars.next();
            } else if quote == Some(c) {
                quote = None;
            } else if quote.is_none() {
                if c == '=' && name.is_none() {
                    let prefix = s[start..i].trim_matches(space);
                    name = Some(prefix.strip_prefix('*').unwrap_or(prefix));
                    if prefix == "text" {
                        text_start = Some(i + 1);
                    }
                } else if c == '='
                    && matches!(
                        name,
                        Some("role" | "internal:role" | "internal:attr" | "internal:testid")
                    )
                {
                    while chars.next_if(|&(_, ch)| space(ch)).is_some() {}
                    if chars.next_if(|&(_, ch)| ch == '/').is_some() {
                        attribute::regex_end(&mut chars);
                    }
                } else if matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}') {
                    text_start = None;
                } else if matches!(c, '"' | '\'' | '`') && !text_start.is_some_and(|n| i > n) {
                    quote = Some(c);
                } else if c == '>' && chars.next_if(|(_, next)| *next == '>').is_some() {
                    text_start = None;
                    name = None;
                    parts.push(engine(&s[start..i]));
                    start = i + 2;
                }
            }
        }
    }
    parts.push(engine(&s[start..]));
    parts
}

fn canonical(engine: &str, body: &str) -> String {
    match engine {
        "css" => body.to_owned(),
        "css:light" => format!(":light({body})"),
        "xpath" if body.starts_with("//") || body.starts_with("..") => body.to_owned(),
        _ => format!("{engine}={body}"),
    }
}

pub(crate) fn description(source: &str) -> Option<String> {
    let last = source
        .rfind(" >> internal:describe=\"")
        .map_or(source, |i| &source[i + 4..]);
    serde_json::from_str(last.strip_prefix("internal:describe=")?).ok()
}

fn canonical_parts(parts: &[(&str, &str)]) -> String {
    parts
        .iter()
        .map(|&(engine, body)| canonical(engine, body))
        .collect::<Vec<_>>()
        .join(" >> ")
}

fn shared_frame_prefix(outer: &[(&str, &str)], inner: &[(&str, &str)]) -> Option<usize> {
    let outer = outer
        .strip_prefix(&[("internal:control", "any-frame")])
        .unwrap_or(outer);
    let end = inner
        .iter()
        .rposition(|p| *p == ("internal:control", "enter-frame"))?
        + 1;
    (canonical_parts(outer.get(..end)?) == canonical_parts(&inner[..end])).then_some(end)
}

fn python_value(value: &Value) -> String {
    if value["kind"] != "regex" {
        return match value.as_bool() {
            Some(true) => "True".into(),
            Some(false) => "False".into(),
            None => value.to_string(),
        };
    }
    let source = value["pattern"].as_str().unwrap_or_default();
    let flags = value["flags"].as_str().unwrap_or_default();
    let mut pattern = String::new();
    let mut slashes = 0;
    let mut available = true;
    for c in source.chars() {
        if c == '\\' {
            slashes += 1;
        } else {
            let escaped = available && slashes % 2 == 1 && matches!(c, '"' | '\'' | '`');
            if escaped {
                pattern.pop();
            }
            available = !escaped;
            slashes = 0;
        }
        pattern.push(c);
    }
    let pattern = pattern.replacen("\\/", "/", 1).replace('"', "\\\"");
    let names = [
        ('i', "re.IGNORECASE"),
        ('m', "re.MULTILINE"),
        ('s', "re.DOTALL"),
    ]
    .into_iter()
    .filter_map(|(flag, name)| flags.contains(flag).then_some(name))
    .collect::<Vec<_>>()
    .join(" | ");
    let suffix = if names.is_empty() {
        names
    } else {
        format!(", {names}")
    };
    format!(r#"re.compile(r"{pattern}"{suffix})"#)
}

fn getter(name: &str, value: &Value, exact: bool) -> String {
    let suffix = if exact && value.is_string() {
        ", exact=True"
    } else {
        ""
    };
    format!("get_by_{name}({}{suffix})", python_value(value))
}

fn attribute_call(engine: &str, body: &str) -> Option<String> {
    let (role, attrs) = attribute::scan(body).ok()?;
    if engine != "internal:role" {
        let (name, _, value, exact) = attrs.first()?;
        let method = match (engine, name.as_str()) {
            ("internal:testid", _) => "test_id",
            (_, "alt") => "alt_text",
            (_, "title" | "placeholder") => name.as_str(),
            _ => return None,
        };
        return Some(getter(method, value, *exact && method != "test_id"));
    }
    let mut args = vec![json!(role).to_string()];
    let mut exact = None;
    for key in ["name", "description"] {
        if let Some((_, _, value, sensitive)) = attrs.iter().rev().find(|a| a.0 == key) {
            if value.is_string() && exact.replace(*sensitive).is_some_and(|e| e != *sensitive) {
                return None;
            }
            args.push(format!("{key}={}", python_value(value)));
        }
    }
    if exact == Some(true) {
        args.push("exact=True".into());
    }
    for (key, _, value, _) in attrs {
        if matches!(key.as_str(), "name" | "description") {
            continue;
        }
        let text = if key == "level" && value.is_string() {
            super::build::js_number(value.as_str()?.parse().unwrap_or(f64::NAN))
        } else {
            python_value(&value)
        };
        args.push(format!("{}={text}", key.replace('-', "_")));
    }
    Some(format!("get_by_role({})", args.join(", ")))
}

fn nested_selector(name: &str, body: &str) -> Result<(String, Option<Value>), SelectorError> {
    let malformed = || Syntax(format!("Malformed selector: {name}={body}"));
    let mut args: Vec<Value> =
        serde_json::from_str(&format!("[{body}]")).map_err(|_| malformed())?;
    let distance = match args.as_slice() {
        [_] => None,
        [_, n] if !name.starts_with("internal:") && n.is_number() => args.pop(),
        _ => return Err(malformed()),
    };
    let Some(Value::String(inner)) = args.pop() else {
        return Err(malformed());
    };
    Ok((inner, distance))
}

// Render only for diagnostics, using the parser's part boundaries.
pub(crate) fn render(source: &str) -> String {
    try_render(source).unwrap_or_else(|| source.to_owned())
}

fn try_render(source: &str) -> Option<String> {
    let parts = split(source);
    let mut tokens = Vec::new();
    let mut owner_end = 0;
    for (i, &(engine, body)) in parts.iter().enumerate() {
        let engine = engine.strip_prefix('*').unwrap_or(engine);
        let token = match (engine, body) {
            ("css" | "css:light", _) if scan_css(body).invalid => return None,
            ("internal:control", "any-frame") => "frame_locator()".into(),
            ("internal:control", "enter-frame") => {
                owner_end = i + 1;
                "content_frame".into()
            }
            ("nth", "0") => "first".into(),
            ("nth", "-1") => "last".into(),
            ("nth", _) => format!("nth({body})"),
            ("visible", "true") => "visible".into(),
            ("visible", _) => "filter(visible=False)".into(),
            ("internal:describe", _) => continue,
            ("internal:role" | "internal:attr" | "internal:testid", _) => {
                attribute_call(engine, body)?
            }
            (
                "internal:and" | "internal:or" | "internal:chain" | "internal:has"
                | "internal:has-not" | "left-of" | "right-of" | "above" | "below" | "near",
                _,
            ) => {
                if i == 0 {
                    return None;
                }
                let (nested, _) = nested_selector(engine, body).ok()?;
                let nested_parts = split(&nested);
                let inner =
                    if let Some(end) = shared_frame_prefix(&parts[..owner_end], &nested_parts) {
                        try_render(&canonical_parts(&nested_parts[end..]))?
                    } else {
                        try_render(&nested)?
                    };
                match engine {
                    "internal:and" => format!("and_({inner})"),
                    "internal:or" => format!("or_({inner})"),
                    "internal:has" => format!("filter(has={inner})"),
                    "internal:has-not" => format!("filter(has_not={inner})"),
                    "internal:chain" => format!("locator({inner})"),
                    _ => format!("locator({})", json!(canonical(engine, body))),
                }
            }
            (
                "internal:text" | "internal:label" | "internal:has-text" | "internal:has-not-text",
                _,
            ) => {
                let (value, exact) = text(body, true).ok()?;
                match engine {
                    "internal:text" => getter("text", &value, exact),
                    "internal:label" => getter("label", &value, exact),
                    "internal:has-text" if !exact => {
                        format!("filter(has_text={})", python_value(&value))
                    }
                    "internal:has-not-text" if !exact => {
                        format!("filter(has_not_text={})", python_value(&value))
                    }
                    _ => format!("locator({})", json!(canonical(engine, body))),
                }
            }
            _ => format!("locator({})", json!(canonical(engine, body))),
        };
        tokens.push(token);
    }
    Some(tokens.join("."))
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

#[cfg(test)]
pub(crate) fn parse(s: &str) -> Result<Selector, SelectorError> {
    parse_with(s, &HashMap::new())
}

pub(super) fn parse_with(
    s: &str,
    engines: &HashMap<String, super::compile::Engine>,
) -> Result<Selector, SelectorError> {
    parse_inner(s, engines, None)
}

fn parse_inner(
    s: &str,
    engines: &HashMap<String, super::compile::Engine>,
    outer: Option<&str>,
) -> Result<Selector, SelectorError> {
    let mut result = Selector::default();
    let mut captured_owner = false;
    let parts = split(s);
    let composite = |label| SelectorError::Composite {
        label,
        selector: outer.unwrap_or(s).to_owned(),
    };
    if parts.iter().filter(|(k, _)| k.starts_with('*')).count() > 1 {
        return Err(Syntax(
            "Only one of the selectors can capture using * modifier".into(),
        ));
    }
    let mut owner_start = 0;
    for (i, &(name, body)) in parts.iter().enumerate() {
        let name = if let Some(name) = name.strip_prefix('*') {
            result.capture = Some(result.parts.len());
            name
        } else {
            name
        };
        if name == "internal:control" && body == "any-frame" {
            if outer.is_some() {
                return Err(composite("frameLocator() is"));
            }
            if i != 0 {
                return Err(Syntax(format!(
                    r#""any-frame" is only allowed as the first selector token, while parsing selector {s}"#
                )));
            }
            result.any_frame = true;
            owner_start = 1;
            continue;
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
            result.owners.push(
                parts[owner_start..i]
                    .iter()
                    .map(|&(name, body)| format!("{name}={body}"))
                    .collect::<Vec<_>>()
                    .join(" >> "),
            );
            owner_start = i + 1;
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
                let (inner, distance) = nested_selector(name, body)?;
                let mut nested = parse_inner(&inner, engines, Some(outer.unwrap_or(s)))?;
                if i == usize::from(result.any_frame) {
                    return Err(Syntax(format!("\"{name}\" selector cannot be first")));
                }
                if !nested.frames.is_empty()
                    && shared_frame_prefix(&parts[..owner_start], &split(&inner)).is_none()
                {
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
                            json!({"kind":name.replace('-', "_"),"distance":distance});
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
    if result.any_frame && result.frames.is_empty() && result.parts.is_empty() {
        return Err(Syntax(format!(
            "Selector cannot be empty after frameLocator(), while parsing selector {s}"
        )));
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

#[derive(Default)]
struct CssScan {
    extended: bool,
    invalid: bool,
}

// The page reports CSS errors at query time. Diagnostics need the same token
// boundaries before a page is available, including inside selector arguments.
fn scan_css(body: &str) -> CssScan {
    let mut scan = CssScan::default();
    let name_char =
        |c: char| !c.is_ascii() || c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '\\');
    let mut chars = body.chars().peekable();
    let (mut depth, mut has_depth, mut opaque) = (0usize, 0, 0);
    let mut attribute = false;
    let (mut pseudo, mut arm_start) = (false, false);
    let mut last = None;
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
            while let Some(ch) = chars.next_if(|&c| name_char(c)) {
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
            scan.invalid |= name.is_empty() || c.is_ascii_digit();
            let custom = EXTENDED.contains(&name.as_str());
            scan.extended |= custom;
            if chars.next_if_eq(&'(').is_some() {
                depth += 1;
                last = Some('(');
                match name.as_str() {
                    "has" if has_depth != 0 => scan.extended = true,
                    "has" => has_depth = depth,
                    "is" | "not" | "where" => arm_start = true,
                    _ if custom => (),
                    _ => opaque = depth,
                }
            }
            continue;
        }
        chars.next();
        if matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0c') {
            continue;
        }
        if !attribute && opaque == 0 {
            scan.invalid |= match c {
                '#' => !chars.peek().copied().is_some_and(name_char),
                '.' => !chars
                    .peek()
                    .is_some_and(|&ch| name_char(ch) && (depth > 0 || !ch.is_ascii_digit())),
                '0'..='9' if depth == 0 => matches!(last, None | Some(',' | '>' | '+' | '~')),
                '"' | '\'' => depth == 0,
                ',' | ')' => matches!(last, None | Some('(' | ',' | '>' | '+' | '~')),
                '>' | '+' | '~' => matches!(last, Some('>' | '+' | '~')),
                '[' | ':' | '*' => false,
                _ => !name_char(c),
            };
            last = Some(c);
        }
        if arm_start {
            // Native :not rejects relative arms. :is and :where silently drop them.
            scan.extended |= matches!(c, '>' | '+' | '~');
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
                last = Some(')');
                if depth == opaque {
                    opaque = 0;
                }
                if depth == has_depth {
                    has_depth = 0;
                }
                depth -= 1;
            }
            ')' => scan.invalid = true,
            ',' if opaque == 0 && depth > 0 && depth != has_depth => arm_start = true,
            ':' if opaque == 0 => pseudo = true,
            _ => (),
        }
    }
    scan.invalid |=
        attribute || pseudo || depth != 0 || matches!(last, None | Some(',' | '>' | '+' | '~'));
    scan
}

fn query(
    name: &str,
    body: &str,
    source: &str,
    engines: &HashMap<String, super::compile::Engine>,
) -> Result<Value, SelectorError> {
    let light = name.ends_with(":light");
    let mut spec = match name {
        "css" | "css:light" => {
            if body.trim_matches(space).is_empty() {
                return Err(Syntax(format!("Unexpected token \"\" while parsing css selector \"{body}\". Did you mean to CSS.escape it?")));
            }
            let extended = body.contains(':') && scan_css(body).extended;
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
        "internal:control" if matches!(body, "component" | "return-empty") => json!({"kind":body}),
        "internal:control" => {
            return Err(Syntax(format!(
                "Internal error, unknown internal:control selector {body}"
            )))
        }
        "aria-ref" => json!({"kind":"aria-ref","ref":body}),
        "aria-template" => return Err(Syntax("aria-template selectors are not supported".into())),
        "internal:describe" => json!({"kind":"describe"}),
        _ if engines.contains_key(name) => {
            let engine = &engines[name];
            json!({"kind":"custom","source":engine.source,"engine":name,"selector":body,"page_world":engine.page_world})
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
