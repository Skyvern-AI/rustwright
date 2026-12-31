use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[cfg_attr(feature = "python", pyo3::pyclass(name = "_HarReplay", frozen))]
pub(crate) struct Replay(HashMap<String, Vec<Value>>);

type Headers = [(String, String)];

fn fields(message: &Value) -> Vec<(String, String)> {
    message["headers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| {
            Some((
                h["name"].as_str()?.to_ascii_lowercase(),
                h["value"].as_str()?.to_string(),
            ))
        })
        .collect()
}

fn boundary(headers: &Headers) -> Option<&str> {
    let mut parts = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))?
        .1
        .split(';');
    if !parts
        .next()?
        .trim()
        .eq_ignore_ascii_case("multipart/form-data")
    {
        return None;
    }
    parts.find_map(|part| {
        let (name, value) = part.split_once('=')?;
        let value = value.trim().trim_matches('"');
        (name.trim().eq_ignore_ascii_case("boundary") && !value.is_empty()).then_some(value)
    })
}

fn same_post(a: &[u8], ah: &Headers, b: &[u8], bh: &Headers) -> bool {
    if a == b {
        return true;
    }
    let (Some(x), Some(y)) = (boundary(ah), boundary(bh)) else {
        return false;
    };
    String::from_utf8_lossy(a).replace(x, "") == String::from_utf8_lossy(b).replace(y, "")
}

impl Replay {
    fn parse(mut document: Value) -> Option<Self> {
        let mut index = HashMap::<String, Vec<Value>>::new();
        let log = document.get_mut("log")?.as_object_mut()?;
        if !log.contains_key("entries") {
            return Some(Self(index));
        }
        for entry in log.get_mut("entries")?.as_array_mut()?.drain(..) {
            let url = entry["request"]["url"].as_str()?.to_owned();
            entry["response"].as_object()?;
            index.entry(url).or_default().push(entry);
        }
        Some(Self(index))
    }

    fn find<E>(
        &self,
        mut url: String,
        mut method: String,
        headers: &Headers,
        post: Option<&[u8]>,
        read: impl Fn(&Value) -> Result<Vec<u8>, E>,
    ) -> Result<Option<&Value>, E> {
        let mut visited = HashSet::new();
        let keys: HashSet<_> = headers
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect();
        while visited.insert((url.clone(), method.clone())) {
            let mut best = None;
            for candidate in self.0.get(&url).into_iter().flatten() {
                let req = &candidate["request"];
                if req["method"].as_str().unwrap_or("GET") != method {
                    continue;
                }
                let fields = fields(req);
                if let (Some(body), Some(data)) =
                    (post, req.get("postData").filter(|v| v.is_object()))
                {
                    if method == "POST" && !same_post(body, headers, &read(data)?, &fields) {
                        continue;
                    }
                }
                let score = fields.iter().filter(|h| keys.contains(*h)).count();
                if best.is_none_or(|(n, _)| score > n) {
                    best = Some((score, candidate));
                }
            }
            let Some((_, entry)) = best else {
                return Ok(None);
            };
            let response = &entry["response"];
            let code = response["status"].as_i64().unwrap_or(200);
            if matches!(code, 301 | 302 | 303 | 307 | 308) {
                if let Some((_, location)) =
                    fields(response).into_iter().find(|(k, _)| k == "location")
                {
                    let Ok(next) = reqwest::Url::parse(&url).and_then(|base| base.join(&location))
                    else {
                        return Ok(None);
                    };
                    url = next.into();
                    if matches!(code, 301 | 302) && method == "POST"
                        || code == 303 && !matches!(method.as_str(), "GET" | "HEAD")
                    {
                        method = "GET".into();
                    }
                    continue;
                }
            }
            return Ok(Some(entry));
        }
        Ok(None)
    }
}

#[cfg(feature = "python")]
use pyo3::{exceptions::PyValueError, prelude::*};

#[cfg(feature = "python")]
#[pymethods]
impl Replay {
    #[new]
    fn new(text: &str) -> PyResult<Self> {
        let value = serde_json::from_str(text)
            .map_err(|e| PyValueError::new_err(format!("invalid HAR file: {e}")))?;
        Self::parse(value).ok_or_else(|| PyValueError::new_err("Invalid HAR log.entries"))
    }

    #[pyo3(signature = (url, method, headers, post, read))]
    fn lookup(
        &self,
        url: String,
        method: String,
        headers: Vec<(String, String)>,
        post: Option<&[u8]>,
        read: &Bound<'_, PyAny>,
    ) -> PyResult<Option<(String, String)>> {
        let load =
            |data: &Value| -> PyResult<Vec<u8>> { read.call1((data.to_string(),))?.extract() };
        Ok(self.find(url, method, &headers, post, load)?.map(|e| {
            let target = e["request"]["url"].as_str().unwrap_or_default();
            (target.to_string(), e["response"].to_string())
        }))
    }
}

#[test]
fn choose_in_order() {
    use serde_json::json;
    let mut entries = vec![];
    for (body, header, status) in [("a", "one", 201), ("b", "two", 202), ("a", "two", 203)] {
        entries.push(json!({"request":{"url":"https://example.test/x","method":"POST","postData":{"text":body},"headers":[{"name":"X-ID","value":header}]},"response":{"status":status}}));
    }
    entries.push(json!({"request":{"url":"https://example.test/start","method":"POST"},"response":{"status":307,"headers":[{"name":"Location","value":"x"}]}}));
    let replay = Replay::parse(json!({"log":{"entries":entries}})).unwrap();
    for (body, header, expected) in [
        ("a", "other", Some(201)),
        ("a", "two", Some(203)),
        ("b", "one", Some(202)),
        ("c", "two", None),
    ] {
        let entry = replay
            .find(
                "https://example.test/start".into(),
                "POST".into(),
                &[("x-id".into(), header.into())],
                Some(body.as_bytes()),
                |v| Ok::<_, ()>(v["text"].as_str().unwrap().as_bytes().to_vec()),
            )
            .unwrap();
        assert_eq!(
            entry.and_then(|e| e["response"]["status"].as_i64()),
            expected
        );
    }
    let headers = |s: &str| -> Vec<(String, String)> {
        vec![(
            "content-type".into(),
            format!("multipart/form-data; boundary={s}"),
        )]
    };
    assert!(same_post(
        b"--a\r\nfield",
        &headers("a"),
        b"--b\r\nfield",
        &headers("b")
    ));
}
