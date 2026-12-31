use serde::de::{value::SeqAccessDeserializer, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

// Keep metadata outside params. User CDP sessions receive the original object.
pub(crate) const ORDER: &str = "__rustwright_header_order";

fn sources(method: &[u8]) -> &'static [&'static str] {
    match method {
        b"Network.requestWillBeSent" => &["request", "redirectResponse"],
        b"Network.webSocketWillSendHandshakeRequest" => &["request"],
        b"Network.responseReceived" | b"Network.webSocketHandshakeResponseReceived" => {
            &["response"]
        }
        b"Network.requestWillBeSentExtraInfo" | b"Network.responseReceivedExtraInfo" => &["extra"],
        b"Fetch.requestPaused" | b"Fetch.authRequired" => &["request"],
        _ => &[],
    }
}

pub(crate) fn decode(bytes: &[u8]) -> serde_json::Result<Value> {
    // Chrome sends method first. Check just the method, never the payload.
    let known = if let Some(rest) = bytes.strip_prefix(br#"{"method":""#) {
        let end = rest.iter().position(|&c| c == b'"' || c == b'\\');
        match end {
            Some(i) if rest[i] == b'"' => Some(sources(&rest[..i])),
            _ => None,
        }
    } else if bytes.starts_with(br#"{"id":"#) {
        return serde_json::from_slice(bytes);
    } else {
        None
    };
    if known.is_some_and(|paths| paths.is_empty()) {
        return serde_json::from_slice(bytes);
    }
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    let mut orders = Map::new();
    let mut event = Reader(Path::Envelope, &mut orders).deserialize(&mut decoder)?;
    decoder.end()?;
    if !orders.is_empty() && event.get("id").is_none() {
        // A proxy can reorder the envelope and send params first.
        let allowed = known
            .unwrap_or_else(|| sources(event["method"].as_str().unwrap_or_default().as_bytes()));
        orders.retain(|key, _| allowed.contains(&key.as_str()));
        if !orders.is_empty() {
            event[ORDER] = Value::Object(orders);
        }
    }
    Ok(event)
}

#[derive(Clone, Copy)]
enum Path {
    Envelope,
    Params,
    Owner(&'static str),
    Headers(&'static str),
}

struct Reader<'a>(Path, &'a mut Map<String, Value>);

impl<'de> DeserializeSeed<'de> for Reader<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, decoder: D) -> Result<Value, D::Error> {
        decoder.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Reader<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut input: M) -> Result<Value, M::Error> {
        let mut object = Map::new();
        let mut order = Vec::<Value>::new();
        while let Some(key) = input.next_key::<String>()? {
            if let Path::Headers(_) = self.0 {
                if object.insert(key.clone(), input.next_value()?).is_none() {
                    order.push(Value::String(key));
                }
                continue;
            }
            let child = match (self.0, key.as_str()) {
                (Path::Envelope, "params") => Some(Path::Params),
                (Path::Params, "request") => Some(Path::Owner("request")),
                (Path::Params, "response") => Some(Path::Owner("response")),
                (Path::Params, "redirectResponse") => Some(Path::Owner("redirectResponse")),
                (Path::Params, "headers") => Some(Path::Headers("extra")),
                (Path::Owner(source), "headers") => Some(Path::Headers(source)),
                _ => None,
            };
            let value = match child {
                Some(path) => input.next_value_seed(Reader(path, self.1))?,
                None => input.next_value()?,
            };
            object.insert(key, value);
        }
        if let Path::Headers(source) = self.0 {
            self.1.insert(source.into(), Value::Array(order));
        }
        Ok(Value::Object(object))
    }

    // A field with the same name in an unrelated message can have any type.
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Value, A::Error> {
        Value::deserialize(SeqAccessDeserializer::new(seq))
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
}

// ECMAScript includes the byte order mark and excludes NEXT LINE.
fn js_whitespace(c: char) -> bool {
    c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace())
}

#[derive(Clone, Default)]
pub(crate) struct HeaderList {
    pub(crate) pairs: Vec<(String, String)>,
    index: OnceLock<BTreeMap<String, String>>,
    response: bool,
}

impl HeaderList {
    pub(super) fn bytes(&self) -> usize {
        // Reserve room for the lazy folded index as well as the ordered fields.
        self.pairs.capacity() * std::mem::size_of::<(String, String)>()
            + self
                .pairs
                .iter()
                .map(|(k, v)| 64 + 2 * (k.capacity() + v.capacity()))
                .sum::<usize>()
    }

    pub(crate) fn from_event(event: &Value, source: &str) -> Self {
        let params = &event["params"];
        let owner = if source == "extra" {
            params
        } else {
            &params[source]
        };
        let headers = &owner["headers"];
        let raw = source == "extra"
            || event["method"] == "Network.webSocketHandshakeResponseReceived"
            || matches!(
                event["method"].as_str(),
                Some("Fetch.requestPaused" | "Fetch.authRequired")
            );
        let mut list = Self::from_map(headers, &event[ORDER][source], raw);
        list.response = matches!(source, "response" | "redirectResponse")
            || event["method"] == "Network.responseReceivedExtraInfo";
        list
    }

    fn from_map(headers: &Value, order: &Value, raw: bool) -> Self {
        let mut list = Self::default();
        let mut add = |name: &str, value: &Value| {
            if let Some(text) = value.as_str() {
                if raw {
                    list.pairs.extend(
                        text.split('\n')
                            .map(|s| (name.into(), s.trim_matches(js_whitespace).into())),
                    );
                } else {
                    list.pairs.push((name.into(), text.into()));
                }
            } else {
                list.pairs.push((name.into(), value.to_string()));
            }
        };
        if let Some(order) = order.as_array() {
            for name in order.iter().filter_map(Value::as_str) {
                if let Some(value) = headers.get(name) {
                    add(name, value);
                }
            }
        } else if let Some(map) = headers.as_object() {
            for (name, value) in map {
                add(name, value);
            }
        }
        list
    }

    pub(crate) fn fold(pairs: &[(String, String)], response: bool) -> BTreeMap<String, String> {
        let mut map = BTreeMap::<String, String>::new();
        for (name, value) in pairs {
            let key = name.to_ascii_lowercase();
            if let Some(previous) = map.get_mut(&key) {
                previous.push_str(match key.as_str() {
                    "cookie" => "; ",
                    "set-cookie" if response => "\n",
                    _ => ", ",
                });
                previous.push_str(value);
            } else {
                map.insert(key, value.clone());
            }
        }
        map
    }

    fn folded(&self) -> &BTreeMap<String, String> {
        self.index
            .get_or_init(|| Self::fold(&self.pairs, self.response))
    }

    pub(super) fn project(&self, payload: &mut Value) {
        payload["headers"] = json!(self.folded());
    }

    pub(super) fn provisional_pause(event: &Value) -> Self {
        Self::from_map(
            &event["params"]["request"]["headers"],
            &event[ORDER]["request"],
            false,
        )
    }

    pub(crate) fn project_pause(event: &Value, payload: &mut Value) {
        let raw = Self::from_event(event, "request");
        Self::provisional_pause(event).project(payload);
        raw.project_raw(payload);
    }

    pub(super) fn project_raw(&self, payload: &mut Value) {
        payload["all_headers"] = json!(self.folded());
        payload["headers_array"] = self.array();
    }

    fn array(&self) -> Value {
        Value::Array(
            self.pairs
                .iter()
                .map(|(name, value)| json!({"name": name, "value": value}))
                .collect(),
        )
    }
}

#[derive(Clone)]
pub(crate) struct HeaderEvidence {
    pub(crate) fields: HeaderList,
    native: Option<Box<(Value, Value)>>,
    pub(super) text_utf16_len: Option<usize>,
}

impl HeaderEvidence {
    pub(crate) fn from_event(event: &Value) -> Self {
        let params = &event["params"];
        Self {
            fields: HeaderList::from_event(event, "extra"),
            native: (event["method"] == "Network.responseReceivedExtraInfo")
                .then(|| Box::new((params["headers"].clone(), params["headersText"].clone()))),
            text_utf16_len: params["headersText"]
                .as_str()
                .map(|s| s.encode_utf16().count()),
        }
    }

    pub(super) fn discard_native(&mut self) {
        self.native = None;
    }

    pub(super) fn bytes(&self) -> usize {
        self.fields.bytes()
            + self.native.as_ref().map_or(0, |raw| {
                super::record::value_bytes(&raw.0) + super::record::value_bytes(&raw.1)
            })
    }
}

impl HeaderList {
    pub(super) fn navigation(&self, payload: &mut Value, extra: Option<&HeaderEvidence>) {
        payload["headers"] = self
            .pairs
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect::<Map<_, _>>()
            .into();
        if let Some(extra) = extra {
            if let Some(raw) = &extra.native {
                payload["all_headers"] = raw.0.clone();
                if !raw.1.is_null() {
                    payload["headers_text"] = raw.1.clone();
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn ordered_headers_over_websocket_and_pipe() {
    use crate::{
        compact_retained_cdp_event, CdpClient, CDP_EVENT_LOG_MAX_ENTRY_BYTES,
        CDP_RETAINED_ARRAY_MAX_ITEMS,
    };
    use futures_util::SinkExt;
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::{protocol::Role, Message};
    use tokio_tungstenite::WebSocketStream;

    let (reader, writer) = tokio::io::duplex(8192);
    let socket = WebSocketStream::from_raw_socket(reader, Role::Client, None).await;
    let mut sender = WebSocketStream::from_raw_socket(writer, Role::Server, None).await;
    let ws = CdpClient::from_websocket_stream(socket, false, None)
        .await
        .unwrap();
    let mut ws_events = ws.subscribe();
    let (mut input, output) = UnixStream::pair().unwrap();
    let read = File::from(OwnedFd::from(output));
    let pipe = CdpClient::connect_pipe(read.try_clone().unwrap(), read)
        .await
        .unwrap();
    let mut pipe_events = pipe.subscribe();

    let fields = r#"{"z":"café","x-A":"old","Empty":"","X-a":"3","x-A":"1, 2","B":" \ufeffa \r\n\u00a0b\t\n","Set-Cookie":"a=b\nc=d"}"#;
    let owner = format!(r#"{{"headers":{fields}}}"#);
    let request = format!(
        r#"{{"request":{owner},"redirectResponse":{{"headers":{{"z":"last","a":"first"}}}}}}"#
    );
    let response = format!(r#"{{"response":{owner}}}"#);
    let extra = format!(r#"{{"headers":{fields},"headersText":"a😀","statusCode":304}}"#);
    let names: Vec<_> = (0..CDP_RETAINED_ARRAY_MAX_ITEMS)
        .map(|i| format!("X-{i}"))
        .collect();
    let tail: String = names.iter().map(|n| format!(r#","{n}":"v""#)).collect();
    let large = extra.replacen('}', &(tail + "}"), 1);
    for (method, params, source, raw) in [
        ("Network.requestWillBeSent", &request, "request", false),
        ("Network.responseReceived", &response, "response", false),
        ("Network.requestWillBeSentExtraInfo", &extra, "extra", true),
        ("Network.responseReceivedExtraInfo", &large, "extra", true),
        ("Fetch.requestPaused", &request, "request", true),
        ("Fetch.authRequired", &request, "request", true),
        ("Network.dataReceived", &extra, "", false),
        ("Network.loadingFinished", &extra, "", false),
        ("Network.webSocketFrameReceived", &request, "", false),
        ("Network.requestWillBeSentSuffix", &request, "", false),
        ("Runtime.consoleAPICalled", &extra, "", false),
        ("Page.frameNavigated", &response, "", false),
    ] {
        let frame = if method == "Network.responseReceivedExtraInfo" {
            let padding = "x".repeat(CDP_EVENT_LOG_MAX_ENTRY_BYTES + 1);
            format!(r#"{{"params":{params},"padding":"{padding}","method":"{method}"}}"#)
        } else if method == "Page.frameNavigated" {
            format!(r#"{{"params":{params},"method":"{method}"}}"#)
        } else {
            format!(r#"{{"method":"{method}","params":{params},"sessionId":"s"}}"#)
        };
        sender
            .send(Message::Text(frame.clone().into()))
            .await
            .unwrap();
        input.write_all(frame.as_bytes()).unwrap();
        input.write_all(&[0]).unwrap();
        for events in [&mut ws_events, &mut pipe_events] {
            let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                event["params"],
                serde_json::from_str::<Value>(params).unwrap()
            );
            let mut plain = event.clone();
            plain.as_object_mut().unwrap().remove(ORDER);
            assert_eq!(
                crate::retained_cdp_event_size(&event),
                plain.to_string().len()
            );
            if source.is_empty() {
                assert!(event.get(ORDER).is_none());
                continue;
            }
            let list = HeaderList::from_event(&event, source);
            assert!(list.index.get().is_none());
            let mut expected = vec![("z", "café"), ("x-A", "1, 2"), ("Empty", ""), ("X-a", "3")];
            if raw {
                expected.extend([
                    ("B", "a"),
                    ("B", "b"),
                    ("B", ""),
                    ("Set-Cookie", "a=b"),
                    ("Set-Cookie", "c=d"),
                ]);
            } else {
                expected.extend([
                    ("B", " \u{feff}a \r\n\u{a0}b\t\n"),
                    ("Set-Cookie", "a=b\nc=d"),
                ]);
            }
            if method == "Network.responseReceivedExtraInfo" {
                expected.extend(names.iter().map(|n| (n.as_str(), "v")));
                let (retained, size) = compact_retained_cdp_event(event.clone());
                assert!(size <= CDP_EVENT_LOG_MAX_ENTRY_BYTES);
                assert_eq!(HeaderList::from_event(&retained, source).pairs, list.pairs);
            }
            assert_eq!(
                list.pairs
                    .iter()
                    .map(|(n, v)| (n.as_str(), v.as_str()))
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(list.folded()["x-a"], "1, 2, 3");
            assert_eq!(
                list.folded()["set-cookie"],
                if raw && method != "Network.responseReceivedExtraInfo" {
                    "a=b, c=d"
                } else {
                    "a=b\nc=d"
                }
            );
            assert_eq!(list.folded()["empty"], "");
            let original = " \u{feff}a \r\n\u{a0}b\t\n";
            assert_eq!(list.folded()["b"], if raw { "a, b, " } else { original });
            if method == "Fetch.requestPaused" {
                let pause = crate::route_from_event(&event).unwrap();
                assert_eq!(pause["headers"]["b"], original);
                assert_eq!(pause["all_headers"]["b"], "a, b, ");
                assert_eq!(pause["headers_array"][4]["value"], "a");
            }
            if method == "Network.requestWillBeSent" {
                assert_eq!(
                    HeaderList::from_event(&event, "redirectResponse").pairs[0].0,
                    "z"
                );
            } else {
                assert!(event[ORDER].get("redirectResponse").is_none());
            }
            if source == "extra" {
                let evidence = HeaderEvidence::from_event(&event);
                assert_eq!(evidence.text_utf16_len, Some(3));
                assert_eq!(event["params"]["statusCode"], 304);
                let mut payload = json!({"status": 200});
                evidence.fields.project_raw(&mut payload);
                assert_eq!(payload["status"], 200);
                assert_eq!(
                    payload["headers_array"][0],
                    json!({"name": "z", "value": "café"})
                );
                assert_eq!(payload["all_headers"]["x-a"], "1, 2, 3");
            }
        }
    }
    pipe.close();
    ws.close();

    // The internal name list must not push a replayable event over the byte limit.
    let mut event = crate::cdp_frame(
        format!(r#"{{"method":"Network.responseReceivedExtraInfo","params":{large}}}"#).as_bytes(),
    )
    .unwrap();
    let long = "x".repeat(14_000);
    event["params"]["headers"]["z"] = json!(long);
    let room = CDP_EVENT_LOG_MAX_ENTRY_BYTES - crate::retained_cdp_event_size(&event);
    event["params"]["pad"] = json!("p".repeat(room - 10));
    assert!(event.to_string().len() > CDP_EVENT_LOG_MAX_ENTRY_BYTES);
    let (kept, size) = compact_retained_cdp_event(event.clone());
    assert!(size <= CDP_EVENT_LOG_MAX_ENTRY_BYTES);
    assert_eq!(kept, event);
    event["params"]["pad"] = json!("p".repeat(CDP_EVENT_LOG_MAX_ENTRY_BYTES));
    let (cut, _) = compact_retained_cdp_event(event);
    assert_eq!(
        HeaderList::from_event(&cut, "extra").pairs[0].1.len(),
        crate::CDP_RETAINED_STRING_MAX_BYTES
    );

    let start = crate::cdp_frame(
        format!(r#"{{"method":"Network.requestWillBeSent","params":{request}}}"#).as_bytes(),
    )
    .unwrap();
    let reply = crate::cdp_frame(format!(r#"{{"method":"Network.responseReceived","params":{{"type":"Document","response":{owner}}}}}"#).as_bytes()).unwrap();
    let mut req = json!({});
    HeaderList::from_event(&start, "request").navigation(&mut req, None);
    req["redirected_from"] = req.clone();
    let mut nav = json!({"request": req});
    HeaderList::from_event(&reply, "response")
        .navigation(&mut nav, Some(&HeaderEvidence::from_event(&kept)));
    let native = nav;
    assert_eq!(native["headers"], reply["params"]["response"]["headers"]);
    assert_eq!(native["all_headers"], kept["params"]["headers"]);
    assert_eq!(native["headers_text"], "a😀");
    for item in [
        &native,
        &native["request"],
        &native["request"]["redirected_from"],
    ] {
        assert!(item.get(ORDER).is_none());
        assert!(item.get("headers_array").is_none());
        assert_eq!(item["headers"]["x-A"], "1, 2");
    }
    let mut python = json!({});
    HeaderList::from_event(&reply, "response").project(&mut python);
    HeaderEvidence::from_event(&kept)
        .fields
        .project_raw(&mut python);
    assert_eq!(python["headers"]["x-a"], "1, 2, 3");
    assert_eq!(python["all_headers"]["b"], "a, b, ");
    assert_eq!(
        HeaderList::from_event(&start, "request").array()[0]["name"],
        "z"
    );
}
