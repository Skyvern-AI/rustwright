use serde_json::{json, Value};
use std::time::SystemTime;

pub(super) fn now() -> i64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_millis() as i64
}

// Count complete Gregorian years from the epoch, then the days in this year.
pub(super) fn iso(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let before = |y: i64| 365 * y + y / 4 - y / 100 + y / 400;
    let mut year = 1970 + (days * 400).div_euclid(146097);
    let ordinal = days + before(1969);
    year += i64::from(ordinal >= before(year)) - i64::from(ordinal < before(year - 1));
    let mut day = ordinal - before(year - 1);
    let feb = before(year) - before(year - 1) - 337;
    let mut month = 1;
    for n in [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30] {
        if day < n {
            break;
        }
        month += 1;
        day -= n;
    }
    let t = ms.rem_euclid(86400000);
    format!(
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        day + 1,
        t / 3600000,
        t / 60000 % 60,
        t / 1000 % 60,
        t % 1000
    )
}

fn expires_ms(date: &str) -> Option<i64> {
    // In HTTP dates the weekday and month precede the clock. The cookie store
    // ignores unknown zones, but the JavaScript date used for HAR rejects them.
    let (_, clock) = date.split_once(':')?;
    let mut words = clock
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| !word.is_empty());
    let zone = words.next().unwrap_or_default().to_ascii_uppercase();
    let hours_west = match zone.as_str() {
        "" | "GMT" | "UTC" | "UT" | "Z" => 0,
        "EDT" => 4,
        "EST" | "CDT" => 5,
        "CST" | "MDT" => 6,
        "MST" | "PDT" => 7,
        "PST" => 8,
        _ => return None,
    };
    if words.next().is_some() {
        return None;
    }
    let seconds = crate::cookies::request::cookie_date(date)?;
    Some((seconds + hours_west * 3600) * 1000)
}

fn cookie(field: &str) -> Value {
    let mut parts = field.split(';');
    let pair = parts.next().unwrap().trim();
    let (name, value) = pair.split_once('=').unwrap_or(("", pair));
    let mut c = json!({"name":name.trim(), "value":value.trim()});
    for attr in parts {
        let (key, value) = attr.split_once('=').unwrap_or((attr, ""));
        let v = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "domain" => c["domain"] = json!(v),
            "path" => c["path"] = json!(v),
            "secure" => c["secure"] = json!(true),
            "httponly" => c["httpOnly"] = json!(true),
            "samesite" => c["sameSite"] = json!(v),
            "expires" | "max-age" => {
                let time = if key.trim().eq_ignore_ascii_case("expires") {
                    expires_ms(v)
                } else {
                    v.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .map(|n| (now() as f64 + n * 1000.0) as i64)
                };
                if let Some(ms) = time.filter(|ms| (-62135596800000..253402300800000).contains(ms))
                {
                    c["expires"] = json!(iso(ms));
                }
            }
            _ => {}
        }
    }
    c
}

pub(super) fn fill(target: &mut Value, fields: &[(String, String)], response: bool, full: bool) {
    let mut cookies = vec![];
    let mut headers = vec![];
    for (name, value) in fields {
        headers.push(json!({"name":name,"value":value}));
        if full && response && name.eq_ignore_ascii_case("set-cookie") {
            cookies.push(cookie(value));
        } else if full && !response && name.eq_ignore_ascii_case("cookie") {
            cookies.extend(value.split(';').map(cookie));
        }
    }
    target["headers"] = Value::Array(headers);
    target["cookies"] = Value::Array(cookies);
}

pub(super) fn mime<'a>(fields: &'a [(String, String)], default: &'a str) -> &'a str {
    fields
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map_or(default, |(_, v)| v)
}

#[test]
fn cookie_fields() {
    for (raw, expected) in [
        (
            "a=b=c; httponly; SAMEsite=Lax; secure",
            json!({"name":"a","value":"b=c","httpOnly":true,"sameSite":"Lax","secure":true}),
        ),
        ("token; expires=invalid", json!({"name":"","value":"token"})),
        (
            "name=value;expires=Sat Sep 14 01:02:27 CET 2024",
            json!({"name":"name","value":"value"}),
        ),
        (
            "a=\"x,y\"; Expires=Tue, 29 Feb 2000 00:00:01 GMT",
            json!({"name":"a","value":"\"x,y\"","expires":"2000-02-29T00:00:01.000Z"}),
        ),
    ] {
        assert_eq!(cookie(raw), expected);
    }
    for date in [
        "Sunday, 06-Nov-94 08:49:37 GMT",
        "Sun Nov  6 08:49:37 1994",
        "06 Nov 1994 00:49:37 pst",
        "06 Nov 1994 10:49:37 +0200",
    ] {
        assert_eq!(expires_ms(date), Some(784111777000), "{date}");
    }
    let mut raw = json!({});
    fill(
        &mut raw,
        &[("Cookie".into(), "first=a=b; second=c,d".into())],
        false,
        true,
    );
    assert_eq!(
        raw["cookies"],
        json!([{"name":"first","value":"a=b"},{"name":"second","value":"c,d"}])
    );
    assert_eq!(iso(-1), "1969-12-31T23:59:59.999Z");
}
