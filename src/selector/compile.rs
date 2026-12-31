use super::{parse, Part, Selector, SelectorError};
use crate::{simple_css_locator_spec, simple_role_fast_spec, WorldKind};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Fast {
    Css,
    Attribute,
    Role,
    Text,
    Label,
    None,
}

#[derive(Clone)]
pub(super) struct Engine {
    pub source: String,
    pub page_world: bool,
}

// A frame path is split before execution. Each owner and the final query
// independently take the strongest requirement of all their nested parts.
pub(crate) fn engine_world(spec: &Value) -> Option<WorldKind> {
    fn needs_page(spec: &Value) -> Option<bool> {
        match spec {
            Value::Object(_) if spec["kind"] == "custom" => spec["page_world"].as_bool(),
            Value::Object(fields) => fields.values().filter_map(needs_page).max(),
            Value::Array(items) => items.iter().filter_map(needs_page).max(),
            _ => None,
        }
    }
    needs_page(spec).map(|main| {
        if main {
            WorldKind::Main
        } else {
            WorldKind::Utility
        }
    })
}

struct Query {
    wire: Arc<str>,
    spec: Arc<Value>,
}

impl Query {
    fn new(spec: Value) -> Self {
        Self {
            wire: spec.to_string().into(),
            spec: Arc::new(spec),
        }
    }

    fn bytes(&self) -> usize {
        fn size(value: &Value) -> usize {
            std::mem::size_of::<Value>()
                + match value {
                    Value::Array(items) => items.iter().map(size).sum::<usize>(),
                    Value::Object(fields) => fields
                        .iter()
                        .map(|(key, v)| std::mem::size_of::<String>() + key.capacity() + size(v))
                        .sum::<usize>(),
                    Value::String(s) => s.capacity(),
                    _ => 0,
                }
        }
        self.wire.len() + size(&self.spec)
    }
}

pub(crate) struct Compiled {
    source: Arc<str>,
    query: Query,
    relaxed: Option<Query>,
    pub fast: Fast,
    pub owners: Vec<String>,
}

impl Compiled {
    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn spec(&self) -> &Value {
        &self.query.spec
    }

    pub fn engine_world(&self) -> Option<WorldKind> {
        engine_world(self.spec())
    }

    pub fn wire(&self, strict: bool) -> &str {
        if !strict {
            if let Some(wire) = &self.relaxed {
                return &wire.wire;
            }
        }
        &self.query.wire
    }
}

fn fast_kind(spec: &Value) -> Fast {
    match spec["kind"].as_str() {
        Some("css") => Fast::Css,
        Some("test_id") => Fast::Attribute,
        Some("attribute")
            if matches!(
                spec["attribute"].as_str(),
                Some("placeholder" | "alt" | "title")
            ) =>
        {
            Fast::Attribute
        }
        Some("role") if simple_role_fast_spec(spec) => Fast::Role,
        Some("text_selector") if spec["internal"] == true => Fast::Text,
        Some("label") => Fast::Label,
        Some("chain")
            if spec["steps"]
                .as_array()
                .is_some_and(|steps| match steps.as_slice() {
                    [base, label] => simple_css_locator_spec(base) && label["kind"] == "label",
                    [base, nth, label] => {
                        simple_css_locator_spec(base)
                            && nth["kind"] == "nth"
                            && label["kind"] == "label"
                    }
                    _ => false,
                }) =>
        {
            Fast::Label
        }
        _ => Fast::None,
    }
}

fn lower(mut selector: Selector) -> Result<(Value, Fast), SelectorError> {
    // A leading nth may still denote the document, and :scope may be a shadow root.
    if selector.capture.is_none() {
        let mut elements = false;
        selector.parts.retain(|part| {
            match part {
                Part::Query(q) if q["kind"] == "describe" => return !elements,
                Part::Query(q) => {
                    elements = q["selector"] != ":scope" && fast_kind(q) != Fast::None
                }
                Part::Nth(_) => (),
                _ => elements = false,
            }
            true
        });
    }
    // All roles support indexing, even when their filters need the full evaluator.
    let fold = |q: &Value| {
        q.get("light").is_none()
            && q["selector"] != ":scope"
            && (q["kind"] == "role"
                || matches!(fast_kind(q), Fast::Css | Fast::Attribute | Fast::Text))
    };
    let index = match selector.parts.as_slice() {
        [Part::Query(q), Part::Nth(n)] if selector.frames.is_empty() && n.is_i64() && fold(q) => {
            Some(n.clone())
        }
        _ => None,
    };
    if index.is_some() {
        selector.parts.pop();
    }
    let mut spec = selector.lower()?;
    let fast = fast_kind(&spec);
    if let Some(index) = index {
        spec = json!({"kind":"nth","base":spec,"index":index});
    }
    Ok((spec, fast))
}

fn compile_uncached(
    source: &str,
    frame: &[String],
    engines: &HashMap<String, Engine>,
) -> Result<Compiled, SelectorError> {
    let mut selector = parse::parse_with(source, engines).map_err(|error| match error {
        SelectorError::Composite { label, selector } => SelectorError::Composite {
            label,
            selector: parse::render(&selector),
        },
        other => other,
    })?;
    let owners = std::mem::take(&mut selector.owners);
    let mut frames = Vec::with_capacity(frame.len());
    let mut labels = Vec::with_capacity(frame.len() + owners.len());
    for owner in frame {
        let parsed = parse::parse_with(owner, engines)?;
        labels.extend(parsed.owners);
        labels.push(owner.clone());
        frames.extend(parsed.frames);
        frames.push(parsed.parts);
    }
    frames.append(&mut selector.frames);
    selector.frames = frames;
    labels.extend(owners.iter().cloned());
    selector.owners = labels;
    let (spec, fast) = lower(selector)?;
    let relaxed = if spec["kind"] == "frame" {
        let mut copy = spec.clone();
        let mut current = &mut copy;
        while current["kind"] == "frame" {
            current["frame_strict"] = false.into();
            current = &mut current["inner"];
        }
        Some(Query::new(copy))
    } else {
        None
    };
    Ok(Compiled {
        source: source.into(),
        query: Query::new(spec),
        relaxed,
        fast,
        owners,
    })
}

// The two generations together hold at most 1,024 selectors and 4 MiB of payload.
const GENERATION_ENTRIES: usize = 512;
const GENERATION_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct Generation {
    entries: HashMap<Vec<String>, HashMap<Arc<str>, (Arc<Compiled>, usize)>>,
    queries: HashMap<Arc<str>, Arc<Value>>,
    count: usize,
    bytes: usize,
}

#[derive(Default)]
struct Cache {
    engines: Arc<HashMap<String, Engine>>,
    new: Generation,
    old: Generation,
}

impl Cache {
    fn lookup(&mut self, source: &str, frame: &[String]) -> Option<Arc<Compiled>> {
        if let Some((hit, _)) = self.new.entries.get(frame).and_then(|m| m.get(source)) {
            return Some(Arc::clone(hit));
        }
        let (hit, bytes) = self.old.entries.get_mut(frame)?.remove(source)?;
        self.insert(frame, &hit, bytes);
        Some(hit)
    }

    fn insert(&mut self, frame: &[String], compiled: &Arc<Compiled>, bytes: usize) {
        if bytes > GENERATION_BYTES {
            return;
        }
        if self.new.count == GENERATION_ENTRIES || self.new.bytes + bytes > GENERATION_BYTES {
            self.old = std::mem::take(&mut self.new);
        }
        for query in std::iter::once(&compiled.query).chain(compiled.relaxed.iter()) {
            self.new
                .queries
                .insert(Arc::clone(&query.wire), Arc::clone(&query.spec));
        }
        self.new
            .entries
            .entry(frame.to_vec())
            .or_default()
            .insert(Arc::clone(&compiled.source), (Arc::clone(compiled), bytes));
        self.new.count += 1;
        self.new.bytes += bytes;
    }
}

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
    CACHE.lock().unwrap_or_else(|error| error.into_inner())
}

// Frame resolution also creates shorter, uncached queries as it enters frames.
pub(crate) fn lowered(wire: &str) -> serde_json::Result<Arc<Value>> {
    let cache = cache();
    if let Some(spec) = cache
        .new
        .queries
        .get(wire)
        .or_else(|| cache.old.queries.get(wire))
    {
        return Ok(Arc::clone(spec));
    }
    drop(cache);
    serde_json::from_str(wire).map(Arc::new)
}

#[cfg(feature = "python")]
const CHECKED_ENGINE: &str = r#"((engine) => typeof engine?.queryAll !== 'function' ? engine : {
  queryAll(root, selector) {
    const nodes = Array.from(engine.queryAll(root, selector) || []);
    for (const node of nodes) {
      if (!('nodeName' in Object(node)))
        throw new Error('Expected a Node but got ' + Object.prototype.toString.call(node));
    }
    return nodes;
  }
})(
__ENGINE__
)"#;

#[cfg(feature = "python")]
pub(crate) fn register(name: String, source: String, content_script: bool) -> Result<(), String> {
    let mut cache = cache();
    if cache.engines.contains_key(&name) {
        return Err(format!(
            "Selectors.register: \"{name}\" selector engine has been already registered"
        ));
    }
    // Keep validation out of the shared runtime sent for built-in selectors.
    let source = CHECKED_ENGINE.replace("__ENGINE__", &source);
    Arc::make_mut(&mut cache.engines).insert(
        name,
        Engine {
            source,
            page_world: !content_script,
        },
    );
    cache.new = Generation::default();
    cache.old = Generation::default();
    Ok(())
}

pub(crate) fn compile(source: &str) -> Result<Arc<Compiled>, SelectorError> {
    compile_at(source, &[])
}

pub(crate) fn compile_at(source: &str, frame: &[String]) -> Result<Arc<Compiled>, SelectorError> {
    loop {
        let engines = {
            let mut cache = cache();
            if let Some(hit) = cache.lookup(source, frame) {
                return Ok(hit);
            }
            Arc::clone(&cache.engines)
        };
        let result = compile_uncached(source, frame, &engines).map(|compiled| {
            let bytes = source.len()
                + frame.iter().map(String::len).sum::<usize>()
                + compiled.owners.iter().map(String::len).sum::<usize>()
                + compiled.query.bytes()
                + compiled.relaxed.as_ref().map_or(0, Query::bytes);
            (Arc::new(compiled), bytes)
        });
        let mut cache = cache();
        // A registration during this compile gives the registry a new Arc.
        if !Arc::ptr_eq(&engines, &cache.engines) {
            continue;
        }
        let (compiled, bytes) = result?;
        if let Some(hit) = cache.lookup(source, frame) {
            return Ok(hit);
        }
        cache.insert(frame, &compiled, bytes);
        return Ok(compiled);
    }
}
