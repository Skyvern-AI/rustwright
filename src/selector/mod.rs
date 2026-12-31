mod attribute;
pub mod build;
mod compile;
#[cfg(feature = "python")]
pub(crate) use compile::register;
pub(crate) use compile::{compile, engine_world, lowered, Compiled, Fast};
mod error;
mod parse;

use error::SelectorError;
#[cfg(feature = "python")]
pub(crate) use parse::description;
#[cfg(test)]
use parse::parse;
pub(crate) use parse::render;

use serde_json::{json, Value};

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Selector {
    any_frame: bool,
    frames: Vec<Vec<Part>>,
    owners: Vec<String>,
    parts: Vec<Part>,
    capture: Option<usize>,
}

#[derive(Debug, PartialEq)]
enum Part {
    Query(Value),
    Scoped(Value),
    Filter(&'static str, Value),
    Nth(Value),
    Combine(String, Value),
    Layout(Value),
}

impl Selector {
    pub(crate) fn lower(mut self) -> Result<Value, SelectorError> {
        if let Some(i) = self.capture {
            if i + 1 < self.parts.len() {
                let suffix = chain(self.parts.split_off(i + 1));
                self.parts.push(Part::Filter("has", suffix));
            }
        }
        let mut spec = chain(self.parts);
        if self.capture.is_some() {
            spec["capture"] = true.into();
        }
        for (i, parts) in self.frames.into_iter().rev().enumerate() {
            if i >= 127 {
                return Err(SelectorError::Syntax(
                    "Selector exceeds the maximum query depth".into(),
                ));
            }
            let mut owner = chain(parts);
            for query in [&mut owner, &mut spec] {
                if query.get("light").is_some() {
                    query["in_chain"] = true.into();
                }
            }
            let source = self.owners.pop().unwrap_or_default();
            let mut frame = json!({"kind":"frame","frame_strict":true,"frame_selector":source});
            frame["frame_selector_spec"] = owner;
            frame["inner"] = spec;
            spec = frame;
        }
        if self.any_frame {
            spec["any_frame"] = true.into();
        }
        // Count containers, including regex objects and arrays, as serde_json does.
        fn fits(v: &Value, depth: usize) -> bool {
            match v {
                Value::Array(a) => depth < 127 && a.iter().all(|v| fits(v, depth + 1)),
                Value::Object(m) => depth < 127 && m.values().all(|v| fits(v, depth + 1)),
                _ => true,
            }
        }
        if !fits(&spec, 0) {
            return Err(SelectorError::Syntax(
                "Selector exceeds the maximum query depth".into(),
            ));
        }
        Ok(spec)
    }
}

fn chain(parts: Vec<Part>) -> Value {
    let mut steps = Vec::with_capacity(parts.len());
    for part in parts {
        let (mut step, key, value) = match part {
            Part::Query(inner) => {
                steps.push(inner);
                continue;
            }
            Part::Scoped(inner) => (json!({"kind":"scoped"}), "inner", inner),
            Part::Nth(index) => (json!({"kind":"nth"}), "index", index),
            Part::Filter(key, value) => (json!({"kind":"filtered"}), key, value),
            Part::Layout(condition) => (json!({"kind":"layout"}), "condition", condition),
            Part::Combine(kind, right) => (json!({"kind":kind}), "right", right),
        };
        step[key] = value;
        steps.push(step);
    }
    if steps.len() == 1 {
        return steps.remove(0);
    }
    let mut chain = json!({"kind":"chain"});
    chain["steps"] = Value::Array(steps);
    chain
}

#[test]
fn selector_grammar() {
    for (expected, inputs) in [
        ("css", r#"*;[id=x];[x=">>"];css = div;.//a;`a>>b`;a\>>b;css:light=x;:scope"#),
        ("css", r#"button:nth-child(2n+1 of [data-tip=":visible"]);[title=":text"];/*:visible*/div;div\:visible;:visible-x;:has(i):has(b);a:nth-child(1 of :visible)"#),
        ("css_ext", r#"button:\74 ext("Save");button:/**/text("Save");:ViSiBlE;:is(:light(i));section:has(div:has(button));:has(:not(:h\61 s(i)));:nth-child(1):visible;button:not(+ .item);:is(i, /**/+ div);:where(> i)"#),
        ("xpath", "//a;(//a)[1];((//a));..;../a;xpath=.//a;xpath:light=//a"),
        ("text_selector", r#""Hello";'Hi';text=hello;text=/a/b/i;internal:text="hi"s;text:light=a"#),
        ("attribute", "id=x;id:light=x;data-test=x;data-testid=x;data-test-id:light=x;internal:attr=[title=x]"),
        ("test_id", r#"internal:testid=["data-pw,data-ti"="x"s]"#),
        ("role", r#"role=BUTTON;role=button[name=/[a/b]/i];role=checkbox[checked="mixed"];internal:role=tab[selected]"#),
        ("role nth", r#"internal:role=button[description=/[\'"]/] >> nth=0;role=button[name= /['"/]>>a\/b/im] >> nth=-1"#),
        ("attribute css", r#"internal:attr=[title=/["\]/]>>/u] >> a"#),
        ("test_id nth", r#"internal:testid=[data-testid=/['"]/] >> nth=0"#),
        ("role css", "role=button[disabled] >> span"),
        ("css invalid_role", "css=#missing >> internal:role=checkbox[name=/Save/][pressed=true]"),
        ("css css", "a,b >> c;#x >> + div;#x >> :scope ~ div;css = a>>css=b"),
        ("text_selector css", r#"text=lo" >> span;"a >> b" >> i"#),
        ("css nth", "a>>nth=-1;a>>nth=;a>>nth=1.5;a>>nth=abc"),
        ("css visible", "a >> visible=true;a >> visible=false"),
        ("css has", r#"div >> internal:has="span""#),
        ("css has_not", r#"div >> internal:has-not="i""#),
        ("css and", r#"div >> internal:and=".x""#),
        ("css or", r#"div >> internal:or="span""#),
        ("css layout", r#"a >> near="b",5;a >> left-of="b""#),
        ("raw", r###"##;css:light=##;row];div >> ## >> nth=0;div >> internal:has="span!";div >> near="##",2"###),
        ("!Unknown engine", "foo=x;Foo=x;*=div;role:light=x"),
        ("!Only one", "*css=a >> *text=x"),
        ("!Can't query n-th", "*css=a >> nth=0;a>>nth=1>>*css=b"),
        ("!Unexpected token", "a >> ; >> b;a>>>>b;css="),
        ("!Malformed selector", r#"a >> near=x;a >> near="x",false;a >> internal:has="b",1"#),
        ("!cannot be first", r#"internal:has="a";near="b""#),
        ("!cannot start", "internal:control=enter-frame >> b"),
        ("!cannot end", "a >> internal:control=enter-frame"),
        ("!Can not capture", "*css=a >> internal:control=enter-frame >> b"),
        ("css", "internal:control=any-frame >> button"),
        ("css nth css", "internal:control=any-frame >> div >> nth=1 >> span"),
        ("!frameLocator() is not allowed", r##"internal:control=any-frame >> #f >> internal:control=enter-frame >> a >> internal:or="internal:control=any-frame >> #f >> internal:control=enter-frame >> b""##),
        ("!cannot be empty after frameLocator()", "internal:control=any-frame"),
        ("!only allowed as the first selector token", "a >> internal:control=any-frame >> b;iframe >> internal:control=enter-frame >> internal:control=any-frame >> b"),
        ("!cannot end", "internal:control=any-frame >> iframe >> internal:control=enter-frame"),
        ("!unexpected symbol", "role=button[];role=button[name={x}];role=foo/bar"),
        ("!Unexpected end", "role=button[name=/x;role=button[name='x"),
        ("!cannot use", "role=button[name*=/x/];role=button[disabled*=true]"),
        ("!must be one of", "role=checkbox[checked=True];role=button[foo]"),
    ] {
        for input in inputs.split(';') {
            if expected == "raw" {
                assert_eq!(render(input), input);
                continue;
            }
            let parsed = parse(input);
            if let Some(message) = expected.strip_prefix('!') {
                assert!(parsed.unwrap_err().to_string().contains(message), "{input}");
                continue;
            }
            let selector = parsed.unwrap();
            let kinds: Vec<_> = selector.parts.iter().map(|part| match part {
                Part::Query(v) => v["kind"].as_str().unwrap(),
                Part::Scoped(_) => "scoped",
                Part::Filter(key, _) => *key,
                Part::Nth(_) => "nth",
                Part::Combine(op, _) => op.as_str(),
                Part::Layout(_) => "layout",
            }).collect();
            assert_eq!(kinds.join(" "), expected, "{input}");
        }
    }
    for (input, capture, expected) in [
        ("css = div", None, json!({"selector":" div"})),
        ("*css=a >> b", Some(0), json!({"selector":"b"})),
        (
            "a >> *text=/ab/ig",
            Some(1),
            json!({"text":{"kind":"regex","pattern":"ab","flags":"ig"}}),
        ),
        (
            "iframe >> internal:control=enter-frame >> *css=p",
            Some(0),
            json!({"selector":"p"}),
        ),
        (
            r#"internal:text="a\nb"s"#,
            None,
            json!({"text":"a\nb","exact":true}),
        ),
        (
            r#"internal:label="\u0041"i"#,
            None,
            json!({"value":"A","exact":false}),
        ),
        (
            "internal:attr=[title=true]",
            None,
            json!({"value":true,"exact":true}),
        ),
        (
            "internal:testid=[data-testid=false]",
            None,
            json!({"value":false}),
        ),
        (
            "role=button[name^='ab'i]",
            None,
            json!({"name":"ab","name_op":"^=","name_exact":false}),
        ),
        (
            "internal:role=button[description='Straße'i]",
            None,
            json!({"description_op":"*=","description_exact":false}),
        ),
        (
            "role=heading[level=bad][level=1]",
            None,
            json!({"levels":["bad","1"]}),
        ),
        (
            "role=heading[level=][level=Infinity]",
            None,
            json!({"levels":["","Infinity"]}),
        ),
        (
            "role=button[name=/(/][name=/[a/b]/ig]",
            None,
            json!({
                "patterns":[{"kind":"regex","pattern":"(","flags":""},{"kind":"regex","pattern":"[a/b]","flags":"ig"}],
                "attribute_source":"button[name=/(/][name=/[a/b]/ig]"
            }),
        ),
        ("aria-ref=e1", None, json!({"kind":"aria-ref","ref":"e1"})),
        (
            "internal:control=any-frame >> aria-ref=f2e4",
            None,
            json!({"kind":"aria-ref","ref":"f2e4"}),
        ),
        (
            "iframe >> internal:control=enter-frame >> aria-ref=f1e2",
            None,
            json!({"kind":"aria-ref","ref":"f1e2"}),
        ),
    ] {
        let selector = parse(input).unwrap();
        assert_eq!(selector.capture, capture, "{input}");
        let Some(Part::Query(actual)) = selector.parts.last() else {
            panic!("{input}")
        };
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&actual[key.as_str()], value, "{input}: {key}");
        }
    }
    for (input, error) in [
        ("internal:text='Save'", "SyntaxError: Unexpected token ''', \"'Save'\" is not valid JSON"),
        ("internal:label='Save'", "SyntaxError: Unexpected token ''', \"'Save'\" is not valid JSON"),
        ("i >> internal:has-text='x'", "SyntaxError: Unexpected token ''', \"'x'\" is not valid JSON"),
        ("internal:attr=[title]", "Error: Malformed attribute selector: [title]"),
        ("internal:testid=[x]", "Error: Malformed test id selector: [x]"),
        ("*css=iframe >> internal:control=enter-frame", "Selector cannot end with entering frame, while parsing selector *css=iframe >> internal:control=enter-frame"),
        ("aria-template={}", "aria-template selectors are not supported"),
        ("div >> internal:control=bogus", "Internal error, unknown internal:control selector bogus"),
    ] {
        assert_eq!(parse(input).unwrap_err().to_string(), error);
    }
    for (selector, expected) in [
        ("internal:control=any-frame", "frame_locator()"),
        (
            "internal:control=any-frame >> #x >> internal:control=enter-frame >> button",
            r##"frame_locator().locator("#x").content_frame.locator("button")"##,
        ),
        (
            r#"button >> internal:or="internal:control=any-frame >> a""#,
            r#"locator("button").or_(frame_locator().locator("a"))"#,
        ),
    ] {
        assert_eq!(render(selector), expected);
    }
    for op in ["and", "or", "chain", "has", "has-not"] {
        for outer in ["", "internal:control=any-frame >> "] {
            let input = format!(r#"{outer}div >> internal:{op}="internal:control=any-frame >> a""#);
            let error = compile(&input).err().unwrap().to_string();
            assert_eq!(error, format!("frameLocator() is not allowed inside composite locators, while querying \"{}\"", render(&input)));
        }
        for prefix in ["", "iframe >> "] {
            let input =
                format!(r#"div >> internal:{op}="{prefix}internal:control=enter-frame >> a""#);
            assert_eq!(parse(&input).unwrap_err().to_string(), format!("Frame locators are not allowed inside composite locators, while querying \"{input}\""));
        }
    }
}

#[test]
fn locator_trees() {
    for (input, path, expected) in [
        ("button", "", json!({"kind":"css","selector":"button"})),
        (
            "internal:control=any-frame >> button",
            "/any_frame",
            json!(true),
        ),
        (
            "internal:control=any-frame >> *css=div >> span",
            "/steps/1/has/selector",
            json!("span"),
        ),
        (
            r##"internal:control=any-frame >> #f >> internal:control=enter-frame >> a >> internal:or="#f >> internal:control=enter-frame >> b""##,
            "/inner/steps/1/right/selector",
            json!("b"),
        ),
        ("a,b >> c", "/steps/0/selector", json!("a,b")),
        (
            "css = div >> css = span",
            "/steps/1/selector",
            json!(" span"),
        ),
        ("*css=div >> \"b\"", "/steps/1/has/text", json!("b")),
        ("a >> visible=true", "/steps/1/visible", json!(true)),
        ("a >> nth=-2", "/steps/1/index", json!(-2)),
        (
            "a >> internal:chain=\"b >> nth=0\"",
            "/steps/1/inner/steps/1/index",
            json!(0),
        ),
        (
            "a >> internal:or=\"b\"",
            "/steps/1/right/selector",
            json!("b"),
        ),
        (
            "a >> below=\"b\",20",
            "/steps/1/condition/distance",
            json!(20),
        ),
        ("role=button[name^='ab'i]", "/name_op", json!("^=")),
        (
            "#missing >> internal:role=checkbox[name=/Save/][pressed=true]",
            "/steps/1/message",
            json!(r#""pressed" attribute is only supported for roles: "button""#),
        ),
        ("id:light=x", "/light", json!("id:light")),
        (
            "iframe >> internal:control=enter-frame >> i",
            "/frame_strict",
            json!(true),
        ),
        (
            r#"*css=div >> internal:or="span""#,
            "/steps/1/has/kind",
            json!("or"),
        ),
        (
            r#"*css=div >> internal:and=":scope""#,
            "/steps/1/has/right/selector",
            json!(":scope"),
        ),
        ("#a >> > i, + div", "/steps/1/selector", json!("> i, + div")),
        (
            "iframe >> internal:control=enter-frame >> button",
            "/inner/selector",
            json!("button"),
        ),
        (
            r##"#f >> internal:control=enter-frame >> body >> internal:chain="#f >> internal:control=enter-frame >> *css=section >> span""##,
            "/inner/steps/1/inner/steps/1/has/selector",
            json!("span"),
        ),
    ] {
        let tree = parse(input).unwrap().lower().unwrap();
        assert_eq!(tree.pointer(path), Some(&expected), "{input}");
    }
    for (input, kind) in [
        ("internal:role=button >> nth=0", "nth"),
        ("role=heading[level=2] >> nth=-1", "nth"),
        ("role=button >> nth=1.5", "chain"),
        ("div >> role=button >> nth=0", "chain"),
    ] {
        let compiled = compile(input).unwrap();
        let tree = lowered(compiled.wire(true)).unwrap();
        assert_eq!(tree["kind"], kind, "{input}");
    }
    let long = "button".to_owned() + &" >> :scope".repeat(199);
    let tree = parse(&long).unwrap().lower().unwrap();
    assert_eq!(tree["steps"].as_array().unwrap().len(), 200);
    assert_eq!(
        serde_json::from_str::<Value>(&tree.to_string()).unwrap(),
        tree
    );
    let deep = "iframe >> internal:control=enter-frame >> ".repeat(126) + "role=button[name=/x/]";
    assert!(parse(&deep).unwrap().lower().is_err());
}
