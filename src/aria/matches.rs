use super::template::{Mode, Pattern, Template, Text};
use super::tree::{Child, Node, Tree};
use super::Limits;
use crate::{OperationDeadline, RwResult};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct Hits<'a> {
    strings: HashMap<&'a str, usize>,
    pairs: HashSet<(usize, usize)>,
    invalid: HashMap<usize, &'a str>,
}

impl Text {
    fn matches(&self, actual: &str, hits: &Hits, name: bool) -> bool {
        if self.normalized.is_empty() && self.regex.is_none() {
            return true;
        }
        !actual.is_empty()
            && (actual == self.normalized
                || (!name && actual == self.raw)
                || self.regex.is_some_and(|id| {
                    hits.strings
                        .get(actual)
                        .is_some_and(|&key| hits.pairs.contains(&(id, key)))
                }))
    }
}

impl Pattern {
    fn matches_node(&self, node: &Node, hits: &Hits) -> RwResult<bool> {
        if self.text.is_some() || (self.role != "fragment" && self.role != node.role) {
            return Ok(false);
        }
        for (key, expected) in &self.states {
            // The template grammar accepts active, but default snapshots don't compare it.
            if key == "active" {
                continue;
            }
            let Some((_, actual)) = node.states.iter().find(|(k, _)| *k == key.as_str()) else {
                return Ok(false);
            };
            if key == "level" {
                if actual.as_f64() != expected.as_f64() {
                    return Ok(false);
                }
            } else if actual != expected {
                return Ok(false);
            }
        }
        if !node.name.is_empty() {
            if let Some(reason) = self.name.regex.and_then(|i| hits.invalid.get(&i)) {
                return Err(crate::RwError::JavaScript((*reason).into()));
            }
        }
        if !self.name.matches(&node.name, hits, true) {
            return Ok(false);
        }
        // As in the reference, only /url constrains a match.
        if let Some((_, expected)) = self.props.iter().rev().find(|(key, _)| key == "url") {
            let url = node
                .props
                .iter()
                .find(|(key, _)| *key == "url")
                .map_or("", |(_, v)| v.as_str());
            if !expected.matches(url, hits, false) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

struct Cursor {
    node: usize,
    pattern: usize,
    mode: Mode,
    next: usize,
    wanted: usize,
}

impl Template {
    // Consume each candidate once in containment mode. Exact lists cannot
    // skip children. Only deep equality changes the default at the next level.
    fn matches_at(
        &self,
        tree: &Tree,
        id: usize,
        hits: &Hits,
        limits: Limits<'_>,
    ) -> RwResult<bool> {
        let root = &self.nodes[self.root];
        if !root.matches_node(&tree.nodes[id], hits)? {
            return Ok(false);
        }
        let mut stack = vec![Cursor {
            node: id,
            pattern: self.root,
            mode: root.mode.unwrap_or(Mode::Contain),
            next: 0,
            wanted: 0,
        }];
        while let Some(frame) = stack.last_mut() {
            limits.check()?;
            let children = &tree.nodes[frame.node].children;
            let expected = &self.nodes[frame.pattern].children;
            let equal = frame.mode != Mode::Contain;
            if frame.wanted == expected.len()
                || children.len() - frame.next < expected.len() - frame.wanted
                || (equal && children.len() != expected.len())
            {
                let matched =
                    frame.wanted == expected.len() && (!equal || frame.next == children.len());
                stack.pop();
                let Some(parent) = stack.last_mut() else {
                    return Ok(matched);
                };
                if matched {
                    parent.wanted += 1;
                } else if parent.mode != Mode::Contain {
                    parent.next = tree.nodes[parent.node].children.len();
                }
                continue;
            }
            let child = &children[frame.next];
            frame.next += 1;
            let index = expected[frame.wanted];
            let pattern = &self.nodes[index];
            match child {
                Child::Node(node) if pattern.matches_node(&tree.nodes[*node], hits)? => {
                    let default = if frame.mode == Mode::Deep {
                        Mode::Deep
                    } else {
                        Mode::Contain
                    };
                    stack.push(Cursor {
                        node: *node,
                        pattern: index,
                        mode: pattern.mode.unwrap_or(default),
                        next: 0,
                        wanted: 0,
                    });
                }
                Child::Text(s)
                    if pattern
                        .text
                        .as_ref()
                        .is_some_and(|p| p.matches(s, hits, false)) =>
                {
                    frame.wanted += 1;
                }
                _ if equal => frame.next = children.len(),
                _ => {}
            }
        }
        Ok(false)
    }

    fn matches_deep(&self, tree: &Tree, hits: &Hits, limits: Limits<'_>) -> RwResult<bool> {
        let mut pending = vec![0];
        while let Some(id) = pending.pop() {
            limits.check()?;
            if self.matches_at(tree, id, hits, limits)? {
                return Ok(true);
            }
            for child in tree.nodes[id].children.iter().rev() {
                limits.check()?;
                match child {
                    Child::Node(index) => pending.push(*index),
                    Child::Text(s) => {
                        if self.nodes[self.root]
                            .text
                            .as_ref()
                            .is_some_and(|p| p.matches(s, hits, false))
                        {
                            return Ok(true);
                        }
                    }
                }
            }
        }
        Ok(false)
    }

    pub(crate) fn compare(
        &self,
        payload: Value,
        negated: bool,
        deadline: OperationDeadline,
        cancel: Option<&crate::CancelToken>,
    ) -> RwResult<Option<String>> {
        let limits = Limits {
            deadline: Some(deadline),
            cancel,
        };
        let wire = payload["wire"]
            .as_str()
            .ok_or_else(super::tree::malformed)?;
        let strings = payload["strings"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let tree = Tree::unpack(wire, false, limits, strings)?;
        let mut hits = Hits::default();
        for (i, value) in strings.iter().enumerate() {
            limits.check()?;
            hits.strings
                .insert(value.as_str().ok_or_else(super::tree::malformed)?, i);
        }
        for pair in payload["invalid"].as_array().into_iter().flatten() {
            limits.check()?;
            hits.invalid.insert(
                pair[0].as_u64().ok_or_else(super::tree::malformed)? as usize,
                pair[1].as_str().ok_or_else(super::tree::malformed)?,
            );
        }
        for pair in payload["hits"]
            .as_str()
            .unwrap_or_default()
            .split_terminator(';')
        {
            limits.check()?;
            let (pattern, id) = pair.split_once(',').ok_or_else(super::tree::malformed)?;
            let parse = |s: &str| s.parse::<usize>().map_err(|_| super::tree::malformed());
            if hits.pairs.len() >= crate::CDP_WEBSOCKET_MAX_BYTES / 64 {
                return Err(super::tree::tree_limit());
            }
            hits.pairs.insert((parse(pattern)?, parse(id)?));
        }
        if self.matches_deep(&tree, &hits, limits)? != negated {
            return Ok(None);
        }
        tree.write_tree(false, None, limits, |_, _| {}).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_and_exact_matching() {
        let list = Tree::read(
            r#"[["list"],["listitem"],"One",0,["listitem"],"Two",0,["listitem"],"Three",0,0]"#,
        )
        .unwrap();
        for (source, expected) in [
            ("- listitem: One\n- listitem: Three", true),
            ("- listitem: Three\n- listitem: One", false),
            ("- listitem: One\n- listitem: One", false),
            (
                "- list:\n  - /children: equal\n  - listitem: One\n  - listitem: Three",
                false,
            ),
            ("- /children: equal\n- list", true),
            ("- /children: deep-equal\n- list", false),
            (
                "- /children: deep-equal\n- list:\n  - /children: contain\n  - listitem: Three",
                true,
            ),
            ("- text: Two", true),
            ("- listitem: |\n     Three\n", true),
        ] {
            let template = Template::parse(source).unwrap();
            assert_eq!(
                template
                    .matches_deep(&list, &Hits::default(), Limits::default())
                    .unwrap(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn state_presence_and_browser_regex_hits() {
        let deadline = OperationDeadline::new(std::time::Duration::from_secs(10));
        let wire = r#"[["link",13,1,-2,8,0],4,5,0]"#;
        let payload = serde_json::json!({"wire":wire, "strings":["/auth?r=/","Log in","A","B","AB"], "hits":"0,1;1,0;2,4;"});
        let t = Template::parse("- link /^Log/:\n  - /url: /auth/\n  - text: /(?<=A)B/").unwrap();
        assert!(t.compare(payload, false, deadline, None).unwrap().is_none());
        let t = Template::parse("- button /(/").unwrap();
        for (role, fails) in [("heading", false), ("button", true)] {
            let wire = serde_json::json!([[role, "Save"], 0]).to_string();
            let payload = serde_json::json!({"wire":wire,"invalid":[[0,"Invalid pattern"]]});
            assert_eq!(t.compare(payload, true, deadline, None).is_err(), fails);
        }
        let icon = Tree::read(r#"[["button","\ue000e000"],0]"#).unwrap();
        for (literal, matches) in [("\u{e000}", true), ("\u{e000}e000", false)] {
            let t = Template::parse(&format!("- button \"{literal}\"")).unwrap();
            assert_eq!(
                t.matches_deep(&icon, &Hits::default(), Limits::default())
                    .unwrap(),
                matches
            );
        }
        let tree = Tree::read(
            r#"[["link","Log in",-2,8,"/auth?r=/"],"A","B",0,["checkbox",0,"mixed",-7],0]"#,
        )
        .unwrap();
        for (source, hits, expected) in [
            ("- checkbox [checked=mixed] [required=false]", vec![], true),
            ("- checkbox [checked=false]", vec![], false),
            ("- link [expanded=false]", vec![], false),
            ("- link [disabled=false]", vec![], true),
            ("- link:\n  - /url: /auth?r=/", vec![], true),
            ("- link:\n  - /url: /[a/", vec![], false),
            (
                "- link /Log/:\n  - /url: /auth/\n  - text: /AB/",
                vec![(0, 0), (1, 1), (2, 2)],
                true,
            ),
            (
                "- link /Log/:\n  - /url: /auth/",
                vec![(0, 0), (1, 2)],
                false,
            ),
        ] {
            let template = Template::parse(source).unwrap();
            let hits = Hits {
                strings: HashMap::from([("Log in", 0), ("/auth?r=/", 1), ("AB", 2)]),
                pairs: hits.into_iter().collect(),
                ..Default::default()
            };
            assert_eq!(
                template
                    .matches_deep(&tree, &hits, Limits::default())
                    .unwrap(),
                expected,
                "{source}"
            );
        }
    }
}
