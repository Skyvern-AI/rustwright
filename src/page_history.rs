//! A private session reads Chrome's records. The connection dispatcher applies
//! its replays and the page's live events in wire order. Each queued burst gets
//! a read number. The cursor identifies the last Chrome record already stored.
//! Lock the retention gate before runtime state, then page history. Release the
//! history lock before taking another lock or awaiting a reply.

use super::{
    console_from_event, offline_params, page_error_event_text, CdpClient, CdpOutgoing,
    CdpRuntimeState, ConsoleArgs, PageInner,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{timeout_at, Instant};

const LIMIT: usize = 200;
const MAX_BURSTS: usize = 64;
const READ_TIMEOUT: Duration = Duration::from_secs(1);
const ATTACH_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Console,
    Error,
}

#[derive(Default)]
struct Records {
    entries: VecDeque<(u64, Option<String>, Arc<Value>)>,
    foreign: usize,
    clear_through: u64,
    cleared_at: Option<Instant>,
    clear_ms: Option<f64>,
}

impl Records {
    fn cleared(&mut self, time: Option<f64>, clock: Option<(Instant, f64)>) -> bool {
        // The first browser clock sample can arrive after the clear.
        if let (Some(clear), Some((sampled, ms))) = (self.cleared_at, clock) {
            let now = Instant::now();
            let offset = (now - sampled).as_secs_f64() - (now - clear).as_secs_f64();
            self.clear_ms = Some(ms + offset * 1000.0);
            self.cleared_at = None;
        }
        time.zip(self.clear_ms)
            .is_some_and(|(t, cutoff)| t <= cutoff)
    }

    fn push(&mut self, document: u64, source: Option<&str>, payload: Value) {
        let mut at = self.entries.len();
        if source.is_some() {
            self.foreign += 1;
        }
        if self.foreign != 0 {
            // Merge before eviction. Never move a record ahead of its own source.
            let time = payload["timestamp"].as_f64();
            while at > 0 {
                let (doc, origin, prior) = &self.entries[at - 1];
                if *doc != document
                    || origin.as_deref() == source
                    || prior["timestamp"].as_f64() <= time
                {
                    break;
                }
                at -= 1;
            }
        }
        self.entries
            .insert(at, (document, source.map(str::to_owned), Arc::new(payload)));
        if self.entries.len() > LIMIT && matches!(self.entries.pop_front(), Some((_, Some(_), _))) {
            self.foreign -= 1;
        }
    }
}

#[derive(PartialEq)]
struct RecordKey {
    timestamp: Value,
    kind: String,
    location: Value,
    text: String,
}

struct Record {
    key: RecordKey,
    kind: Kind,
    payload: Value,
}

impl Record {
    fn from_event(event: &Value, mode: ConsoleArgs) -> Option<Self> {
        let params = &event["params"];
        let timestamp = params["timestamp"].clone();
        let (kind, key, payload) = match event["method"].as_str()? {
            "Runtime.consoleAPICalled" => {
                let payload = console_from_event(event, mode)?;
                let key = RecordKey {
                    timestamp,
                    kind: payload["type"].as_str().unwrap_or_default().to_owned(),
                    location: payload["location"].clone(),
                    text: payload["text"].as_str().unwrap_or_default().to_owned(),
                };
                (Kind::Console, key, payload)
            }
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                let (text, name) = page_error_event_text(event);
                let key = RecordKey {
                    timestamp,
                    kind: format!("exception:{name}"),
                    location: json!([
                        details["url"],
                        details["lineNumber"],
                        details["columnNumber"]
                    ]),
                    text,
                };
                (Kind::Error, key, super::page_error_payload(event)?)
            }
            _ => return None,
        };
        Some(Self { key, kind, payload })
    }
}

fn first_new_record(records: &[Record], last: Option<&RecordKey>) -> usize {
    let Some(last) = last else { return 0 };
    records
        .iter()
        .rposition(|record| record.key == *last)
        .map_or(0, |index| index + 1)
}

#[derive(Default)]
pub(super) struct PageHistory {
    state: Mutex<Store>,
    changed: Notify,
}

#[derive(Default)]
struct Store {
    console: Records,
    errors: Records,
    document: u64,
    last: Option<RecordKey>,
    live: bool,
    enabling: usize,
    page_replay: Vec<Record>,
    attaching: bool,
    reader: Option<String>,
    media: String,
    offline: bool,
    enabled_read: Option<u64>,
    bursts: usize,
    reader_replay: Vec<Record>,
    issued: u64,
    finished: u64,
    abandoned: u64,
}

impl Store {
    fn records(&mut self, kind: Kind) -> &mut Records {
        match kind {
            Kind::Console => &mut self.console,
            Kind::Error => &mut self.errors,
        }
    }

    fn append(&mut self, record: Record, read: Option<u64>) {
        let document = self.document;
        self.last = Some(record.key);
        let list = self.records(record.kind);
        if read.is_some_and(|number| number <= list.clear_through) {
            return;
        }
        list.push(document, None, record.payload);
    }

    fn commit(&mut self) {
        let number = self.finished + 1;
        let replay = std::mem::take(&mut self.reader_replay);
        self.apply(replay, number);
        if !self.live {
            let replay = std::mem::take(&mut self.page_replay);
            self.apply(replay, number);
        }
        self.document += 1;
        self.last = None;
        for list in [&mut self.console, &mut self.errors] {
            list.clear_through = 0;
            list.cleared_at = None;
            list.clear_ms = None;
        }
    }

    fn worker_message(&mut self, target: &str, mut payload: Value) {
        // One worker can have both an automatic and an explicit attachment.
        if self.console.entries.iter().rev().any(|(_, _, other)| {
            other["timestamp"] == payload["timestamp"]
                && other["worker_id"] == target
                && other["session_id"] != payload["session_id"]
                && other["type"] == payload["type"]
                && other["location"] == payload["location"]
                && other["text"] == payload["text"]
        }) {
            return;
        }
        payload["worker_id"] = json!(target);
        self.console.push(self.document, Some(target), payload);
    }

    fn apply(&mut self, replay: Vec<Record>, number: u64) {
        let start = first_new_record(&replay, self.last.as_ref());
        for record in replay.into_iter().skip(start) {
            self.append(record, Some(number));
        }
    }
}

enum Command {
    Attach(String),
    Detach,
    Read(u64),
    ReaderDisable(u64),
    Enable,
    Disable,
}

#[derive(Default)]
struct Child {
    page: String,
    worker: Option<String>,
    enabling: usize,
    live: bool,
}

#[derive(Default)]
pub(super) struct HistoryReaders {
    pub(super) clock: Option<(Instant, f64)>,
    client: Weak<CdpClient>,
    pages: HashMap<String, Weak<PageHistory>>,
    children: HashMap<String, Child>,
    readers: HashMap<String, Weak<PageHistory>>,
    pending: HashMap<u64, (String, Command)>,
}

pub(super) fn register(page: &PageInner) {
    let mut runtime = page.browser.client.runtime_state.lock().unwrap();
    let sessions = &mut runtime.history_readers;
    sessions.client = Arc::downgrade(&page.browser.client);
    let owner = Arc::downgrade(&page.console_capture.history);
    sessions.pages.insert(page.session_id.clone(), owner);
}

pub(super) fn attach(page: &PageInner) {
    let client = &page.browser.client;
    let gate = client.retention_gate();
    let Some(_guard) = gate.lock_for_write() else {
        return;
    };
    let _ = client.runtime_state.lock().unwrap().attach_reader(page);
}

// Chrome restores each session when navigation replaces the frame host.
// The reader can overwrite the page's media type and clear the renderer's
// offline state. Mirror both settings so Chrome restores them for the reader too.
pub(super) fn set_media(page: &PageInner, media: &str) {
    set_overrides(&page.browser.client, &page.session_id, Some(media), None);
}

pub(super) fn set_offline(client: &CdpClient, session: &str, offline: bool) {
    set_overrides(client, session, None, Some(offline));
}

fn set_overrides(client: &CdpClient, session: &str, media: Option<&str>, offline: Option<bool>) {
    let gate = client.retention_gate();
    let Some(_guard) = gate.lock_for_write() else {
        return;
    };
    let runtime = client.runtime_state.lock().unwrap();
    let sessions = &runtime.history_readers;
    let Some(history) = sessions.pages.get(session).and_then(Weak::upgrade) else {
        return;
    };
    let mut state = history.state.lock().unwrap();
    if let Some(media) = media {
        state.media = media.to_owned();
    }
    if let Some(offline) = offline {
        state.offline = offline;
    }
    let reader = state.reader.clone();
    drop(state);
    if let Some(reader) = reader {
        sessions.send_overrides(&reader, media, offline);
    }
}

pub(super) fn register_worker(page: &PageInner, session: &str, target: &str) {
    let mut runtime = page.browser.client.runtime_state.lock().unwrap();
    let child = Child {
        page: page.session_id.clone(),
        worker: Some(target.to_owned()),
        ..Child::default()
    };
    runtime
        .history_readers
        .children
        .insert(session.to_owned(), child);
}

pub(super) fn worker_sessions(page: &PageInner) -> Vec<String> {
    let state = page.console_capture.history.state.lock().unwrap();
    state
        .console
        .entries
        .iter()
        .filter_map(|(_, _, entry)| {
            entry.get("worker_id")?;
            entry["session_id"].as_str().map(str::to_owned)
        })
        .collect()
}

pub(super) fn release(page: &PageInner) {
    let mut runtime = page.browser.client.runtime_state.lock().unwrap();
    let runtime = &mut *runtime;
    let sessions = &mut runtime.history_readers;
    sessions
        .children
        .retain(|_, child| child.page != page.session_id);
    sessions.stop(&page.session_id, runtime.target_tracking_session.as_deref());
    sessions.pages.remove(&page.session_id);
}

// Like serializer releases, these commands have no caller waiting on a CDP
// receiver. The dispatcher owns their ids even if the Python call has ended.
fn send(client: &CdpClient, session: Option<&str>, method: &str, params: Value) -> Option<u64> {
    let id = super::next_private_command_id(&client.next_id);
    let mut payload = json!({"id": id, "method": method, "params": params});
    if let Some(session) = session {
        payload["sessionId"] = json!(session);
    }
    let outgoing = CdpOutgoing::Text {
        payload: payload.to_string(),
        tracker: None,
        diagnostic_id: None,
    };
    // The writer closes the connection. Re-entering shutdown here would
    // take the transport gate and runtime lock that the caller already holds.
    client.write_tx.send(outgoing).ok()?;
    client.record_sent_command(method);
    Some(id)
}

impl HistoryReaders {
    pub(super) fn is_attaching(&self) -> bool {
        self.pending
            .values()
            .any(|(_, command)| matches!(command, Command::Attach(_)))
    }

    pub(super) fn is_reader(&self, session: &str) -> bool {
        self.readers.contains_key(session)
    }

    fn send_overrides(&self, reader: &str, media: Option<&str>, offline: Option<bool>) {
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let send_to_reader = |method, params| send(&client, Some(reader), method, params);
        if let Some(media) = media {
            send_to_reader("Emulation.setEmulatedMedia", json!({"media": media}));
        }
        if let Some(offline) = offline {
            send_to_reader("Network.overrideNetworkState", offline_params(offline));
        }
    }

    fn queue(&mut self, client: &CdpClient, session: &str, number: u64) -> Option<()> {
        for (method, command) in [
            ("Runtime.enable", Command::Read(number)),
            ("Runtime.disable", Command::ReaderDisable(number)),
        ] {
            let id = send(client, Some(session), method, json!({}))?;
            self.pending.insert(id, (session.to_owned(), command));
        }
        send(
            client,
            Some(session),
            "Runtime.releaseObjectGroup",
            json!({"objectGroup":"console"}),
        )?;
        Some(())
    }

    fn stop(&mut self, session: &str, parent: Option<&str>) {
        let Some(history) = self.pages.get(session).and_then(Weak::upgrade) else {
            return;
        };
        self.pending.retain(|_, (id, command)| {
            !matches!(command, Command::Enable | Command::Disable)
                || (id.as_str() != session
                    && (self.pages.contains_key(id) || self.children.contains_key(id)))
        });
        let mut state = history.state.lock().unwrap();
        state.enabling = 0;
        state.page_replay.clear();
        let reader = state.reader.clone();
        drop(state);
        if let Some(id) = reader {
            self.retire(&id, parent);
        }
        history.changed.notify_waiters();
    }

    fn retire(&mut self, session: &str, parent: Option<&str>) {
        self.lost(session);
        let Some(client) = self.client.upgrade() else {
            return;
        };
        if let Some(id) = send(
            &client,
            parent,
            "Target.detachFromTarget",
            json!({"sessionId": session}),
        ) {
            self.readers.insert(session.to_owned(), Weak::new());
            self.pending
                .insert(id, (session.to_owned(), Command::Detach));
        }
    }

    fn lost(&mut self, session: &str) {
        self.pending.retain(|_, (id, _)| id.as_str() != session);
        let owner = self.readers.remove(session);
        if let Some(history) = owner.and_then(|owner| owner.upgrade()) {
            let mut state = history.state.lock().unwrap();
            state.reader = None;
            state.enabled_read = None;
            state.bursts = 0;
            state.reader_replay.clear();
            state.finished = state.issued;
            drop(state);
            history.changed.notify_waiters();
        }
    }

    fn reply(&mut self, session: String, command: Command, reply: &Value, parent: Option<&str>) {
        let success = reply.get("error").is_none();
        match command {
            Command::Detach => self.lost(&session),
            Command::Attach(_) => {
                let reader = reply["result"]["sessionId"]
                    .as_str()
                    .filter(|id| !id.is_empty() && *id != session);
                let Some(history) = self.pages.get(&session).and_then(Weak::upgrade) else {
                    if let Some(reader) = reader {
                        self.retire(reader, parent);
                    }
                    return;
                };
                let mut state = history.state.lock().unwrap();
                state.attaching = false;
                if let Some(reader) = reader {
                    self.readers
                        .insert(reader.to_owned(), Arc::downgrade(&history));
                    state.reader = Some(reader.to_owned());
                }
                let media = (!state.media.is_empty()).then(|| state.media.clone());
                let offline = state.offline.then_some(true);
                drop(state);
                if let Some(reader) = reader {
                    self.send_overrides(reader, media.as_deref(), offline);
                }
                history.changed.notify_waiters();
            }
            Command::Read(number) | Command::ReaderDisable(number) => {
                let Some(history) = self.readers.get(&session).and_then(Weak::upgrade) else {
                    return;
                };
                let mut state = history.state.lock().unwrap();
                let disabling = matches!(command, Command::ReaderDisable(_));
                if !success || (disabling && state.enabled_read != Some(number)) {
                    drop(state);
                    self.retire(&session, parent);
                    return;
                }
                if disabling {
                    state.enabled_read = None;
                    state.bursts -= 1;
                    return;
                }
                state.enabled_read = Some(number);
                let replay = std::mem::take(&mut state.reader_replay);
                if !state.live && number > state.finished && number <= state.issued {
                    state.apply(replay, number);
                    state.finished = number;
                }
                drop(state);
                history.changed.notify_waiters();
            }
            Command::Enable | Command::Disable => {
                if let Some(child) = self.children.get_mut(&session) {
                    let enabling = matches!(command, Command::Enable);
                    child.enabling -= usize::from(enabling);
                    if success {
                        child.live = enabling;
                    }
                    return;
                }
                let Some(history) = self.pages.get(&session).and_then(Weak::upgrade) else {
                    return;
                };
                let mut state = history.state.lock().unwrap();
                if matches!(command, Command::Enable) {
                    state.enabling -= 1;
                    let replay = std::mem::take(&mut state.page_replay);
                    if success && !state.live {
                        let number = state.finished + 1;
                        state.apply(replay, number);
                        state.reader_replay.clear();
                        state.live = true;
                        state.console.clear_through = 0;
                        state.errors.clear_through = 0;
                        // This replay covers all reads begun before the page became live.
                        state.finished = state.issued;
                        drop(state);
                        history.changed.notify_waiters();
                    }
                } else if success {
                    state.live = false;
                }
            }
        }
    }
}

impl CdpClient {
    // The dispatcher cannot process a reply until enqueue releases the retention gate.
    pub(super) fn history_command(&self, id: u64, session: Option<&str>, method: &str) {
        let Some(session) = session else { return };
        let command = match method {
            "Runtime.enable" => Command::Enable,
            "Runtime.disable" => Command::Disable,
            _ => return,
        };
        let mut runtime = self.runtime_state.lock().unwrap();
        let sessions = &mut runtime.history_readers;
        let enabling = matches!(command, Command::Enable);
        if let Some(child) = sessions.children.get_mut(session) {
            child.enabling += usize::from(enabling);
        } else if let Some(history) = sessions.pages.get(session).and_then(Weak::upgrade) {
            if enabling {
                history.state.lock().unwrap().enabling += 1;
            }
        } else {
            return;
        }
        sessions.pending.insert(id, (session.to_owned(), command));
    }
}

impl CdpRuntimeState {
    fn attach_reader(&mut self, page: &PageInner) -> Option<()> {
        let history = &page.console_capture.history;
        let state = history.state.lock().unwrap();
        if state.reader.is_some() || state.attaching {
            return Some(());
        }
        drop(state);
        let id = send(
            &page.browser.client,
            self.target_tracking_session.as_deref(),
            "Target.attachToTarget",
            json!({"targetId": page.target_id, "flatten": true}),
        )?;
        history.state.lock().unwrap().attaching = true;
        self.history_readers.pending.insert(
            id,
            (
                page.session_id.clone(),
                Command::Attach(page.target_id.clone()),
            ),
        );
        Some(())
    }

    pub(super) fn history_reply(&mut self, id: u64, payload: &Value) -> bool {
        let Some((session, command)) = self.history_readers.pending.remove(&id) else {
            // Releases and late private replies have no pending entry.
            return id % 2 == 0;
        };
        let mut payload = payload;
        if matches!(command, Command::Attach(_)) {
            if let Some(reader) = payload["result"]["sessionId"].as_str() {
                if reader.is_empty()
                    || reader == session
                    || Some(reader) == self.target_tracking_session.as_deref()
                    || self.worlds.lock().unwrap().roots.contains_key(reader)
                    || !self.users.claim_reader(reader)
                {
                    payload = &Value::Null;
                }
            }
            self.finish_attachment();
        } else if matches!(command, Command::Detach) {
            self.users.reader_detached(&session);
        }
        let private = !matches!(command, Command::Enable | Command::Disable);
        self.history_readers.reply(
            session,
            command,
            payload,
            self.target_tracking_session.as_deref(),
        );
        private
    }

    // On browsers without a tracking session, a history attachment is
    // announced on the root connection shared with fallback CDP listeners.
    pub(super) fn history_notice(&mut self, event: &Value) -> bool {
        let Some(child) = event["params"]["sessionId"].as_str() else {
            return false;
        };
        let parent = event["sessionId"].as_str();
        if parent.is_some() && parent != self.target_tracking_session.as_deref() {
            return false;
        }
        let reader = self.history_readers.is_reader(child);
        match event["method"].as_str() {
            Some("Target.detachedFromTarget") if reader => self.ingest_history_event(event),
            Some("Target.detachedFromTarget") if parent.is_some() => {
                self.users.detached_while_attaching(child)
            }
            Some("Target.attachedToTarget") if reader => true,
            Some("Target.attachedToTarget") if event["params"]["waitingForDebugger"] != true => {
                let info = &event["params"]["targetInfo"];
                let root_reader = self.target_tracking_session.is_none()
                    && self.history_readers.pending.values().any(|(_, command)| {
                        matches!(command, Command::Attach(target) if info["targetId"] == target.as_str())
                    });
                if parent.is_some() || root_reader {
                    self.users.quarantine(child);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub(super) fn ingest_history_event(&mut self, event: &Value) -> bool {
        let sessions = &mut self.history_readers;
        let method = event["method"].as_str().unwrap_or_default();
        if method == "Target.detachedFromTarget" {
            if let Some(id) = event["params"]["sessionId"].as_str() {
                if sessions.children.remove(id).is_some() {
                    sessions
                        .pending
                        .retain(|_, (session, _)| session.as_str() != id);
                }
                if sessions.readers.contains_key(id) {
                    sessions.lost(id);
                    self.users.reader_detached(id);
                    return true;
                }
            }
        }
        let Some(session) = event["sessionId"].as_str() else {
            return false;
        };
        let record_event = matches!(
            method,
            "Runtime.consoleAPICalled" | "Runtime.exceptionThrown"
        );
        if let Some(owner) = sessions.readers.get(session) {
            let Some(history) = owner.upgrade() else {
                return true;
            };
            if matches!(method, "Inspector.detached" | "Inspector.targetCrashed") {
                sessions.retire(session, self.target_tracking_session.as_deref());
            } else if record_event {
                let mut state = history.state.lock().unwrap();
                if state.enabled_read.is_none() && state.finished < state.issued {
                    if let Some(mut record) = Record::from_event(event, ConsoleArgs::Values) {
                        if matches!(record.kind, Kind::Console) {
                            // Only values survive the private reader's Runtime.disable.
                            record.payload["session_id"] = Value::Null;
                            record.payload["execution_context_id"] = Value::Null;
                            record.payload["__rustwright_history_document"] = json!(state.document);
                        }
                        state.reader_replay.push(record);
                    }
                }
            }
            return true;
        }
        if method == "Network.requestWillBeSent" && sessions.clock.is_none() {
            sessions.clock = event["params"]["wallTime"]
                .as_f64()
                .map(|s| (Instant::now(), s * 1000.0));
        }
        if !record_event
            && !matches!(
                method,
                "Page.frameNavigated" | "Target.attachedToTarget" | "Inspector.targetCrashed"
            )
        {
            return false;
        }
        let child = sessions.children.get(session);
        let page_session = child.map_or(session, |child| child.page.as_str());
        if method == "Target.attachedToTarget" {
            let Some(id) = event["params"]["sessionId"].as_str() else {
                return false;
            };
            let info = &event["params"]["targetInfo"];
            let worker = match (info["type"].as_str(), info["targetId"].as_str()) {
                (Some("iframe"), _) => None,
                (Some("worker"), Some(id)) => Some(id.to_owned()),
                _ => return false,
            };
            // An adopted page can report its frames before registration.
            let page = page_session.to_owned();
            let child = Child {
                page,
                worker,
                ..Child::default()
            };
            sessions.children.insert(id.to_owned(), child);
            return false;
        }
        let Some(history) = sessions.pages.get(page_session).and_then(Weak::upgrade) else {
            return false;
        };
        if record_event {
            let Some(record) = Record::from_event(event, ConsoleArgs::Handles) else {
                return false;
            };
            let mut state = history.state.lock().unwrap();
            if let Some(child) = child {
                let document = state.document;
                let list = state.records(record.kind);
                let replay = !child.live && child.enabling > 0;
                if replay && list.cleared(record.key.timestamp.as_f64(), sessions.clock) {
                    return false;
                }
                match (&child.worker, record.kind) {
                    (None, _) => list.push(document, Some(session), record.payload),
                    (Some(target), Kind::Console) => state.worker_message(target, record.payload),
                    _ => {}
                }
            } else if state.live {
                state.append(record, None);
            } else if state.enabling > 0 {
                state.page_replay.push(record);
            }
        } else if child.is_none() {
            if method == "Inspector.targetCrashed" {
                sessions.stop(session, self.target_tracking_session.as_deref());
            } else if event["params"]["frame"]["parentId"].is_null() {
                history.state.lock().unwrap().commit();
            }
        }
        false
    }
}

fn closed(page: &PageInner) -> bool {
    page.has_ended()
        || page.lifecycle.is_closing_or_closed()
        || page.browser.lifecycle.is_closing_or_closed()
        || !page.browser.client.is_connected()
}

async fn reader(page: &PageInner, deadline: Instant) -> Option<String> {
    let history = &page.console_capture.history;
    let changed = {
        let client = &page.browser.client;
        let gate = client.retention_gate();
        let _guard = gate.lock_for_write()?;
        if closed(page) {
            return None;
        }
        let mut runtime = client.runtime_state.lock().unwrap();
        let state = history.state.lock().unwrap();
        if state.live {
            return None;
        }
        if let Some(session) = &state.reader {
            return Some(session.clone());
        }
        drop(state);
        runtime.attach_reader(page)?;
        history.changed.notified()
    };
    timeout_at(deadline, changed).await.ok()?;
    history.state.lock().unwrap().reader.clone()
}

enum Request {
    Read,
    Navigate,
    Clear(Kind),
}

async fn request_read(page: &PageInner, request: Request, deadline: Instant) -> Option<u64> {
    let session = reader(page, deadline).await;
    if session.is_none() && !matches!(request, Request::Clear(_)) {
        return None;
    }
    let client = &page.browser.client;
    let gate = client.retention_gate();
    let _guard = gate.lock_for_write()?;
    let mut runtime = client.runtime_state.lock().unwrap();
    let mut state = page.console_capture.history.state.lock().unwrap();
    if let Request::Clear(kind) = request {
        *state.records(kind) = Records {
            cleared_at: Some(Instant::now()),
            ..Records::default()
        };
    }
    let session = session?;
    if state.live || state.reader.as_ref() != Some(&session) {
        return None;
    }
    if state.bursts >= MAX_BURSTS {
        drop(state);
        let runtime = &mut *runtime;
        runtime
            .history_readers
            .retire(&session, runtime.target_tracking_session.as_deref());
        return None;
    }
    if matches!(request, Request::Read) && state.finished < state.abandoned {
        return Some(state.issued);
    }
    let number = state.issued + 1;
    drop(state);
    runtime.history_readers.queue(client, &session, number)?;
    let mut state = page.console_capture.history.state.lock().unwrap();
    state.issued = number;
    state.bursts += 1;
    if let Request::Clear(kind) = request {
        state.records(kind).clear_through = number;
    }
    Some(number)
}

pub(super) async fn prepare_navigation(page: &PageInner, timeout: Duration) {
    request_read(
        page,
        Request::Navigate,
        Instant::now() + timeout.min(ATTACH_TIMEOUT),
    )
    .await;
}

pub(super) async fn clear(page: &PageInner, kind: Kind) {
    request_read(page, Request::Clear(kind), Instant::now() + ATTACH_TIMEOUT).await;
}

struct ReadWait<'a> {
    history: &'a PageHistory,
    number: u64,
}

impl Drop for ReadWait<'_> {
    fn drop(&mut self) {
        let mut state = self.history.state.lock().unwrap();
        if self.number > state.finished {
            state.abandoned = state.abandoned.max(self.number);
        }
    }
}

fn has_dialog(page: &PageInner) -> bool {
    let sessions = {
        let log = page.browser.client.event_log.lock().unwrap();
        if log.active_dialogs.is_empty() {
            return false;
        }
        log.active_dialogs.keys().cloned().collect::<Vec<_>>()
    };
    let frames = page.frame_state.lock().unwrap();
    sessions.iter().any(|session| frames.owns_session(session))
}

pub(super) fn replay_world(page: &PageInner, document: u64) -> super::RwResult<super::World> {
    // The dispatcher commits the document and retires its worlds under this lock.
    let runtime = page.browser.client.runtime_state.lock().unwrap();
    if page.console_capture.history.state.lock().unwrap().document != document {
        return Err(super::RwError::ExecutionContextDestroyed);
    }
    let world = runtime.worlds.lock().unwrap().root(&page.session_id, None);
    Ok(world)
}

pub(super) async fn read(page: &PageInner, kind: Kind, all: bool) -> String {
    let history = &page.console_capture.history;
    let deadline = Instant::now() + READ_TIMEOUT;
    if !has_dialog(page) {
        if let Some(number) = request_read(page, Request::Read, deadline).await {
            let _wait = ReadWait { history, number };
            let _ = timeout_at(deadline, async {
                loop {
                    let changed = history.changed.notified();
                    if history.state.lock().unwrap().finished >= number || page.has_ended() {
                        break;
                    }
                    changed.await;
                }
            })
            .await;
        }
    }
    let entries = snapshot(history, kind, all);
    let values: Vec<_> = entries.iter().map(Arc::as_ref).collect();
    serde_json::to_string(&values).expect("history contains only JSON values")
}

fn snapshot(history: &PageHistory, kind: Kind, all: bool) -> Vec<Arc<Value>> {
    let mut state = history.state.lock().unwrap();
    let current = state.document;
    state
        .records(kind)
        .entries
        .iter()
        .filter(|(document, _, _)| all || *document == current)
        .map(|(_, _, payload)| Arc::clone(payload))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dispatch_cdp_payload_with_diagnostics, RustwrightNavigationHarness};

    const PAGE: &str = "page-session";
    const READER: &str = "reader";

    struct Browser(RustwrightNavigationHarness);

    impl Browser {
        fn new() -> Self {
            let browser = Self(RustwrightNavigationHarness::new(16));
            let client = browser.client();
            client.runtime_state.lock().unwrap().target_tracking_session = Some("private".into());
            register(browser.page());
            attach(browser.page());
            browser
        }

        fn page(&self) -> &PageInner {
            &self.0.page.inner
        }

        fn client(&self) -> &CdpClient {
            &self.page().browser.client
        }

        fn dispatch(&self, payload: Value) {
            let client = self.client();
            dispatch_cdp_payload_with_diagnostics(
                payload,
                Arc::clone(&client.pending),
                Arc::clone(&client.outstanding),
                client.events.clone(),
                Arc::clone(&client.event_log),
                Arc::clone(&client.traffic_log),
                Arc::clone(&client.runtime_state),
                None,
            );
        }

        fn attach(&mut self) {
            let command = self.0.next_command("Target.attachToTarget");
            assert_eq!(command["sessionId"], "private");
            assert_eq!(command["params"]["targetId"], self.page().target_id);
            self.dispatch(
                json!({"sessionId":"private","method":"Target.attachedToTarget",
                "params":{"sessionId":READER,"targetInfo":{"type":"page"}}}),
            );
            self.dispatch(json!({"id":command["id"],"result":{"sessionId":READER}}));
        }

        fn attached() -> Self {
            let mut browser = Self::new();
            attach(browser.page());
            browser.attach();
            attach(browser.page());
            assert!(browser.0.write_rx.try_recv().is_err());
            browser
        }

        fn batch(&mut self) -> [Value; 3] {
            let commands = [
                "Runtime.enable",
                "Runtime.disable",
                "Runtime.releaseObjectGroup",
            ]
            .map(|method| self.0.next_command(method));
            for command in &commands {
                assert_eq!(command["sessionId"], READER);
            }
            assert_eq!(commands[2]["params"]["objectGroup"], "console");
            commands
        }

        fn request(&mut self) -> [Value; 3] {
            let p = self.page();
            p.browser
                .block_on_raw(prepare_navigation(p, ATTACH_TIMEOUT));
            self.batch()
        }

        fn clear(&mut self) -> [Value; 3] {
            let page = self.page();
            page.browser.block_on_raw(clear(page, Kind::Console));
            self.batch()
        }

        fn commit(&self) {
            self.dispatch(json!({"sessionId":PAGE,"method":"Page.frameNavigated","params":{"frame":{"id":"main"}}}));
        }

        fn reply(&self, command: &Value) {
            self.dispatch(json!({"id":command["id"],"result":{}}));
        }

        fn finish(&self, commands: [Value; 3]) {
            for command in commands {
                self.reply(&command);
            }
        }

        fn runtime(&mut self, method: &str) -> Value {
            self.runtime_on(PAGE, method)
        }

        fn runtime_on(&mut self, session: &str, method: &str) -> Value {
            let command = self
                .client()
                .enqueue(method, json!({}), Some(session), READ_TIMEOUT);
            drop(command.unwrap());
            self.0.next_command(method)
        }

        fn message(&self, session: &str, time: u64) {
            self.dispatch(json!({"sessionId":session,"method":"Runtime.consoleAPICalled",
                "params":{"type":"log","timestamp":time,"args":[{"type":"undefined"},{"type":"object","value":null}]}}));
        }

        fn error(&self, session: &str, time: u64) {
            self.dispatch(
                json!({"sessionId":session,"method":"Runtime.exceptionThrown",
                "params":{"timestamp":time,"exceptionDetails":{"text":"same error"}}}),
            );
        }

        fn times(&self, kind: Kind, all: bool) -> Vec<u64> {
            let values = snapshot(&self.page().console_capture.history, kind, all);
            let timestamp = |v: &Arc<Value>| v["timestamp"].as_u64().unwrap();
            values.iter().map(timestamp).collect()
        }
    }

    #[test]
    fn overlapping_replays_publish_only_complete_reads_in_order() {
        let mut browser = Browser::attached();
        let first = browser.request();
        let second = browser.request();
        browser.message(READER, 3);
        browser.message(READER, 2);
        assert!(browser.times(Kind::Console, true).is_empty());
        browser.finish(first);
        assert_eq!(browser.times(Kind::Console, true), [3, 2]);
        for time in [2, 2, 1] {
            browser.message(READER, time);
        }
        browser.finish(second);
        assert_eq!(browser.times(Kind::Console, true), [3, 2, 1]);
    }

    #[test]
    fn only_explicit_reads_join_an_abandoned_read() {
        let mut browser = Browser::new();
        let page = Arc::clone(&browser.0.page.inner);
        page.browser.block_on_raw(async {
            let mut first = Box::pin(read(&page, Kind::Console, true));
            assert!(futures_util::poll!(&mut first).is_pending());
            browser.attach();
            assert!(browser.0.write_rx.try_recv().is_err());
            assert!(futures_util::poll!(&mut first).is_pending());
            let batch = browser.batch();
            browser.message(READER, 1);
            drop(first);
            let mut next = Box::pin(read(&page, Kind::Console, true));
            assert!(futures_util::poll!(&mut next).is_pending());
            assert!(browser.0.write_rx.try_recv().is_err());
            clear(&page, Kind::Console).await;
            let clearing = browser.batch();
            prepare_navigation(&page, ATTACH_TIMEOUT).await;
            let navigating = browser.batch();
            assert_eq!(page.console_capture.history.state.lock().unwrap().issued, 3);
            browser.finish(batch);
            assert_eq!(next.await, "[]");
            browser.message(READER, 2);
            browser.finish(clearing);
            browser.message(READER, 2);
            browser.message(READER, 3);
            browser.finish(navigating);
            assert_eq!(browser.times(Kind::Console, true), [3]);
        });
    }

    #[test]
    fn stalled_reader_retires_at_capacity() {
        let mut browser = Browser::attached();
        for _ in 0..MAX_BURSTS {
            browser.clear();
        }
        let page = browser.page();
        page.browser
            .block_on_raw(prepare_navigation(page, READ_TIMEOUT));
        let detach = browser.0.next_command("Target.detachFromTarget");
        assert_eq!(detach["params"]["sessionId"], READER);
        browser.reply(&detach);
        let runtime = browser.client().runtime_state.lock().unwrap();
        assert!(runtime.history_readers.pending.is_empty());
        assert!(runtime.history_readers.readers.is_empty());
    }

    #[test]
    fn disable_without_enable_discards_the_partial_replay() {
        let mut browser = Browser::attached();
        let [late, disable, _] = browser.request();
        browser.message(READER, 1);
        browser.reply(&disable);
        let detach = browser.0.next_command("Target.detachFromTarget");
        browser.reply(&detach);
        browser.reply(&late);
        assert!(browser.times(Kind::Console, true).is_empty());
        attach(browser.page());
        browser.attach();
        let retry = browser.request();
        browser.message(READER, 1);
        browser.finish(retry);
        assert_eq!(browser.times(Kind::Console, true), [1]);
    }

    #[test]
    fn clear_filters_only_replayed_child_records_of_its_kind() {
        let mut browser = Browser::attached();
        browser.dispatch(json!({"sessionId":PAGE,"method":"Target.attachedToTarget",
            "params":{"sessionId":"frame","targetInfo":{"type":"iframe"}}}));
        register_worker(browser.page(), "worker", "target");
        let clear = browser.clear();
        browser.finish(clear);
        let history = &browser.page().console_capture.history;
        let at = history.state.lock().unwrap().console.cleared_at.unwrap();
        browser
            .client()
            .runtime_state
            .lock()
            .unwrap()
            .history_readers
            .clock = Some((at, 100.0));
        let frame = browser.runtime_on("frame", "Runtime.enable");
        browser.message("frame", 100);
        browser.error("frame", 99);
        browser.message("frame", 101);
        browser.reply(&frame);
        browser.message("frame", 98);
        let worker = browser.runtime_on("worker", "Runtime.enable");
        browser.message("worker", 99);
        browser.message("worker", 102);
        browser.reply(&worker);
        assert_eq!(browser.times(Kind::Console, true), [101, 98, 102]);
        assert_eq!(browser.times(Kind::Error, true), [99]);
    }

    #[test]
    fn reader_ignores_live_events_between_replies() {
        let mut browser = Browser::attached();
        let [enable, disable, release] = browser.request();
        let next = browser.request();
        browser.reply(&enable);
        browser.message(READER, 1);
        browser.error(READER, 2);
        let history = &browser.page().console_capture.history;
        assert!(history.state.lock().unwrap().reader_replay.is_empty());
        browser.reply(&disable);
        browser.reply(&release);
        browser.message(READER, 3);
        browser.finish(next);
        assert_eq!(browser.times(Kind::Console, true), [3]);
    }

    #[test]
    fn each_kind_keeps_its_last_two_hundred_records() {
        let mut browser = Browser::attached();
        let batch = browser.request();
        for time in 0..202 {
            browser.message(READER, time);
            browser.error(READER, time);
        }
        browser.finish(batch);
        for kind in [Kind::Console, Kind::Error] {
            assert_eq!(browser.times(kind, true), (2..202).collect::<Vec<u64>>());
        }
    }

    #[test]
    fn page_replay_covers_pending_reads_even_after_disable() {
        let mut browser = Browser::attached();
        let first = browser.request();
        browser.error(READER, 1);
        browser.finish(first);
        let late = browser.request();
        browser.error(READER, 1);
        let enable = browser.runtime("Runtime.enable");
        browser.error(PAGE, 1);
        browser.message(PAGE, 2);
        assert!(browser.times(Kind::Console, true).is_empty());
        browser.reply(&enable);
        browser.error(PAGE, 3);
        let page = browser.page();
        let json = page.browser.block_on_raw(read(page, Kind::Console, false));
        assert!(json.contains("undefined null"));
        let disable = browser.runtime("Runtime.disable");
        browser.reply(&disable);
        browser.finish(late);
        assert_eq!(browser.times(Kind::Console, true), [2]);
        assert_eq!(browser.times(Kind::Error, true), [1, 3]);
    }

    #[test]
    fn reader_finishing_during_page_enable_does_not_duplicate_the_replay() {
        let mut browser = Browser::attached();
        let batch = browser.request();
        let enable = browser.runtime("Runtime.enable");
        browser.message(PAGE, 1);
        browser.message(READER, 1);
        browser.finish(batch);
        browser.message(PAGE, 2);
        browser.reply(&enable);
        browser.message(PAGE, 3);
        let second = browser.runtime("Runtime.enable");
        browser.message(PAGE, 4);
        assert_eq!(browser.times(Kind::Console, true), [1, 2, 3, 4]);
        browser.reply(&second);
    }

    #[test]
    fn clear_discards_unread_messages_but_keeps_errors() {
        let mut browser = Browser::attached();
        let first = browser.request();
        let clear_read = browser.clear();
        browser.message(READER, 1);
        browser.finish(first);
        browser.error(READER, 2);
        browser.message(READER, 3);
        browser.finish(clear_read);
        let next = browser.request();
        browser.message(READER, 3);
        browser.message(READER, 4);
        browser.finish(next);
        assert_eq!(browser.times(Kind::Console, true), [4]);
        assert_eq!(browser.times(Kind::Error, true), [2]);
    }

    #[test]
    fn only_main_document_commits_advance_the_filter() {
        let mut browser = Browser::attached();
        let read = browser.request();
        browser.message(READER, 1);
        browser.finish(read);
        browser.dispatch(json!({"sessionId":PAGE,"method":"Page.frameNavigated","params":{"frame":{"parentId":"main"}}}));
        browser.dispatch(json!({"sessionId":PAGE,"method":"Page.navigatedWithinDocument"}));
        assert_eq!(browser.times(Kind::Console, false), [1]);
        let pending = browser.request();
        browser.message(READER, 1);
        browser.message(READER, 2);
        browser.commit();
        assert_eq!(browser.times(Kind::Console, true), [1, 2]);
        browser.message(READER, 3);
        browser.finish(pending);
        assert_eq!(browser.times(Kind::Console, false), [3]);
        assert_eq!(browser.times(Kind::Console, true), [1, 2, 3]);
        let clear = browser.clear();
        browser.commit();
        browser.message(READER, 4);
        browser.finish(clear);
        assert_eq!(browser.times(Kind::Console, true), [4]);
    }

    #[test]
    fn late_attach_detaches_on_the_private_session() {
        let mut browser = Browser::new();
        browser.page().release_memory_buffers();
        browser.attach();
        let detach = browser.0.next_command("Target.detachFromTarget");
        assert_eq!(detach["sessionId"], "private");
        assert_eq!(detach["params"]["sessionId"], READER);
        browser.dispatch(json!({"id":detach["id"],"error":{"message":"already gone"}}));
        let client = browser.client();
        let runtime = client.runtime_state.lock().unwrap();
        assert!(runtime.history_readers.readers.is_empty());
        assert!(runtime.history_readers.pending.is_empty());
        drop(runtime);
        assert!(client.traffic_log.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn reader_events_are_private_and_session_loss_allows_retry() {
        let mut browser = Browser::new();
        let mut events = browser.client().subscribe();
        let mut targets = browser.client().attached_targets();
        browser.attach();
        let saved = browser.request();
        browser.message(READER, 1);
        browser.finish(saved);
        let unanswered = browser.clear();
        browser.message(READER, 1);
        browser.dispatch(json!({"sessionId":READER,"method":"Runtime.executionContextCreated"}));
        browser.dispatch(json!({"sessionId":"private","method":"Target.detachedFromTarget","params":{"sessionId":READER}}));
        assert!(browser.times(Kind::Console, true).is_empty());
        assert!(events.try_recv().is_err());
        assert!(targets.try_recv().is_err());
        assert!(browser.client().event_log.lock().unwrap().events.is_empty());
        let client = browser.client();
        assert!(client
            .runtime_state
            .lock()
            .unwrap()
            .history_readers
            .pending
            .is_empty());
        browser.finish(unanswered);
        assert!(client.traffic_log.lock().unwrap().entries.is_empty());
        let page = Arc::clone(&browser.0.page.inner);
        page.browser.block_on_raw(async {
            let mut read = Box::pin(read(&page, Kind::Console, true));
            assert!(futures_util::poll!(&mut read).is_pending());
            let client = &page.browser.client;
            set_media(&page, "print");
            set_offline(client, PAGE, true);
            browser.attach();
            let media = browser.0.next_command("Emulation.setEmulatedMedia");
            assert_eq!(media["sessionId"], READER);
            assert_eq!(media["params"], json!({"media": "print"}));
            let network = browser.0.next_command("Network.overrideNetworkState");
            assert_eq!(network["sessionId"], READER);
            let expected = json!({
                "offline": true, "latency": 0, "downloadThroughput": -1, "uploadThroughput": -1
            });
            assert_eq!(network["params"], expected);
            browser.dispatch(json!({"id":network["id"],"error":{"code":-32601}}));
            assert!(client.traffic_log.lock().unwrap().entries.is_empty());
            set_offline(client, PAGE, false);
            let online = browser.0.next_command("Network.overrideNetworkState");
            assert_eq!(online["sessionId"], READER);
            assert_eq!(online["params"]["offline"], false);
            assert!(futures_util::poll!(&mut read).is_pending());
            let retry = browser.batch();
            browser.message(READER, 1);
            browser.message(READER, 2);
            browser.finish(retry);
            read.await;
        });
        assert_eq!(browser.times(Kind::Console, true), [2]);
    }

    #[test]
    fn reload_can_read_after_a_crash_and_a_failed_attach() {
        let mut browser = Browser::attached();
        let _pending = browser.runtime("Runtime.enable");
        browser.message(PAGE, 1);
        browser.dispatch(json!({"sessionId":PAGE,"method":"Inspector.targetCrashed"}));
        let detach = browser.0.next_command("Target.detachFromTarget");
        browser.reply(&detach);
        browser.commit();
        let p = browser.page();
        p.browser
            .block_on_raw(prepare_navigation(p, Duration::ZERO));
        let failed = browser.0.next_command("Target.attachToTarget");
        browser.dispatch(json!({"id":failed["id"],"error":{"message":"target unavailable"}}));
        let enable = browser.runtime("Runtime.enable");
        browser.message(PAGE, 2);
        browser.reply(&enable);
        browser.message(PAGE, 3);
        assert_eq!(browser.times(Kind::Console, true), [2, 3]);
    }

    #[test]
    fn nested_frame_and_worker_records_merge_before_eviction() {
        let mut browser = Browser::attached();
        for (parent, id, kind) in [
            (PAGE, "outer", "iframe"),
            ("outer", "inner", "iframe"),
            ("inner", "worker", "worker"),
        ] {
            browser.dispatch(
                json!({"sessionId":parent, "method":"Target.attachedToTarget",
                "params":{"sessionId":id,"targetInfo":{"type":kind,"targetId":id}}}),
            );
        }
        browser.message("inner", 202);
        browser.error("inner", 2);
        browser.message("worker", 201);
        browser.dispatch(json!({"sessionId":"outer","method":"Target.detachedFromTarget","params":{"sessionId":"inner"}}));
        browser.message("inner", 203);
        let batch = browser.request();
        for time in 1..=200 {
            browser.message(READER, time);
        }
        browser.error(READER, 1);
        browser.finish(batch);
        assert_eq!(
            browser.times(Kind::Console, false),
            (3..=202).collect::<Vec<u64>>()
        );
        assert_eq!(browser.times(Kind::Error, false), [1, 2]);
    }

    #[test]
    fn worker_messages_do_not_move_the_page_replay_cursor() {
        let mut browser = Browser::attached();
        let batch = browser.request();
        browser.message(READER, 1);
        browser.finish(batch);
        register_worker(browser.page(), "worker", "target");
        register_worker(browser.page(), "other", "target");
        browser.message("worker", 2);
        browser.message("other", 2);
        assert_eq!(worker_sessions(browser.page()), ["worker"]);
        let next = browser.request();
        browser.message(READER, 1);
        browser.finish(next);
        let messages = snapshot(&browser.page().console_capture.history, Kind::Console, true);
        assert_eq!(messages[0]["text"], "undefined null");
        assert_eq!(
            messages[0]["args"][0]["__rustwright_cdp_remote_object__"]["type"],
            "undefined"
        );
        assert!(messages[0]["args"][1].is_null());
        assert_eq!(messages[1]["session_id"], "worker");
        assert_eq!(browser.times(Kind::Console, true), [1, 2]);
    }
}
