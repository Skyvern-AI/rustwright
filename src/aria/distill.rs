use super::tree::{Child, Node, Tree};
use super::{too_large, Limits};
use crate::RwResult;
use std::collections::HashSet;

fn identifying(role: &str) -> bool {
    matches!(
        role,
        "alertdialog"
            | "dialog"
            | "banner"
            | "complementary"
            | "contentinfo"
            | "form"
            | "main"
            | "navigation"
            | "region"
            | "search"
            | "application"
            | "document"
            | "figure"
            | "group"
            | "grid"
            | "listbox"
            | "menu"
            | "menubar"
            | "radiogroup"
            | "tablist"
            | "tabpanel"
            | "toolbar"
            | "tree"
            | "treegrid"
            | "table"
            | "columnheader"
            | "rowheader"
    )
}

fn shorten(href: &mut String, base: &reqwest::Url) {
    if href.starts_with("data:") {
        return;
    }
    let Ok(target) = base.join(href) else { return };
    let resolves = |s: &str| base.join(s).is_ok_and(|u| u == target);
    if let Some(suffix) = target
        .as_str()
        .strip_prefix(base.as_str())
        .filter(|s| resolves(s))
    {
        *href = suffix.to_owned();
        return;
    }
    if base.origin() == target.origin() {
        let mut path = target.path().to_owned();
        if let Some(q) = target.query() {
            path.push('?');
            path.push_str(q);
        }
        if let Some(h) = target.fragment() {
            path.push('#');
            path.push_str(h);
        }
        if resolves(&path) {
            *href = path;
            return;
        }
    }
    *href = target.to_string();
}

fn number(node: &Node) -> Option<u64> {
    node.reference.as_deref()?.strip_prefix('e')?.parse().ok()
}

fn plain(node: &Node) -> bool {
    node.role == "generic"
        && node.props.is_empty()
        && !node.hidden
        && !node.states.iter().any(|(k, _)| *k == "active")
}

impl Tree {
    // Process a single document. A child's final shape can change the name
    // of its parent, so enter and exit must interleave in document order.
    pub(super) fn distill(&mut self, limit: Option<i64>, limits: Limits<'_>) -> RwResult<()> {
        let nodes = &mut self.nodes;
        let base = nodes[0]
            .props
            .first()
            .and_then(|(_, s)| reqwest::Url::parse(s).ok());
        let seq = self.sequence;
        let mut pending = HashSet::new();
        let mut stack = vec![(
            0usize,
            std::mem::take(&mut nodes[0].children).into_iter(),
            false,
        )];
        while let Some((id, children, pointer)) = stack.last_mut() {
            limits.check()?;
            let (id, pointer) = (*id, *pointer);
            match children.next() {
                Some(Child::Text(s)) => {
                    let out = &mut nodes[id].children;
                    if let Some(Child::Text(last)) = out.last_mut() {
                        last.try_reserve(s.len()).map_err(|_| too_large())?;
                        last.push_str(&s);
                    } else {
                        out.try_reserve_exact(1)
                            .map_err(|_| super::tree::tree_limit())?;
                        out.push(Child::Text(s));
                    }
                    continue;
                }
                Some(Child::Node(child)) => {
                    let n = &mut nodes[child];
                    if let Some(key) = number(n) {
                        pending.extend(n.contributors.iter().copied());
                        let visible =
                            !limit.is_some_and(|d| d != 0 && (stack.len() as i64 - 1) > d);
                        if visible
                            && (n.role != "generic"
                                || n.children.iter().any(|c| matches!(c, Child::Node(_))))
                        {
                            pending.remove(&key);
                        }
                    }
                    stack.push((
                        child,
                        std::mem::take(&mut n.children).into_iter(),
                        pointer || n.cursor,
                    ));
                    continue;
                }
                None => {}
            }
            stack.pop();
            let Some(&(parent, _, in_pointer)) = stack.last() else {
                nodes[0].finish()?;
                break;
            };
            let node = &mut nodes[id];
            node.finish()?;
            let click = node.cursor && !in_pointer;
            if node.role == "img" && node.name.is_empty() && node.children.is_empty() && !click {
                continue;
            }
            if !node.contributors.is_empty() {
                if !identifying(&node.role)
                    && node.contributors.iter().all(|k| !pending.contains(k))
                {
                    node.name.clear();
                } else {
                    for k in &node.contributors {
                        pending.remove(k);
                    }
                }
            }
            let only = match node.children.as_slice() {
                [Child::Node(c)] => Some(*c),
                _ => None,
            };
            if node.role == "generic" && node.props.is_empty() && !node.hidden {
                if let Some(c) = only.filter(|&c| {
                    plain(&nodes[c]) && nodes[c].name.is_empty() && nodes[c].text().is_some()
                }) {
                    nodes[id].children = std::mem::take(&mut nodes[c].children);
                }
            }
            let n = &nodes[id];
            if plain(n) && !nodes[parent].name.is_empty() {
                let repeated = if n.name.is_empty() {
                    n.text()
                } else if n.children.is_empty() {
                    Some(n.name.as_str())
                } else {
                    None
                };
                if repeated == Some(nodes[parent].name.as_str()) {
                    if let Some(key) = number(n) {
                        pending.insert(key);
                    }
                    continue;
                }
            }
            if n.role == "generic" && n.name.is_empty() {
                if n.children.is_empty() && !click {
                    continue;
                }
                if let [Child::Node(c)] = n.children.as_slice() {
                    let c = *c;
                    if nodes[c].reference.is_some() {
                        nodes[parent].children.push(Child::Node(c));
                        continue;
                    }
                }
            }
            nodes[parent].children.push(Child::Node(id));
        }
        // Depth and cursor inheritance use the surviving tree. Both start
        // afresh in each child document.
        let mut visit = vec![(0usize, -1i64, false)];
        while let Some((id, depth, pointer)) = visit.pop() {
            limits.check()?;
            let node = &mut nodes[id];
            node.cursor &= !pointer;
            if seq != 0 {
                if let Some(r) = &mut node.reference {
                    r.insert_str(0, &format!("f{seq}"));
                }
            }
            for (key, href) in &mut node.props {
                if *key == "url" {
                    if let Some(base) = &base {
                        shorten(href, base);
                    }
                }
            }
            if node.role == "iframe" && node.reference.is_some() {
                self.frames.push((id, depth));
            }
            if depth > 0 && limit == Some(depth) && node.text().is_none() {
                node.children.clear();
            }
            for child in &node.children {
                if let Child::Node(c) = child {
                    visit.push((*c, depth + 1, pointer || node.cursor));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_and_identity() {
        for (wire, expected) in [
            (
                r#"[14,"about:blank",0],["heading","Go",4,2,10,1,17,2],["link","Go",10,2,15],"Go",0,0"#,
                "- heading [level=2] [ref=e1]:\n  - link \"Go\" [ref=e2] [cursor=pointer]",
            ),
            (
                r#"[14,"about:blank",1],["button","Go",10,1,17,2],["generic",10,2],["img",10,3],0,"Go",0,0"#,
                "- button \"Go\" [ref=f1e1]",
            ),
            (
                r#"[14,"about:blank",0],["generic",10,1,16],["generic",10,2],"X",0,0"#,
                "- generic [active] [ref=e1]: X",
            ),
            (
                r#"[14,"https://example.org/docs/",0],["link","Test",8,"https://example.org/docs/a:b",10,1],0"#,
                "- link \"Test\" [ref=e1]:\n  - /url: /docs/a:b",
            ),
        ] {
            let mut tree = Tree::read(&format!("[{wire}]")).unwrap();
            tree.distill(None, Limits::default()).unwrap();
            assert_eq!(tree.render(false, None), expected);
        }
    }
}
