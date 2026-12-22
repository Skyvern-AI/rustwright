use reqwest::Url;

#[derive(Debug, thiserror::Error)]
#[error("Invalid glob pattern {pattern}: {reason}")]
pub(crate) struct UrlGlobError {
    pattern: String,
    reason: &'static str,
}

fn parse_url(masked: &str, base_url: Option<&str>, web_socket: bool) -> Option<Url> {
    let Some(base) = base_url.filter(|base| !base.is_empty()) else {
        return Url::parse(masked).ok();
    };
    let mut base = Url::parse(base).ok()?;
    if web_socket {
        match base.scheme() {
            "http" => base.set_scheme("ws").ok()?,
            "https" => base.set_scheme("wss").ok()?,
            _ => {}
        }
    }
    base.join(masked).ok()
}

fn resolve(pattern: &str, base_url: Option<&str>, web_socket: bool) -> String {
    if pattern.is_empty() || pattern.starts_with('*') {
        return pattern.to_owned();
    }
    let pattern = pattern.replace(r"\\?", "?");
    if ["about:", "data:", "chrome:", "edge:", "file:"]
        .iter()
        .any(|&scheme| pattern.starts_with(scheme))
    {
        return pattern;
    }

    // Use tokens that survive host normalization and cannot replace literal text.
    let input = format!("{} {pattern}", base_url.unwrap_or_default()).to_ascii_lowercase();
    let mut marker = String::from("rwglob");
    while input.contains(&marker) {
        marker.push('x');
    }
    let mut parts = Vec::new();
    let mut protect = |part: &str| {
        let token = format!("{marker}{}x", parts.len());
        parts.push((token.clone(), part.to_owned()));
        token
    };
    let mut scheme = None;
    let mut masked = String::new();
    for (i, part) in pattern.split('/').enumerate() {
        if i != 0 {
            masked.push('/');
        }
        if i == 0 && part.ends_with(':') && part.contains(['*', '{']) {
            scheme = Some(part);
            masked.push_str("http:");
        } else if let Some((path, query)) = part.split_once('?') {
            if !path.is_empty() {
                masked.push_str(&protect(path));
            }
            masked.push('?');
            masked.push_str(&protect(query));
        } else if part.contains(['*', '{', '}', '\\']) {
            masked.push_str(&protect(part));
        } else {
            masked.push_str(part);
        }
    }

    let Some(url) = parse_url(&masked, base_url, web_socket) else {
        return pattern;
    };
    let text = url.as_str();
    let path_end = text.find(['?', '#']).unwrap_or(text.len());
    let origin = &text[..path_end - url.path().len()];
    let mut resolved = text.to_owned();
    if let Some(scheme) = scheme {
        resolved.replace_range(.."http:".len(), &scheme.to_lowercase());
    }
    for (token, part) in parts {
        let part = if origin.contains(&token) {
            part.to_lowercase()
        } else {
            part
        };
        resolved = resolved.replace(&token, &part);
    }
    resolved
}

#[derive(Clone, Copy)]
enum Op {
    Char(char),
    Any,
    Star { deep: bool },
    Split(usize),
    Jump(usize),
    End,
}

/// A compiled URL pattern with Playwright's glob rules.
pub(crate) struct UrlGlob {
    code: Vec<Op>,
    prefix: String,
    suffix: String,
}

impl UrlGlob {
    /// Resolves `pattern` against `base_url` and compiles it.
    /// `web_socket` makes an http(s) base URL count as ws(s).
    pub(crate) fn new(
        pattern: &str,
        base_url: Option<&str>,
        web_socket: bool,
    ) -> Result<Self, UrlGlobError> {
        let invalid = |reason: &'static str| UrlGlobError {
            pattern: serde_json::to_string(pattern).unwrap(),
            reason,
        };
        let resolved = resolve(pattern, base_url, web_socket);
        let glob: &str = if resolved.is_empty() { "**" } else { &resolved };
        let mut code = Vec::new();
        let mut prefix = None;
        let mut literal = String::new();
        let mut group = None;
        let mut exits = Vec::new();
        let mut chars = glob.char_indices().peekable();
        while let Some((offset, ch)) = chars.next() {
            match ch {
                '*' => {
                    let mut deep = false;
                    while chars.next_if(|&(_, c)| c == '*').is_some() {
                        deep = true;
                    }
                    if deep
                        && glob[..offset].ends_with('/')
                        && chars.peek().is_some_and(|&(_, c)| c == '/')
                    {
                        // Skip the whole run or consume at least one character before the slash.
                        chars.next();
                        code.push(Op::Split(code.len() + 4));
                        code.push(Op::Any);
                        code.push(Op::Star { deep });
                        code.push(Op::Char('/'));
                    } else {
                        code.push(Op::Star { deep });
                    }
                }
                '{' => {
                    if group.is_some() {
                        return Err(invalid("nested '{' is not supported"));
                    }
                    group = Some(code.len());
                    code.push(Op::Jump(code.len() + 1));
                }
                ',' if group.is_some() => {
                    // Each comma adds another branch and an exit from the preceding one.
                    exits.push(code.len());
                    code.push(Op::Jump(0));
                    let previous = group.replace(code.len()).unwrap();
                    code[previous] = Op::Split(code.len());
                    code.push(Op::Jump(code.len() + 1));
                }
                '}' => {
                    if group.take().is_none() {
                        return Err(invalid("unmatched '}'"));
                    }
                    for exit in exits.drain(..) {
                        code[exit] = Op::Jump(code.len());
                    }
                }
                _ => {
                    let c = if ch == '\\' {
                        chars.next().map_or('\\', |(_, c)| c)
                    } else {
                        ch
                    };
                    if c.is_ascii() && !matches!(c, ' ' | '"' | '<' | '>') {
                        literal.push(c);
                        code.push(Op::Char(c));
                        continue;
                    }
                    // A URL can contain the character or its percent-encoded UTF-8 bytes.
                    code.push(Op::Split(code.len() + 3));
                    code.push(Op::Char(c));
                    code.push(Op::Jump(code.len() + 1 + 3 * c.len_utf8()));
                    for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                        code.extend(format!("%{byte:02X}").chars().map(Op::Char));
                    }
                }
            }
            prefix.get_or_insert_with(|| std::mem::take(&mut literal));
            literal.clear();
        }
        if group.is_some() {
            return Err(invalid("unmatched '{'"));
        }
        if prefix.is_none() {
            code = Vec::new();
        } else {
            code.push(Op::End);
        }
        Ok(Self {
            code,
            prefix: prefix.unwrap_or_default(),
            suffix: literal,
        })
    }

    /// Tells whether the whole `url` matches.
    pub(crate) fn is_match(&self, url: &str) -> bool {
        if self.code.is_empty() {
            return url == self.suffix;
        }
        if !url.starts_with(&self.prefix) || !url.ends_with(&self.suffix) {
            return false;
        }

        // Visit each instruction at most once per input position, even for empty alternatives.
        let mut seen = vec![usize::MAX; self.code.len()];
        let mut pending = vec![0];
        let mut next = Vec::new();
        for (pos, ch) in url.chars().map(Some).chain([None]).enumerate() {
            while let Some(pc) = pending.pop() {
                if seen[pc] == pos {
                    continue;
                }
                seen[pc] = pos;
                match self.code[pc] {
                    Op::Char(c) if ch == Some(c) => next.push(pc + 1),
                    Op::Any if ch.is_some() => next.push(pc + 1),
                    Op::Star { deep } => {
                        pending.push(pc + 1);
                        if deep || ch != Some('/') {
                            next.push(pc);
                        }
                    }
                    Op::Split(other) => {
                        pending.push(pc + 1);
                        pending.push(other);
                    }
                    Op::Jump(target) => pending.push(target),
                    Op::End if ch.is_none() => return true,
                    _ => {}
                }
            }
            if next.is_empty() {
                return false;
            }
            std::mem::swap(&mut pending, &mut next);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::UrlGlob;

    #[test]
    fn matches_url_patterns() {
        let cases = [
            ("", "**/*.{png,jpg,jpeg}", "https://example.com/a.png", true),
            (
                "",
                "**/*.{png,jpg,jpeg}",
                "https://example.com/img/b.jpeg",
                true,
            ),
            (
                "",
                "**/*.{png,jpg,jpeg}",
                "https://example.com/c.gif",
                false,
            ),
            (
                "",
                "**/{api,rest}/users",
                "https://example.com/rest/users",
                true,
            ),
            (
                "",
                "https://example.com/{a,b}/c",
                "https://example.com/b/c",
                true,
            ),
            (
                "",
                "{http,https}://example.com/",
                "https://example.com/",
                true,
            ),
            (
                "",
                "https://example.com/*.js",
                "https://example.com/file.js",
                true,
            ),
            (
                "",
                "https://example.com/*.js",
                "https://example.com/path/file.js",
                false,
            ),
            ("", "**/*.js", "https://example.com/path/file.js", true),
            ("", "**/api/*", "https://example.com/api/users/7", false),
            ("", "**/api/**", "https://example.com/api/users/7", true),
            ("", "*", "https://example.com/", false),
            ("", "**", "https://example.com/a/b?c=d", true),
            ("", "**/", "https://example.com/", true),
            ("", "**/*", "https://example.com/a/b?c=d", true),
            ("", "*.example.com/**", "https://www.example.com/x", false),
            (
                "",
                "https://example.com/?page=1",
                "https://example.com/?page=1",
                true,
            ),
            (
                "",
                "https://example.com/?page=1",
                "https://example.com/apage=1",
                false,
            ),
            ("", "**/q?x=1", "https://example.com/q?x=1", true),
            ("", "**/q?x=1", "https://example.com/qax=1", false),
            ("", "**/q[1].js", "https://example.com/q[1].js", true),
            ("", "**/q[12].js", "https://example.com/q1.js", false),
            ("", "https://example.com", "https://example.com/", true),
            ("", "https://example.com/", "https://example.com/", true),
            ("", "HTTPS://EXAMPLE.com/A", "https://example.com/A", true),
            (
                "",
                "https://example.com:443/x",
                "https://example.com/x",
                true,
            ),
            ("", "http*://example.com/x", "https://example.com/x", true),
            (
                "",
                "https://example.com/a/../b",
                "https://example.com/b",
                true,
            ),
            (
                "",
                "https://example.com/a b",
                "https://example.com/a%20b",
                true,
            ),
            ("", "**/a b", "https://example.com/a%20b", true),
            ("", "**/café", "https://example.com/caf%C3%A9", true),
            (
                "",
                "https://münchen.de/x",
                "https://xn--mnchen-3ya.de/x",
                true,
            ),
            ("", "", "https://example.com/x", true),
            ("", "about:blank", "about:blank", true),
            ("", "**/a\\*b", "https://example.com/a*b", true),
            ("", "**/a\\*b", "https://example.com/axb", false),
            ("", "**/a\\{1\\}", "https://example.com/a{1}", true),
            (
                "https://base.com/app/",
                "x.html",
                "https://base.com/app/x.html",
                true,
            ),
            (
                "https://base.com/app/",
                "/x.html",
                "https://base.com/x.html",
                true,
            ),
            (
                "https://base.com/app",
                "./x.html",
                "https://base.com/x.html",
                true,
            ),
            (
                "https://base.com/app/",
                "*.html",
                "https://base.com/app/x.html",
                false,
            ),
            (
                "https://base.com/app/",
                "**/x.html",
                "https://base.com/app/x.html",
                true,
            ),
            (
                "https://base.com/app/",
                "x*.html",
                "https://base.com/app/x12.html",
                true,
            ),
            (
                "https://base.com/app/",
                "{a,b}.html",
                "https://base.com/app/b.html",
                true,
            ),
            (
                "https://base.com/app/",
                "?q=1",
                "https://base.com/app/?q=1",
                true,
            ),
            (
                "https://example.com/app/index.html?old=1",
                "?q=1",
                "https://example.com/app/index.html?q=1",
                true,
            ),
            (
                "https://example.com/app/index.html?old=1",
                "?q=1",
                "https://example.com/app/?q=1",
                false,
            ),
            ("https://base.com", "", "https://other.com/", true),
            ("", "**/a/**/b", "https://example.com/a/b", true),
            ("", "**/a/**/b", "https://example.com/a//b", false),
            ("", "**/a/**/b", "https://example.com/a//x/b", true),
            ("", "**/a/**/b", "https://example.com/a/x/y/b", true),
            ("", "**/a/**/b", "https://example.com/a/b/c", false),
            ("", "a**b", "a/x/b", true),
            (
                "",
                "https://example.com/**/*.css",
                "https://example.com/x.css",
                true,
            ),
            (
                "",
                "https://example.com/**/*.css",
                "https://example.com/x/y/z.css",
                true,
            ),
            ("", "**/file", "file", false),
            ("", "**/a/**/b", "/a/xxb", false),
            ("", "**/{a*,b**,c\\,d}", "/c,d", true),
            ("", "**/{a*,b**,c\\,d}", "/a/z", false),
            ("", "**/{a*,b**,c\\,d}", "/b/a", true),
            ("", "**/a\\", "/a\\", true),
            ("", "**/café", "/café", true),
            ("", "**/café", "/caf%c3%a9", false),
            ("", "**/\"<>", "/%22%3C%3E", true),
            (
                "",
                "https://*.EXAMPLE.com/F*",
                "https://a.example.com/Foo",
                true,
            ),
            (
                "",
                "https://example.com/a\\\\?b",
                "https://example.com/a?b",
                true,
            ),
            (
                "https://base.com/app/",
                "x*?q=ABC",
                "https://base.com/app/x1?q=ABC",
                true,
            ),
            (
                "https://base.com/",
                "data:text/plain,Hi",
                "data:text/plain,Hi",
                true,
            ),
        ];
        let sockets = [
            (
                "https://base.com/",
                "ws.example.com/x",
                "wss://base.com/ws.example.com/x",
                true,
            ),
            ("https://base.com/", "/ws", "wss://base.com/ws", true),
            ("http://base.com/", "/ws", "ws://base.com/ws", true),
            (
                "https://base.com/",
                "wss://other.com/*",
                "wss://other.com/a",
                true,
            ),
        ];
        for (web_socket, table) in [(false, &cases[..]), (true, &sockets[..])] {
            for &(base, pattern, url, expected) in table {
                let base_url = (!base.is_empty()).then_some(base);
                let glob = UrlGlob::new(pattern, base_url, web_socket).unwrap();
                assert_eq!(glob.is_match(url), expected, "{base:?} {pattern:?} {url:?}");
            }
        }
    }

    #[test]
    fn reports_invalid_patterns() {
        for (pattern, expected) in [
            ("**/{a", r#"Invalid glob pattern "**/{a": unmatched '{'"#),
            ("**/a}", r#"Invalid glob pattern "**/a}": unmatched '}'"#),
            (
                "**/{a,{b,c}}",
                r#"Invalid glob pattern "**/{a,{b,c}}": nested '{' is not supported"#,
            ),
        ] {
            let error = UrlGlob::new(pattern, None, false).err().unwrap();
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn empty_alternatives_do_not_backtrack() {
        let pattern = "{,}".repeat(30) + "x";
        let glob = UrlGlob::new(&pattern, None, false).unwrap();
        assert!(!glob.is_match(&"x".repeat(100_000)));
    }
}
