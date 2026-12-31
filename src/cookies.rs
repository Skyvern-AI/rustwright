use crate::{RwError, RwResult};
use serde_json::{json, Value};

/// The largest `expires` value that Playwright accepts: the last second of the year 9999.
const MAX_COOKIE_EXPIRES_SECONDS: f64 = 253_402_300_799.0;

/// The local hosts of Playwright 1.65 (`isLocalHostname`): `localhost`, a name below it, an
/// address in 127.0.0.0/8, and `[::1]`. A secure cookie also goes to them over plain HTTP.
/// Playwright 1.59 knew only `localhost` and the names below it.
fn is_local_hostname(hostname: &str) -> bool {
    hostname == "localhost"
        || hostname.ends_with(".localhost")
        || hostname == "[::1]"
        || hostname
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
}

/// The domain match of RFC 6265, which is `domainMatches` of Playwright 1.65. A cookie domain
/// with no leading dot is a host-only cookie. Playwright 1.59 also matched such a cookie for
/// the hosts below its domain.
fn cookie_domain_matches(hostname: &str, cookie_domain: &str) -> bool {
    hostname == cookie_domain
        || cookie_domain.strip_prefix('.').is_some_and(|domain| {
            hostname
                .strip_suffix(domain)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
}

/// The path match of RFC 6265, which is `pathMatches` of Playwright 1.65: the cookie path is
/// the request path or a directory above it. Playwright 1.59 matched each path that starts
/// with the cookie path.
fn cookie_path_matches(request_path: &str, cookie_path: &str) -> bool {
    request_path
        .strip_prefix(cookie_path)
        .is_some_and(|rest| rest.is_empty() || cookie_path.ends_with('/') || rest.starts_with('/'))
}

/// Converts one cookie of `Storage.getCookies` to the cookie shape of the Playwright API.
pub(crate) fn playwright_cookie_from_cdp(cookie: &Value) -> Value {
    let mut copy = json!({
        "name": cookie["name"],
        "value": cookie["value"],
        "domain": cookie["domain"],
        "path": cookie["path"],
        "expires": cookie["expires"],
        "httpOnly": cookie["httpOnly"],
        "secure": cookie["secure"],
        // Chromium leaves `sameSite` out for a cookie that has no such attribute.
        "sameSite": cookie["sameSite"].as_str().unwrap_or("Lax"),
    });
    if let Some(site) = cookie["partitionKey"]["topLevelSite"].as_str() {
        copy["partitionKey"] = json!(site);
        if let Some(cross_site) = cookie["partitionKey"]["hasCrossSiteAncestor"].as_bool() {
            copy["_crHasCrossSiteAncestor"] = json!(cross_site);
        }
    }
    copy
}

pub(crate) fn cookie_for_clear(cookie: &Value) -> Value {
    let mut expired = playwright_cookie_from_cdp(cookie);
    expired["expires"] = json!(0);
    expired
}

/// Reports if a request to one of `urls` sends the cookie. With no URL, each cookie matches.
/// The rule is `filterCookies` of Playwright 1.65.
pub(crate) fn cookie_matches_urls(cookie: &Value, urls: &[url::Url]) -> bool {
    if urls.is_empty() {
        return true;
    }
    let domain = cookie["domain"].as_str().unwrap_or_default();
    let path = cookie["path"].as_str().unwrap_or_default();
    let secure = cookie["secure"].as_bool().unwrap_or(false);
    urls.iter().any(|url| {
        let hostname = url.host_str().unwrap_or_default();
        cookie_domain_matches(hostname, domain)
            && cookie_path_matches(url.path(), path)
            && !(secure && url.scheme() != "https" && !is_local_hostname(hostname))
    })
}

/// The name that the JavaScript `typeof` operator gives a JSON value. The messages of the
/// Playwright option checks use it.
fn json_typeof(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Null | Value::Array(_) | Value::Object(_)) => "object",
    }
}

/// Checks the cookies of `add_cookies` and converts them to the parameters of
/// `Storage.setCookies`.
pub(crate) fn cdp_cookie_params(cookies: &Value) -> RwResult<Vec<Value>> {
    let cookies = cookies.as_array().ok_or_else(|| {
        RwError::InvalidInput(format!(
            "cookies: expected array, got {}",
            json_typeof(Some(cookies))
        ))
    })?;
    cookies
        .iter()
        .enumerate()
        .map(|(index, cookie)| cdp_cookie_param(index, cookie))
        .collect()
}

fn cdp_cookie_param(index: usize, cookie: &Value) -> RwResult<Value> {
    cookie_param(index, cookie, false)
}

fn cookie_param(index: usize, cookie: &Value, imported: bool) -> RwResult<Value> {
    let label = if imported {
        "storageState.cookies"
    } else {
        "cookies"
    };
    let invalid = |message: &str| RwError::InvalidInput(message.to_string());
    let wrong_type = |name: &str, expected: &str, got: Option<&Value>| {
        RwError::InvalidInput(format!(
            "{label}[{index}].{name}: expected {expected}, got {}",
            json_typeof(got)
        ))
    };
    let Some(object) = cookie.as_object() else {
        return Err(RwError::InvalidInput(format!(
            "{label}[{index}]: expected object, got {}",
            json_typeof(Some(cookie))
        )));
    };
    // An absent field and a `null` field are the same, as `undefined` and `null` in JavaScript.
    let field = |name: &str| object.get(name).filter(|value| !value.is_null());
    let string_field = |name: &str| match field(name) {
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        None => Ok(None),
        other => Err(wrong_type(name, "string", other)),
    };
    let bool_field = |name: &str| match field(name) {
        Some(Value::Bool(value)) => Ok(Some(*value)),
        None => Ok(None),
        other => Err(wrong_type(name, "boolean", other)),
    };

    let name = string_field("name")?.ok_or_else(|| wrong_type("name", "string", None))?;
    let value = string_field("value")?.ok_or_else(|| wrong_type("value", "string", None))?;
    let url = if imported {
        None
    } else {
        string_field("url")?.filter(|url| !url.is_empty())
    };
    let scope = |key: &str| {
        let value = string_field(key)?;
        if imported && value.is_none() {
            return Err(wrong_type(key, "string", None));
        }
        Ok(value.filter(|s| !s.is_empty()))
    };
    let domain = scope("domain")?;
    let path = scope("path")?;
    let expires = match field("expires") {
        Some(Value::Number(number)) => number.as_f64(),
        None => None,
        other => return Err(wrong_type("expires", "number", other)),
    };
    let http_only = bool_field("httpOnly")?;
    let secure = bool_field("secure")?;
    let same_site = match field("sameSite") {
        Some(Value::String(s)) if matches!(s.as_str(), "Strict" | "Lax" | "None") => Some(s),
        None => None,
        Some(_) => {
            return Err(RwError::InvalidInput(format!(
                "{label}[{index}].sameSite: expected one of (Strict|Lax|None)"
            )))
        }
    };
    let partition_key = string_field("partitionKey")?.filter(|key| !key.is_empty());

    // The rules of `rewriteCookies` of Playwright 1.66, in its order.
    if url.is_none() && !(domain.is_some() && path.is_some()) {
        return Err(invalid("Cookie should have a url or a domain/path pair"));
    }
    if url.is_some() && domain.is_some() {
        return Err(invalid("Cookie should have either url or domain"));
    }
    if url.is_some() && path.is_some() {
        return Err(invalid("Cookie should have either url or path"));
    }
    if expires.is_some_and(|expires| {
        (expires < 0.0 && expires != -1.0) || expires > MAX_COOKIE_EXPIRES_SECONDS
    }) {
        return Err(invalid(
            "Cookie should have a valid expires, only -1 or a positive number for the unix timestamp in seconds is allowed",
        ));
    }

    let mut param = json!({ "name": name, "value": value });
    if let Some(url) = url {
        if url == "about:blank" {
            return Err(RwError::InvalidInput(format!(
                "Blank page can not have cookie \"{name}\""
            )));
        }
        if url.starts_with("data:") {
            return Err(RwError::InvalidInput(format!(
                "Data URL page can not have cookie \"{name}\""
            )));
        }
        let parsed = url::Url::parse(url).map_err(|_| {
            RwError::InvalidInput(format!("{label}[{index}].url: invalid URL \"{url}\""))
        })?;
        let directory = match parsed.path().rsplit_once('/') {
            Some((dir, _)) if !dir.is_empty() => dir,
            _ => "/",
        };
        param["url"] = json!(url);
        param["domain"] = json!(parsed.host_str().unwrap_or_default());
        param["path"] = json!(directory);
        param["secure"] = json!(parsed.scheme() == "https");
    } else {
        param["domain"] = json!(domain);
        param["path"] = json!(path);
        if let Some(secure) = secure {
            param["secure"] = json!(secure);
        }
    }
    if let Some(expires) = expires {
        param["expires"] = json!(expires);
    }
    if let Some(http_only) = http_only {
        param["httpOnly"] = json!(http_only);
    }
    if let Some(same_site) = same_site {
        param["sameSite"] = json!(same_site);
    }
    if let Some(partition_key) = partition_key {
        let has_cross_site_ancestor = bool_field("_crHasCrossSiteAncestor")?.unwrap_or(true);
        param["partitionKey"] = json!({
            "topLevelSite": partition_key,
            "hasCrossSiteAncestor": has_cross_site_ancestor,
        });
    }
    Ok(param)
}

pub(crate) fn parse_urls(urls: &[String]) -> RwResult<Vec<url::Url>> {
    urls.iter()
        .map(|url| {
            url::Url::parse(url)
                .map_err(|_| RwError::InvalidInput(format!("urls: invalid URL \"{url}\"")))
        })
        .collect::<RwResult<Vec<_>>>()
}

pub(crate) mod request {
    use super::*;
    use std::collections::HashMap;
    use std::time::SystemTime;
    use url::Url;

    fn now() -> f64 {
        SystemTime::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_millis() as f64
            / 1000.0
    }

    // RFC 6265 §5.1.1. A date token can have a non-numeric suffix.
    pub(crate) fn cookie_date(date: &str) -> Option<i64> {
        fn digits(s: &str) -> &str {
            &s[..s.bytes().take_while(u8::is_ascii_digit).count()]
        }
        fn clock(s: &str) -> Option<(i64, i64, i64)> {
            let (h, rest) = s.split_once(':')?;
            let (m, s) = rest.split_once(':').unwrap_or((rest, "0"));
            let s = digits(s);
            if [h, m, s].iter().any(|n| n.len() > 2 || digits(n) != *n) {
                return None;
            }
            Some((h.parse().ok()?, m.parse().ok()?, s.parse().ok()?))
        }
        // A signed offset follows the clock. Do not mistake a hyphen in an RFC 850 date for one.
        let mut offset = 0;
        let mut date = date;
        if let Some(index) = date.rfind(['+', '-']).filter(|i| date[..*i].contains(':')) {
            let zone = date[index + 1..].split_ascii_whitespace().next()?;
            let (hours, minutes) = match zone.split_once(':') {
                Some((h, m)) if m.len() == 2 => (h, m),
                None if zone.len() <= 2 => (zone, "0"),
                None if zone.is_ascii() && zone.len() <= 4 => zone.split_at(zone.len() - 2),
                _ => return None,
            };
            let hours = hours.parse::<i64>().ok()?;
            let minutes = minutes.parse::<i64>().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let sign = if date.as_bytes()[index] == b'-' {
                -1
            } else {
                1
            };
            offset = sign * (hours * 3600 + minutes * 60);
            date = &date[..index];
        }
        let months = [
            "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
        ];
        let (mut time, mut day, mut month, mut year) = (None, None, None, None);
        for word in
            date.split(|c| matches!(c, '\t' | ' '..='/' | ';'..='@' | '['..='`' | '{'..='~'))
        {
            if time.is_none() {
                time = clock(word);
                if time.is_some() {
                    continue;
                }
            }
            let n = digits(word);
            if day.is_none() && (1..=2).contains(&n.len()) {
                day = n.parse::<i64>().ok();
                continue;
            }
            if month.is_none() && !word.as_bytes().get(3).is_some_and(u8::is_ascii_digit) {
                month = word
                    .get(..3)
                    .and_then(|s| months.iter().position(|m| m.eq_ignore_ascii_case(s)));
                if month.is_some() {
                    continue;
                }
            }
            if year.is_none() && (2..=4).contains(&n.len()) {
                year = n.parse::<i64>().ok();
            }
        }
        let (h, m, s) = time?;
        let (d, month) = (day?, month?);
        // JavaScript accepts pre-1601 expiry dates and uses 1950 as its two-digit cutoff.
        let y = match year? {
            n @ 0..=49 => n + 2000,
            n @ 50..=99 => n + 1900,
            n => n,
        };
        timestamp(y, month, d, h, m, s).map(|time| time - offset)
    }

    pub(crate) fn timestamp(y: i64, month: usize, d: i64, h: i64, m: i64, s: i64) -> Option<i64> {
        let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let february = if leap { 29 } else { 28 };
        let lengths = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        if d == 0 || d > *lengths.get(month)? || h > 23 || m > 59 || s > 59 {
            return None;
        }
        let before = |y: i64| 365 * y + y / 4 - y / 100 + y / 400;
        let days = before(y - 1) - before(1969) + lengths[..month].iter().sum::<i64>() + d - 1;
        Some(days * 86400 + h * 3600 + m * 60 + s)
    }

    pub(super) fn parse_cookie(url: &Url, header: &str, now: f64) -> Option<Value> {
        let mut parts = header.split(';');
        let pair = parts.next()?.trim();
        let (name, value) = pair.split_once('=').unwrap_or(("", pair));
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() && value.is_empty() {
            return None;
        }
        let host = url.host_str()?;
        let mut domain = String::new();
        let mut path = "";
        let (mut secure, mut http_only, mut same_site) = (false, false, "Lax");
        let (mut expires, mut max_age) = (-1.0, None);
        for part in parts {
            let (key, raw) = part.split_once('=').unwrap_or((part, ""));
            let raw = raw.trim();
            match key.trim().to_ascii_lowercase().as_str() {
                "expires" => {
                    if let Some(seconds) = cookie_date(raw) {
                        expires = seconds.max(0) as f64;
                    }
                }
                "max-age" => {
                    let digits = raw.strip_prefix('-').unwrap_or(raw);
                    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                        let age = raw.parse::<f64>().ok()?;
                        max_age = Some(if age > 0.0 { now + age } else { 0.0 });
                    }
                }
                "domain" => domain = raw.to_lowercase(),
                "path" => path = raw,
                "secure" => secure = true,
                "httponly" => http_only = true,
                "samesite" => {
                    if let Some(site) = ["Lax", "None", "Strict"]
                        .into_iter()
                        .find(|s| s.eq_ignore_ascii_case(raw))
                    {
                        same_site = site;
                    }
                }
                _ => {}
            }
        }
        if domain.is_empty() {
            domain = host.into();
        } else if domain.contains('.') && !domain.starts_with('.') {
            domain.insert(0, '.');
        }
        if !cookie_domain_matches(host, &domain) {
            return None;
        }
        if !path.starts_with('/') {
            path = url
                .path()
                .rsplit_once('/')
                .map(|(dir, _)| dir)
                .filter(|dir| !dir.is_empty())
                .unwrap_or("/");
        }
        Some(json!({
            "name": name, "value": value, "domain": domain, "path": path,
            "expires": max_age.unwrap_or(expires).min(MAX_COOKIE_EXPIRES_SECONDS),
            "secure": secure, "httpOnly": http_only, "sameSite": same_site
        }))
    }

    pub(crate) fn response_cookies(url: &str, headers: &[String]) -> RwResult<Vec<Value>> {
        let url = Url::parse(url).map_err(|_| RwError::InvalidInput("Invalid URL".into()))?;
        let now = now();
        Ok(headers
            .iter()
            .filter_map(|h| parse_cookie(&url, h, now))
            .collect())
    }

    pub(crate) fn header<'a>(
        cookies: impl Iterator<Item = &'a Value>,
        url: &str,
    ) -> RwResult<Option<String>> {
        let urls = [Url::parse(url).map_err(|_| RwError::InvalidInput("Invalid URL".into()))?];
        let mut result: Option<String> = None;
        for c in cookies.filter(|c| cookie_matches_urls(c, &urls)) {
            if let Some(value) = &mut result {
                value.push_str("; ");
            }
            let value = result.get_or_insert_with(String::new);
            if let Some(name) = c["name"].as_str().filter(|s| !s.is_empty()) {
                value.push_str(name);
                value.push('=');
            }
            value.push_str(c["value"].as_str().unwrap_or_default());
        }
        Ok(result)
    }

    #[derive(Default)]
    pub(crate) struct CookieJar {
        names: Vec<String>,
        groups: HashMap<String, Vec<Value>>,
    }

    fn live(cookie: &Value, now: f64) -> bool {
        let expires = cookie["expires"].as_f64().unwrap_or(-1.0);
        expires == -1.0 || expires >= now
    }

    impl CookieJar {
        pub(crate) fn add_cookies(&mut self, cookies: &Value) -> RwResult<()> {
            self.add_params(cdp_cookie_params(cookies)?);
            Ok(())
        }

        #[cfg(feature = "python")]
        pub(crate) fn import(&mut self, cookies: &[Value]) -> RwResult<()> {
            let params = cookies
                .iter()
                .enumerate()
                .map(|(i, c)| cookie_param(i, c, true))
                .collect::<RwResult<_>>()?;
            self.add_params(params);
            Ok(())
        }

        fn add_params(&mut self, params: Vec<Value>) {
            for mut param in params {
                for (key, default) in [
                    ("secure", json!(false)),
                    ("httpOnly", json!(false)),
                    ("expires", json!(-1)),
                ] {
                    if param[key].is_null() {
                        param[key] = default;
                    }
                }
                self.insert(playwright_cookie_from_cdp(&param));
            }
        }

        pub(crate) fn insert(&mut self, cookie: Value) {
            let name = cookie["name"].as_str().unwrap_or_default();
            let group = self.groups.entry(name.to_owned()).or_insert_with(|| {
                self.names.push(name.to_owned());
                Vec::new()
            });
            let now = now();
            group.retain(|c| {
                live(c, now) && (c["domain"] != cookie["domain"] || c["path"] != cookie["path"])
            });
            if live(&cookie, now) {
                group.push(cookie);
            }
        }

        pub(crate) fn retain(&mut self, mut keep: impl FnMut(&Value) -> bool) {
            self.groups.retain(|_, group| {
                group.retain(&mut keep);
                !group.is_empty()
            });
            self.names.retain(|name| self.groups.contains_key(name));
        }

        pub(crate) fn iter(&mut self) -> impl Iterator<Item = &Value> {
            let now = now();
            self.retain(|c| live(c, now));
            let groups = &self.groups;
            self.names.iter().flat_map(move |name| &groups[name])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::request::*;
    use super::*;

    #[test]
    fn cookie_projection_returns_only_playwright_fields() {
        let mut raw = json!({
            "name": "sid", "value": "one", "domain": "example.test", "path": "/",
            "expires": -1, "httpOnly": true, "secure": true, "size": 6, "session": true
        });
        let mut expected = json!({
            "name": "sid", "value": "one", "domain": "example.test", "path": "/",
            "expires": -1, "httpOnly": true, "secure": true, "sameSite": "Lax"
        });
        assert_eq!(playwright_cookie_from_cdp(&raw), expected);
        raw["sameSite"] = json!("None");
        raw["partitionKey"] = json!({
            "topLevelSite": "https://example.test", "hasCrossSiteAncestor": false
        });
        expected["sameSite"] = json!("None");
        expected["partitionKey"] = json!("https://example.test");
        expected["_crHasCrossSiteAncestor"] = json!(false);
        assert_eq!(playwright_cookie_from_cdp(&raw), expected);
        let restored = cdp_cookie_param(0, &playwright_cookie_from_cdp(&raw)).unwrap();
        assert_eq!(restored["partitionKey"], raw["partitionKey"]);
        let expired = cdp_cookie_param(0, &cookie_for_clear(&raw)).unwrap();
        assert_eq!(expired["partitionKey"], raw["partitionKey"]);
    }

    /// The URL filter of `cookies(urls)` has the rules of `filterCookies` of Playwright 1.65.
    #[test]
    fn cookie_url_filter_has_the_rules_of_playwright() {
        let cookie = |domain: &str, path: &str, secure: bool| json!({ "domain": domain, "path": path, "secure": secure });
        // With no URL, each cookie matches.
        assert!(cookie_matches_urls(
            &cookie("example.test", "/app", true),
            &[]
        ));
        for (domain, path, secure, url, expected) in [
            // A domain with no leading dot is a host-only cookie.
            ("example.test", "/", false, "http://example.test/", true),
            (
                "example.test",
                "/",
                false,
                "http://sub.example.test/",
                false,
            ),
            (
                ".example.test",
                "/",
                false,
                "http://sub.example.test/",
                true,
            ),
            (".example.test", "/", false, "http://example.test/", true),
            (
                ".example.test",
                "/",
                false,
                "http://badexample.test/",
                false,
            ),
            // A cookie path matches whole path segments.
            (
                "example.test",
                "/app",
                false,
                "http://example.test/app",
                true,
            ),
            (
                "example.test",
                "/app",
                false,
                "http://example.test/app/page",
                true,
            ),
            (
                "example.test",
                "/app",
                false,
                "http://example.test/apple",
                false,
            ),
            (
                "example.test",
                "/app/",
                false,
                "http://example.test/app/page",
                true,
            ),
            (
                "example.test",
                "/app/",
                false,
                "http://example.test/app",
                false,
            ),
            // A secure cookie needs HTTPS, except on a local host.
            ("example.test", "/", true, "http://example.test/", false),
            ("example.test", "/", true, "https://example.test/", true),
            ("localhost", "/", true, "http://localhost:8080/", true),
            ("127.0.0.1", "/", true, "http://127.0.0.1:8080/", true),
            ("[::1]", "/", true, "http://[::1]:8080/", true),
        ] {
            let urls = [url::Url::parse(url).unwrap()];
            assert_eq!(
                cookie_matches_urls(&cookie(domain, path, secure), &urls),
                expected,
                "cookie {domain} {path} secure={secure} for {url}"
            );
        }
        // One matching URL of the list is enough.
        let urls =
            ["http://other.test/", "http://example.test/"].map(|url| url::Url::parse(url).unwrap());
        assert!(cookie_matches_urls(
            &cookie("example.test", "/", false),
            &urls
        ));
    }

    /// `add_cookies` converts a cookie as `rewriteCookies` of Playwright 1.66 does, with the
    /// same messages.
    #[test]
    fn add_cookies_converts_a_cookie_as_playwright_does() {
        let from_url = cdp_cookie_param(
            0,
            &json!({ "name": "session", "value": "one", "url": "https://example.test/app/index.html" }),
        )
        .unwrap();
        assert_eq!(from_url["domain"], "example.test");
        assert_eq!(from_url["path"], "/app");
        assert_eq!(from_url["secure"], true);
        let top = cdp_cookie_param(
            0,
            &json!({ "name": "a", "value": "b", "url": "http://example.test" }),
        )
        .unwrap();
        assert_eq!(top["path"], "/");
        assert_eq!(top["secure"], false);
        let pair = cdp_cookie_param(
            0,
            &json!({ "name": "a", "value": "b", "domain": ".example.test", "path": "/app", "expires": -1 }),
        )
        .unwrap();
        assert_eq!(pair["domain"], ".example.test");
        assert_eq!(pair["path"], "/app");
        assert!(pair.get("secure").is_none() && pair.get("url").is_none());

        for (cookie, message) in [
            (
                json!({ "name": "a", "value": "b" }),
                "Cookie should have a url or a domain/path pair",
            ),
            (
                json!({ "name": "a", "value": "b", "url": "http://example.test", "domain": "example.test" }),
                "Cookie should have either url or domain",
            ),
            (
                json!({ "name": "a", "value": "b", "url": "http://example.test", "path": "/" }),
                "Cookie should have either url or path",
            ),
            (
                json!({ "name": "a", "value": "b", "domain": "example.test", "path": "/", "expires": -2 }),
                "Cookie should have a valid expires",
            ),
            (
                json!({ "name": "a", "value": "b", "url": "about:blank" }),
                "Blank page can not have cookie \"a\"",
            ),
            (
                json!({ "name": "a", "value": 1, "url": "http://example.test" }),
                "cookies[0].value: expected string, got number",
            ),
        ] {
            let error = cdp_cookie_param(0, &cookie).unwrap_err();
            assert!(error.to_string().contains(message), "{cookie}: {error}");
        }
    }

    #[test]
    fn dates() {
        for (input, expected) in [
            ("Sun, 06 Nov 1994 08:49:37 GMT", Some(784111777)),
            ("Sunday, 06-Nov-94 08:49:37 GMT", Some(784111777)),
            ("Sun Nov  6 08:49:37 1994", Some(784111777)),
            ("01 Jan 70 0:0:0", Some(0)),
            ("29 Feb 2000 00:00:00", Some(951782400)),
            ("31 Dec 9999 23:59:59 GMT", Some(253402300799)),
            ("29 Feb 2100 00:00:00", None),
            ("01 Jan 2020 24:00:00", None),
            ("01 Jan 1600 00:00:00", Some(-11676096000)),
            ("01 Jan 69 00:00:00", Some(-31536000)),
            ("01 Jan 50 00:00:00", Some(-631152000)),
            ("01 Jan 49 00:00:00", Some(2493072000)),
            ("01 Jan 2000", None),
        ] {
            assert_eq!(cookie_date(input), expected, "{input}");
        }
    }

    #[test]
    fn set_cookie() {
        let url = url::Url::parse("https://a.example.org/app/page").unwrap();
        for (raw, key, expected) in [
            (
                "a=v; max-age=60; expires=01 Jan 1970 00:00:00",
                "expires",
                json!(65.0),
            ),
            (
                "a=v; expires=01 Jan 2100 00:00:00; max-age=-1",
                "expires",
                json!(0.0),
            ),
            ("a=v; Max-Age=60abc", "expires", json!(-1.0)),
            (
                "a=v; Max-Age=99999999999999999999",
                "expires",
                json!(MAX_COOKIE_EXPIRES_SECONDS),
            ),
            ("a=v; Domain=EXAMPLE.org", "domain", json!(".example.org")),
            ("a=v; Path=bad", "path", json!("/app")),
            ("a=v; Path=/a=b", "path", json!("/a=b")),
            ("a = value == value=", "value", json!("value == value=")),
            ("a=; SameSite=bad", "sameSite", json!("Lax")),
            ("token; HttpOnly", "name", json!("")),
            ("token; HttpOnly", "httpOnly", json!(true)),
        ] {
            assert_eq!(
                parse_cookie(&url, raw, 5.0).unwrap()[key],
                expected,
                "{raw}"
            );
        }
        for raw in ["=", "; Secure", "a=v; Domain=other.org"] {
            assert!(parse_cookie(&url, raw, 5.0).is_none());
        }
    }

    #[test]
    fn jar_order_and_expiry() {
        let mut jar = CookieJar::default();
        let url = "https://example.org/app/";
        jar.add_cookies(&json!([{"name":"a","value":"1","url":url}]))
            .unwrap();
        for raw in ["b=2", "a=3; path=/", "a=4", "token", "c=5; Max-Age=0"] {
            for cookie in response_cookies(url, &[raw.into()]).unwrap() {
                jar.insert(cookie);
            }
        }
        assert_eq!(
            header(jar.iter(), url).unwrap().as_deref(),
            Some("a=3; a=4; b=2; token")
        );
        jar.retain(|c| c["name"] != "a");
        assert_eq!(
            header(jar.iter(), url).unwrap().as_deref(),
            Some("b=2; token")
        );
        assert_eq!(header(jar.iter(), "https://other.test").unwrap(), None);
    }
}
