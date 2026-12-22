use super::error::SelectorError::{Attribute, Role};
use super::{json, parse::space, SelectorError, Value};

type AttributePart = (String, String, Value, bool);

struct Scanner<'a> {
    body: &'a str,
    rest: &'a str,
}

fn ident(c: char) -> bool {
    !c.is_ascii() || c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

impl<'a> Scanner<'a> {
    fn skip(&mut self) {
        self.rest = self.rest.trim_start_matches(space);
    }

    fn take(&mut self, accept: impl Fn(char) -> bool) -> &'a str {
        let before = self.rest;
        self.rest = before.trim_start_matches(accept);
        &before[..before.len() - self.rest.len()]
    }

    fn pop(&mut self) -> Result<char, SelectorError> {
        let c = self.rest.chars().next().ok_or_else(|| self.error(""))?;
        self.rest = &self.rest[c.len_utf8()..];
        Ok(c)
    }

    fn error(&self, stage: &str) -> SelectorError {
        let body = self.body;
        let Some(c) = self.rest.chars().next() else {
            return Attribute(format!(
                "Unexpected end of selector while parsing selector `{body}`"
            ));
        };
        let pos = body[..body.len() - self.rest.len()].encode_utf16().count();
        Attribute(format!("Error while parsing selector `{body}` - unexpected symbol \"{c}\" at position {pos}{stage}"))
    }

    fn literal(&mut self) -> Result<String, SelectorError> {
        let quote = self.pop()?;
        let mut class = false;
        let mut value = String::new();
        loop {
            let c = self.pop()?;
            if c == quote && !class {
                return Ok(value);
            }
            if quote == '/' && matches!(c, '[' | ']') {
                class = c == '[';
            }
            if c == '\\' {
                if quote == '/' {
                    value.push(c);
                }
                value.push(self.pop()?);
            } else {
                value.push(c);
            }
        }
    }

    fn read(&mut self) -> Result<AttributePart, SelectorError> {
        let mut path = vec![];
        loop {
            self.skip();
            let key = if self.rest.starts_with(['\'', '"']) {
                self.literal()?
            } else {
                self.take(ident).into()
            };
            if key.is_empty() {
                return Err(self.error(" during parsing property path"));
            }
            path.push(key);
            self.skip();
            if !self.rest.starts_with('.') {
                break;
            }
            self.pop()?;
        }
        let key = path.join(".");
        let mut op = self.pop()?.to_string();
        if op == "]" {
            return Ok((key, String::new(), Value::Null, false));
        }
        if op != "=" {
            op.push(self.pop()?);
            if !matches!(op.as_str(), "*=" | "^=" | "$=" | "~=" | "|=") {
                return Err(self.error(" during parsing operator"));
            }
        }
        self.skip();
        let mut exact = true;
        let body = self.body;
        let value = if self.rest.starts_with('/') {
            if op != "=" {
                return Err(Attribute(format!("Error while parsing selector `{body}` - cannot use {op} in attribute with regular expression")));
            }
            let pattern = self.literal()?;
            let flags = self.take(|c| "dgimsuvy".contains(c));
            json!({"kind":"regex","pattern":pattern,"flags":flags})
        } else if self.rest.starts_with(['\'', '"']) {
            let s = self.literal()?;
            self.skip();
            if self.rest.starts_with(['s', 'S', 'i', 'I']) {
                exact = self.pop()?.eq_ignore_ascii_case(&'s');
            }
            Value::String(s)
        } else {
            let raw = self.take(|c| ident(c) || matches!(c, '+' | '.'));
            match raw {
                "true" | "false" => Value::Bool(raw == "true"),
                _ => raw.into(),
            }
        };
        self.skip();
        if !self.rest.starts_with(']') {
            return Err(self.error(" during parsing attribute value"));
        }
        self.pop()?;
        if op != "=" && !value.is_string() {
            return Err(Attribute(format!("Error while parsing selector `{body}` - cannot use {op} in attribute with non-string matching value - {value}")));
        }
        Ok((key, op, value, exact))
    }
}

pub(super) fn parse(engine: &str, body: &str) -> Result<Value, SelectorError> {
    let mut scanner = Scanner { body, rest: body };
    scanner.skip();
    let role = scanner.take(ident).to_ascii_lowercase();
    scanner.skip();
    let mut attrs = vec![];
    while scanner.rest.starts_with('[') {
        scanner.pop()?;
        attrs.push(scanner.read()?);
        scanner.skip();
    }
    if !scanner.rest.is_empty() {
        return Err(scanner.error(""));
    }
    if role.is_empty() && attrs.is_empty() {
        return Err(Attribute(format!(
            "Error while parsing selector `{body}` - selector cannot be empty"
        )));
    }
    // JavaScript validates every regex before role options replace earlier values.
    let patterns: Vec<_> = attrs
        .iter()
        .filter(|a| a.2.is_object())
        .map(|a| a.2.clone())
        .collect();
    let mut spec = match validate(engine, body, &role, attrs) {
        Ok(spec) => spec,
        Err(Role(message)) if !patterns.is_empty() => {
            json!({"kind":"invalid_role","message":message})
        }
        Err(error) => return Err(error),
    };
    if !patterns.is_empty() {
        spec["patterns"] = Value::Array(patterns);
        spec["attribute_source"] = body.into();
    }
    Ok(spec)
}

fn validate(
    engine: &str,
    body: &str,
    role: &str,
    mut attrs: Vec<AttributePart>,
) -> Result<Value, SelectorError> {
    if !engine.ends_with("role") {
        let test = engine == "internal:testid";
        if !role.is_empty() || attrs.len() != 1 || attrs[0].1.is_empty() {
            let kind = if test { "test id" } else { "attribute" };
            return Err(Role(format!("Malformed {kind} selector: {body}")));
        }
        let (attribute, _, value, exact) = attrs.remove(0);
        return Ok(
            json!({"kind":if test {"test_id"} else {"attribute"},"attribute":attribute,"value":value,"exact":exact}),
        );
    }
    if role.is_empty() {
        return Err(Role("Role must not be empty".into()));
    }
    let mut spec = json!({"kind":"role","role":role});
    let mut levels = vec![];
    for (name, op, value, exact) in attrs {
        let key = name.as_str();
        let roles = match key {
            "checked" => "checkbox menuitemcheckbox menuitemradio option radio switch treeitem",
            "pressed" => "button",
            "selected" => "columnheader gridcell option row rowheader tab treeitem",
            "expanded" => "application button checkbox columnheader combobox gridcell link listbox menuitem menuitemcheckbox menuitemradio row rowheader rowheader switch tab treeitem",
            "level" => "heading listitem row treeitem",
            "disabled" | "include-hidden" | "name" | "description" => "",
            _ => return Err(Role(format!(r#"Unknown attribute "{key}", must be one of "checked", "description", "disabled", "expanded", "include-hidden", "level", "name", "pressed", "selected"."#))),
        };
        if !roles.is_empty() && !roles.split_whitespace().any(|r| r == role) {
            let list = roles.replace(' ', "\", \"");
            return Err(Role(format!(
                "\"{key}\" attribute is only supported for roles: \"{list}\""
            )));
        }
        if matches!(key, "name" | "description") {
            if op.is_empty() {
                return Err(Role(format!("\"{key}\" attribute must have a value")));
            }
            if value.is_boolean() {
                return Err(Role(format!(
                    "\"{key}\" attribute must be a string or a regular expression"
                )));
            }
            spec[format!("{key}_op")] = if engine == "internal:role" && !exact && op == "=" {
                "*=".into()
            } else {
                op.into()
            };
            spec[format!("{key}_exact")] = exact.into();
        } else if key == "level" {
            if op != "=" || !value.is_string() {
                return Err(Role(
                    "\"level\" attribute must be compared to a number".into(),
                ));
            }
            levels.push(value);
            continue;
        } else {
            let mixed = matches!(key, "checked" | "pressed");
            if !value.is_null() && !value.is_boolean() && !(mixed && value == "mixed") {
                let extra = if mixed { ", \"mixed\"" } else { "" };
                return Err(Role(format!("\"{key}\" must be one of true, false{extra}")));
            }
            if !op.is_empty() && op != "=" {
                return Err(Role(format!("\"{key}\" does not support \"{op}\" matcher")));
            }
        }
        spec[name.replace('-', "_")] = if value.is_null() { true.into() } else { value };
    }
    if !levels.is_empty() {
        spec["levels"] = Value::Array(levels);
    }
    Ok(spec)
}
