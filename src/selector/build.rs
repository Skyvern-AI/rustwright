//! Selector spelling shared by the language bindings.
use serde_json::Value;

fn pattern(source: &str, flags: &str) -> String {
    // Match RegExp.source for patterns supplied by a non-JavaScript binding.
    let mut out = String::from("/");
    let mut escaped = false;
    let mut class = false;
    for ch in source.chars() {
        if !escaped {
            match ch {
                '[' => class = true,
                ']' => class = false,
                '/' if !class => out.push('\\'),
                _ => {}
            }
        }
        let newline = match ch {
            '\n' => "n",
            '\r' => "r",
            '\u{2028}' => "u2028",
            '\u{2029}' => "u2029",
            _ => "",
        };
        if newline.is_empty() {
            out.push(ch);
        } else {
            if !escaped {
                out.push('\\');
            }
            out.push_str(newline);
        }
        escaped = !escaped && ch == '\\';
    }
    if source.is_empty() {
        out.push_str("(?:)");
    }
    out.push('/');
    out.push_str(flags);
    if flags.contains(['u', 'v']) {
        return out;
    }
    // The reference's global match consumes the character preceding a quote.
    let mut literal = String::new();
    let mut available = true;
    let mut odd = false;
    for c in out.chars() {
        if c == '\\' {
            odd = !odd;
        } else {
            let quote = available && !odd && matches!(c, '"' | '\'' | '`');
            if quote {
                literal.push('\\');
            }
            available = !quote;
            odd = false;
        }
        literal.push(c);
    }
    literal.replace(">>", "\\>\\>")
}

fn matcher(value: &Value, exact: bool, attribute: bool) -> String {
    let Some(text) = value.as_str() else {
        return pattern(
            value["pattern"].as_str().unwrap_or_default(),
            value["flags"].as_str().unwrap_or_default(),
        );
    };
    let mut result = if attribute {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    };
    result.push(if exact { 's' } else { 'i' });
    result
}

pub(super) fn js_number(n: f64) -> String {
    match n {
        n if n == f64::INFINITY => "Infinity".into(),
        n if n == f64::NEG_INFINITY => "-Infinity".into(),
        0.0 => "0".into(),
        n if n.abs() >= 1e21 => format!("{n:e}").replace('e', "e+"),
        n if n.abs() < 1e-6 => format!("{n:e}"),
        _ => n.to_string(),
    }
}

pub(super) fn role_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-'
}

fn role(name: &str, args: &Value, exact: bool) -> String {
    if name.is_empty() || !name.chars().all(role_char) {
        // Keep invalid arguments intact until the calling method parses the locator.
        return format!("internal:role={}", Value::from(name));
    }
    let mut result = format!("internal:role={name}");
    for key in [
        "checked",
        "disabled",
        "selected",
        "expanded",
        "include_hidden",
        "level",
        "name",
        "description",
        "pressed",
    ] {
        let value = &args[key];
        if value.is_null() {
            continue;
        }
        let body = if matches!(key, "name" | "description") {
            matcher(value, exact, true)
        } else if key == "level" && value.is_number() {
            js_number(value.as_f64().unwrap())
        } else if let Some(text) = value.as_str() {
            if key == "level"
                && (text.trim().is_empty()
                    || text.trim().parse::<f64>().is_ok_and(|n| !n.is_finite()))
            {
                // Preserve the getter's numeric error without changing raw role selectors.
                "NaN".into()
            } else {
                text.to_owned()
            }
        } else {
            value.to_string()
        };
        result.push_str(&format!("[{}={body}]", key.replace('_', "-")));
    }
    result
}

fn filter(base: &str, args: &Value) -> String {
    let mut result = base.to_owned();
    for key in ["has_text", "has_not_text", "has", "has_not", "visible"] {
        let Some(value) = args.get(key) else { continue };
        if (value.is_null() && !matches!(key, "has" | "has_not"))
            || (key.ends_with("_text") && value == "")
        {
            continue;
        }
        let engine = if key == "visible" {
            key.to_owned()
        } else {
            format!("internal:{}", key.replace('_', "-"))
        };
        let body = if key.ends_with("_text") {
            matcher(value, false, false)
        } else {
            value.to_string()
        };
        result.push_str(&format!(" >> {engine}={body}"));
    }
    result
}

pub fn frame_child(owner: &str, child: &str) -> String {
    if owner == "internal:control=any-frame" {
        return format!("{owner} >> {child}");
    }
    format!("{owner} >> internal:control=enter-frame >> {child}")
}

pub fn build(operation: &str, base: &str, args: &Value) -> Result<String, String> {
    let value = &args["value"];
    let exact = args["exact"].as_bool().unwrap_or(false);
    let text = value.as_str().unwrap_or_default();
    Ok(match operation {
        "text" | "label" => format!("internal:{operation}={}", matcher(value, exact, false)),
        "role" => role(text, args, exact),
        "placeholder" | "alt_text" | "title" => {
            let attr = if operation == "alt_text" {
                "alt"
            } else {
                operation
            };
            format!("internal:attr=[{attr}={}]", matcher(value, exact, true))
        }
        "test_id" => {
            let mut attr = args["attribute"]
                .as_str()
                .unwrap_or("data-testid")
                .to_owned();
            if attr.contains(',') {
                attr = Value::String(attr).to_string();
            }
            format!("internal:testid=[{attr}={}]", matcher(value, true, true))
        }
        "filter" => filter(base, args),
        "nth" => format!("{base} >> nth={text}"),
        "and" | "or" | "chain" | "describe" => format!("{base} >> internal:{operation}={value}"),
        "child" => format!("{base} >> {text}"),
        "frame" => frame_child(base, text),
        _ => return Err(format!("Unknown selector operation {operation}")),
    })
}

#[test]
fn selector_builder() {
    use serde_json::json;
    for (operation, args, expected) in [
        (
            "text",
            json!({"value":"a\n\"b"}),
            r#"internal:text="a\n\"b"i"#,
        ),
        (
            "label",
            json!({"value":"","exact":true}),
            r#"internal:label=""s"#,
        ),
        (
            "title",
            json!({"value":"a\\b\""}),
            r#"internal:attr=[title="a\\b\""i]"#,
        ),
        (
            "alt_text",
            json!({"value":"雪"}),
            r#"internal:attr=[alt="雪"i]"#,
        ),
        (
            "placeholder",
            json!({"value":{"pattern":"a/b>>","flags":"im"}}),
            r"internal:attr=[placeholder=/a\/b\>\>/im]",
        ),
        (
            "test_id",
            json!({"value":"x","attribute":"a,b"}),
            r#"internal:testid=["a,b"="x"s]"#,
        ),
        (
            "role",
            json!({"value":"button","pressed":false,"name":"a","include_hidden":true,"description":"b"}),
            r#"internal:role=button[include-hidden=true][name="a"i][description="b"i][pressed=false]"#,
        ),
        (
            "role",
            json!({"value":"button","description":{"pattern":r#"['"]"#,"flags":""}}),
            r#"internal:role=button[description=/[\'"]/]"#,
        ),
        ("role", json!({"value":"doc-2"}), "internal:role=doc-2"),
        (
            "role",
            json!({"value":"heading","level":2.0}),
            "internal:role=heading[level=2]",
        ),
        (
            "role",
            json!({"value":"heading","level":""}),
            "internal:role=heading[level=NaN]",
        ),
        (
            "role",
            json!({"value":"heading","level":"Infinity"}),
            "internal:role=heading[level=NaN]",
        ),
        (
            "filter",
            json!({"has":"b","has_text":"","visible":false,"has_not_text":"c"}),
            r#"a >> internal:has-not-text="c"i >> internal:has="b" >> visible=false"#,
        ),
        (
            "frame",
            json!({"value":"b"}),
            "a >> internal:control=enter-frame >> b",
        ),
        ("nth", json!({"value":"-1"}), "a >> nth=-1"),
        (
            "chain",
            json!({"value":"b >> c"}),
            r#"a >> internal:chain="b >> c""#,
        ),
        (
            "describe",
            json!({"value":"b"}),
            r#"a >> internal:describe="b""#,
        ),
    ] {
        assert_eq!(
            build(operation, "a", &args).unwrap(),
            expected,
            "{operation}"
        );
    }
    for (name, error) in [
        ("button >> span", r#"unexpected symbol ">" at position 7"#),
        ("button[disabled]", r#"unexpected symbol "[" at position 6"#),
        ("a_b", r#"unexpected symbol "_" at position 1"#),
        ("", "selector cannot be empty"),
        ("[]", "at position 1 during parsing property path"),
    ] {
        let selector = build("role", "", &json!({"value":name})).unwrap();
        let message = super::parse(&selector).unwrap_err().to_string();
        assert!(message.starts_with("InvalidSelectorError: "), "{message}");
        assert!(message.contains(error), "{message}");
    }
}
