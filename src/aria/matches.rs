use super::template::{Mode, Pattern, Template, Text};
use super::tree::{Child, Node, Tree};
use super::Limits;
use crate::{OperationDeadline, RwResult};
use serde_json::Value;
use std::collections::HashSet;

type Hits = HashSet<(usize, usize)>;

impl Text {
    fn matches(&self, actual: &str, slot: usize, hits: &Hits, name: bool) -> bool {
        if self.normalized.is_empty() && self.regex.is_none() {
            return true;
        }
        !actual.is_empty()
            && (actual == self.normalized
                || (!name && actual == self.raw)
                || self.regex.is_some_and(|id| hits.contains(&(id, slot))))
    }
}

impl Pattern {
    fn matches_node(&self, node: &Node, hits: &Hits) -> bool {
        if self.text.is_some()
            || (self.role != "fragment" && self.role != node.role)
            || !self.name.matches(&node.name, node.slot, hits, true)
        {
            return false;
        }
        for (key, expected) in &self.states {
            // The template grammar accepts active, but default snapshots don't compare it.
            if key == "active" {
                continue;
            }
            let Some((_, actual)) = node.states.iter().find(|(k, _)| *k == key.as_str()) else {
                return false;
            };
            if key == "level" {
                if actual.as_f64() != expected.as_f64() {
                    return false;
                }
            } else if actual != expected {
                return false;
            }
        }
        // As in the reference, only /url constrains a match.
        if let Some((_, expected)) = self.props.iter().rev().find(|(key, _)| key == "url") {
            let url = node
                .props
                .iter()
                .find(|(key, _)| *key == "url")
                .map_or("", |(_, v)| v.as_str());
            if !expected.matches(url, node.slot + 1, hits, false) {
                return false;
            }
        }
        true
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
        if !root.matches_node(&tree.0[id], hits) {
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
            let children = &tree.0[frame.node].children;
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
                    parent.next = tree.0[parent.node].children.len();
                }
                continue;
            }
            let child = &children[frame.next];
            frame.next += 1;
            let index = expected[frame.wanted];
            let pattern = &self.nodes[index];
            match child {
                Child::Node(node) if pattern.matches_node(&tree.0[*node], hits) => {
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
                Child::Text(s, slot)
                    if pattern
                        .text
                        .as_ref()
                        .is_some_and(|p| p.matches(s, *slot, hits, false)) =>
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
            for child in tree.0[id].children.iter().rev() {
                match child {
                    Child::Node(index) => pending.push(*index),
                    Child::Text(s, slot) => {
                        if self.nodes[self.root]
                            .text
                            .as_ref()
                            .is_some_and(|p| p.matches(s, *slot, hits, false))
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
        mut payload: Value,
        negated: bool,
        deadline: OperationDeadline,
    ) -> RwResult<Option<String>> {
        let limits = Limits {
            deadline: Some(deadline),
            cancel: None,
        };
        // A slash-delimited property or text can still match literally. A
        // role name written as a pattern has no literal interpretation.
        if let Some(invalid) = payload["invalid"].as_array() {
            for pair in invalid {
                let id = pair[0].as_u64().ok_or_else(super::tree::malformed)? as usize;
                if self.nodes.iter().any(|p| p.name.regex == Some(id)) {
                    return Err(crate::RwError::JavaScript(
                        pair[1].as_str().unwrap_or_default().into(),
                    ));
                }
            }
        }
        let wire = payload["wire"]
            .as_str()
            .ok_or_else(super::tree::malformed)?;
        let tree = Tree::decode(wire, false, limits)?;
        let hits: Hits = serde_json::from_value(payload["hits"].take())?;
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
                    .matches_deep(&list, &Hits::new(), Limits::default())
                    .unwrap(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn state_presence_and_browser_regex_hits() {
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
            let hits = hits.into_iter().collect();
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
