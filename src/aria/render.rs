use super::tree::{whitespace, Child, Node, Tree};
use super::{too_large, Limits, MAX_BYTES};
use crate::RwResult;
use serde_json::Value;

fn needs_quotes(s: &str) -> bool {
    if s.is_empty()
        || s.starts_with(whitespace)
        || s.ends_with(whitespace)
        || s.starts_with(|c: char| "-&*[],?!>|@\"'#%".contains(c))
        || s.ends_with(':')
        || s.contains(['{', '}', '`', '\n', '\r'])
    {
        return true;
    }
    let mut prev = '\0';
    for c in s.chars() {
        if matches!(c, '\0'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\x7f'..='\u{9f}')
            || prev == ':' && whitespace(c)
            || whitespace(prev) && c == '#'
        {
            return true;
        }
        prev = c;
    }
    if matches!(s, "Infinity" | "+Infinity")
        || s.len() <= 5
            && matches!(
                s.to_ascii_lowercase().as_str(),
                "y" | "n"
                    | "yes"
                    | "no"
                    | "true"
                    | "false"
                    | "on"
                    | "off"
                    | "null"
                    | "~"
                    | ".inf"
                    | ".nan"
                    | "+.inf"
                    | "+.nan"
            )
    {
        return true;
    }
    // JavaScript Number also recognizes unsigned hexadecimal, octal and binary.
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case(prefix)) {
            return s.len() > 2 && s[2..].chars().all(|c| c.is_digit(radix));
        }
    }
    s.bytes().any(|c| c.is_ascii_digit()) && s.parse::<f64>().is_ok()
}

// All page strings and indentation pass through this writer. Limit both the
// final length and intermediate escaped keys, even with unlimited time.
struct Output<'a> {
    text: String,
    limits: Limits<'a>,
}

impl Output<'_> {
    fn reserve(&mut self, bytes: usize) -> RwResult<()> {
        self.limits.check()?;
        if bytes > MAX_BYTES - self.text.len() {
            return Err(too_large());
        }
        self.text.try_reserve(bytes).map_err(|_| too_large())
    }

    fn add(&mut self, value: &str) -> RwResult<()> {
        self.reserve(value.len())?;
        self.text.push_str(value);
        Ok(())
    }

    fn line(&mut self, depth: usize) -> RwResult<()> {
        if !self.text.is_empty() {
            self.add("\n")?;
        }
        let spaces = depth.saturating_mul(2);
        self.reserve(spaces)?;
        self.text.extend(std::iter::repeat_n(' ', spaces));
        self.add("- ")
    }

    fn string(&mut self, s: &str, json: bool) -> RwResult<()> {
        let quote = json || needs_quotes(s);
        if quote {
            self.add("\"")?;
        }
        let mut start = 0;
        let mut chars = s.char_indices();
        while let Some((i, c)) = chars.next() {
            if i - start >= 16384 {
                self.add(&s[start..i])?;
                start = i;
            }
            if c == '\u{e000}' {
                self.add(&s[start..i])?;
                let code = s.get(i + 3..i + 7).ok_or_else(super::tree::malformed)?;
                if code == "e000" {
                    self.add("\u{e000}")?;
                } else {
                    self.add("\\u")?;
                    self.add(code)?;
                }
                chars.nth(3);
                start = i + 7;
                continue;
            }
            if !quote || !(matches!(c, '"' | '\\') || c < ' ' || (!json && c.is_control())) {
                continue;
            }
            self.add(&s[start..i])?;
            match c {
                '"' => self.add("\\\"")?,
                '\\' => self.add("\\\\")?,
                '\x08' => self.add("\\b")?,
                '\x0c' => self.add("\\f")?,
                '\n' => self.add("\\n")?,
                '\r' => self.add("\\r")?,
                '\t' => self.add("\\t")?,
                _ if json => self.add(&format!("\\u{:04x}", c as u32))?,
                _ => self.add(&format!("\\x{:02x}", c as u32))?,
            }
            start = i + c.len_utf8();
        }
        self.add(&s[start..])?;
        if quote {
            self.add("\"")?;
        }
        Ok(())
    }

    fn field(&mut self, key: &str, value: &str) -> RwResult<()> {
        self.add(&format!(",\"{key}\":"))?;
        self.string(value, true)
    }
}

impl Node {
    fn flags(&self) -> impl Iterator<Item = &(&'static str, Value)> {
        self.states
            .iter()
            .filter(|(_, value)| *value != false && *value != 0)
    }

    fn yaml(&self, out: &mut Output<'_>, depth: usize, descend: bool, agent: bool) -> RwResult<()> {
        let mut key = Output {
            text: String::new(),
            limits: out.limits,
        };
        key.add(&self.role)?;
        if !self.name.is_empty() && (agent || super::tree::units(&self.name) <= 900) {
            key.add(" ")?;
            key.string(&self.name, true)?;
        }
        for (flag, value) in self.flags() {
            key.add(&format!(" [{flag}"))?;
            if let Some(s) = value.as_str() {
                key.add("=")?;
                key.add(s)?;
            } else if value != &Value::Bool(true) {
                key.add(&format!("={value}"))?;
            }
            key.add("]")?;
        }
        if self.hidden {
            key.add(" [aria-hidden]")?;
        }
        if let Some(id) = &self.reference {
            key.add(&format!(" [ref={id}]"))?;
            if self.cursor {
                key.add(" [cursor=pointer]")?;
            }
        }
        if let Some([x, y, w, h]) = self.bounds {
            key.add(&format!(" [box={x},{y},{w},{h}]"))?;
        }
        if needs_quotes(&key.text) {
            out.add("'")?;
            for part in key.text.split_inclusive('\'') {
                out.add(part)?;
                if part.ends_with('\'') {
                    out.add("'")?;
                }
            }
            out.add("'")?;
        } else {
            out.add(&key.text)?;
        }
        if descend || !self.props.is_empty() || self.text().is_some() {
            out.add(":")?;
        }
        for (key, value) in &self.props {
            out.line(depth + 1)?;
            out.add(&format!("/{key}: "))?;
            out.string(value, false)?;
        }
        if let Some(text) = self.text() {
            if !self.props.is_empty() {
                out.line(depth + 1)?;
                out.add("text:")?;
            }
            out.add(" ")?;
            out.string(text, false)?;
        }
        Ok(())
    }

    fn json(&self, out: &mut Output<'_>, descend: bool) -> RwResult<()> {
        out.add("{\"role\":")?;
        out.string(&self.role, true)?;
        if !self.name.is_empty() {
            out.field("name", &self.name)?;
        }
        for (key, value) in self.flags() {
            out.add(&format!(",\"{key}\":{value}"))?;
        }
        if self.hidden {
            out.add(",\"ariaHidden\":true")?;
        }
        if let Some(id) = &self.reference {
            out.field("ref", id)?;
            if self.cursor {
                out.field("cursor", "pointer")?;
            }
        }
        if let Some([x, y, w, h]) = self.bounds {
            out.add(&format!(
                ",\"box\":{{\"x\":{x},\"y\":{y},\"width\":{w},\"height\":{h}}}"
            ))?;
        }
        for (key, value) in &self.props {
            out.field(key, value)?;
        }
        if let Some(text) = self.text() {
            out.field("text", text)?;
        }
        out.add(if descend { ",\"children\":[" } else { "}" })
    }
}

impl Tree {
    #[cfg(test)]
    pub(super) fn render(&self, json: bool, limit: Option<usize>) -> String {
        self.write_tree(json, limit, Limits::default(), |_, _| {})
            .unwrap()
    }

    pub(super) fn write_tree(
        &self,
        json: bool,
        limit: Option<usize>,
        limits: Limits<'_>,
        mut record: impl FnMut(usize, usize),
    ) -> RwResult<String> {
        let mut out = Output {
            text: String::new(),
            limits,
        };
        if json {
            out.add("[")?;
        }
        let mut stack = vec![self.nodes[0].children.iter().enumerate()];
        while let Some(level) = stack.last_mut() {
            let Some((i, child)) = level.next() else {
                stack.pop();
                if json {
                    out.add(if stack.is_empty() { "]" } else { "]}" })?;
                }
                continue;
            };
            let depth = stack.len() - 1;
            if !json {
                out.line(depth)?;
            } else if i != 0 {
                out.add(",")?;
            }
            let id = match child {
                Child::Node(id) => *id,
                Child::Text(text) => {
                    if !json {
                        out.add("text: ")?;
                    } else if depth == 0 {
                        out.add("{\"role\":\"text\",\"text\":")?;
                    }
                    out.string(text, json)?;
                    if json && depth == 0 {
                        out.add("}")?;
                    }
                    continue;
                }
            };
            record(id, out.text.len());
            let node = &self.nodes[id];
            let descend = !node.children.is_empty()
                && node.text().is_none()
                && (depth == 0 || Some(depth) != limit);
            if json {
                node.json(&mut out, descend)?;
            } else {
                node.yaml(&mut out, depth, descend, self.agent)?;
            }
            if descend {
                stack.try_reserve(1).map_err(|_| too_large())?;
                stack.push(node.children.iter().enumerate());
            }
        }
        limits.check()?;
        Ok(out.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn projections_share_the_same_normalized_children() {
        for (case, wire, yaml, json) in [
            (
                "ownership from a shadow heading to a document button",
                json!([["heading","Heading",4,3],"Heading",["button","Owned",-2,-6],"Owned",0,0]),
                "- heading \"Heading\" [level=3]:\n  - text: Heading\n  - button \"Owned\"",
                json!([{"role":"heading","level":3,"name":"Heading","children":["Heading",{"role":"button","name":"Owned"}]}]),
            ),
            (
                "a real child of a heading",
                json!([["heading","API",4,3],["link","API",8,"/issues/1"],"API",0,0]),
                "- heading \"API\" [level=3]:\n  - link \"API\":\n    - /url: /issues/1",
                json!([{"role":"heading","level":3,"name":"API","children":[{"role":"link","name":"API","url":"/issues/1"}]}]),
            ),
            (
                "visible text different from the name",
                json!([["heading","A",4,1],"B",0]),
                "- heading \"A\" [level=1]: B",
                json!([{"role":"heading","level":1,"name":"A","text":"B"}]),
            ),
            (
                "only assigned shadow text",
                json!([["button","Shadow"],["paragraph"],"Shadow",0,0]),
                "- button \"Shadow\":\n  - paragraph: Shadow",
                json!([{"role":"button","name":"Shadow","children":[{"role":"paragraph","text":"Shadow"}]}]),
            ),
            (
                "text beside an image appears once",
                json!([["button","Named"],"A",["img","Icon"],0,0]),
                "- button \"Named\":\n  - text: A\n  - img \"Icon\"",
                json!([{"role":"button","name":"Named","children":["A",{"role":"img","name":"Icon"}]}]),
            ),
            (
                "generated inline text, block boundaries and whitespace",
                json!(["X","A",1,"\u{a0}B\u{ad}\u{200b}C",1,["iframe"],0]),
                "- text: XA BC\n- iframe",
                json!([{"role":"text","text":"XA BC"},{"role":"iframe"}]),
            ),
            (
                "only top-level strings get text roles",
                json!([["paragraph"]," Hello ",["link","/docs/",8,""],"/docs/",0," again ",0]),
                "- paragraph:\n  - text: Hello\n  - link \"/docs/\":\n    - /url: \"\"\n  - text: again",
                json!([{"role":"paragraph","children":["Hello",{"role":"link","name":"/docs/","url":""},"again"]}]),
            ),
            (
                "states, value, placeholder and rounded box",
                json!([["textbox","Query",-2,3,"grammar",6,1,9,"Hint",11,-1.5,2.5,9.1,7],"555",0]),
                "- textbox \"Query\" [invalid=grammar] [required] [box=-1,3,9,7]:\n  - /placeholder: Hint\n  - text: \"555\"",
                json!([{"role":"textbox","name":"Query","invalid":"grammar","required":true,"box":{"x":-1,"y":3,"width":9,"height":7},"placeholder":"Hint","text":"555"}]),
            ),
        ] {
            let tree = Tree::read(&wire.to_string()).unwrap();
            assert_eq!(tree.render(false, None), yaml, "{case}");
            let actual: Value = serde_json::from_str(&tree.render(true, None)).unwrap();
            assert_eq!(actual, json, "{case}");
        }
    }

    #[test]
    fn quote_yaml_keys_and_scalars() {
        for (raw, expected) in [
            ("", "\"\""),
            ("NO", "\"NO\""),
            ("Y", "\"Y\""),
            ("~", "\"~\""),
            ("+.Inf", "\"+.Inf\""),
            (".NaN", "\".NaN\""),
            ("0x10", "\"0x10\""),
            ("1e-2", "\"1e-2\""),
            ("-x", "\"-x\""),
            ("#x", "\"#x\""),
            ("abc #x", "\"abc #x\""),
            ("{x}", "\"{x}\""),
            ("]hello", "\"]hello\""),
            ("one:", "\"one:\""),
            ("a\u{85}b", "\"a\\x85b\""),
            ("a\t\n\\\"", "\"a\\t\\n\\\\\\\"\""),
            ("a\tb", "a\tb"),
            ("10:00", "10:00"),
            ("/auth?r=/", "/auth?r=/"),
            ("Infinityx", "Infinityx"),
        ] {
            let mut out = Output {
                text: String::new(),
                limits: Limits::default(),
            };
            out.string(raw, false).unwrap();
            assert_eq!(out.text, expected, "{raw:?}");
        }
        let odd = Tree::read(r#"[["button","\ue000d800",12],0]"#).unwrap();
        assert_eq!(
            odd.render(false, None),
            r#"- button "\ud800" [aria-hidden]"#
        );
        assert_eq!(
            odd.render(true, None),
            r#"[{"role":"button","name":"\ud800","ariaHidden":true}]"#
        );
        let tree = Tree::read(r#"[["button","It's: ready",5,"mixed"],0]"#).unwrap();
        assert_eq!(
            tree.render(false, None),
            "- 'button \"It''s: ready\" [pressed=mixed]'"
        );
        for len in [900, 901] {
            let name = "\u{e000}e000".repeat(len);
            let tree = Tree::read(&json!([["button", name], 0]).to_string()).unwrap();
            assert_eq!(tree.render(false, None).contains('\u{e000}'), len == 900);
        }
        for len in [450, 451] {
            let name = "😀".repeat(len);
            let tree = Tree::read(&json!([["link", name], 0]).to_string()).unwrap();
            assert_eq!(tree.render(false, None).contains(&name), len == 450);
            assert!(tree.render(true, None).contains(&name));
        }
    }

    #[test]
    fn depth_applies_to_children_but_keeps_scalar_text() {
        let tree =
            Tree::read(r#"[["list"],["listitem"],"first",0,["listitem"],["button","Go"],0,0,0]"#)
                .unwrap();
        assert_eq!(
            tree.render(false, Some(1)),
            "- list:\n  - listitem: first\n  - listitem"
        );
        assert_eq!(tree.render(true, Some(0)), tree.render(true, None));
        let deep = format!(
            "[{}\"text\"{}]",
            "[\"group\"],".repeat(50_000),
            ",0".repeat(50_000)
        );
        let tree = Tree::read(&deep).unwrap();
        assert_eq!(tree.render(false, Some(1)), "- group:\n  - group");
        let mut out = Output {
            text: String::new(),
            limits: Limits::default(),
        };
        assert!(out.line(MAX_BYTES).is_err());
        assert_eq!(tree.render(true, None).matches("\"group\"").count(), 50_000);
    }
}
