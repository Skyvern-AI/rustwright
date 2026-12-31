mod content;
pub(crate) mod entry;
mod headers;
pub(crate) mod replay;
mod socket;
use crate::network::socket::Update;

#[cfg(feature = "python")]
mod binding;
#[cfg(feature = "python")]
pub(crate) use binding::{start, Recording};
pub(crate) use content::Body;

use crate::network::record::{Handle, Owner};
use crate::recording::archive::Archive;
use crate::recording::files::{Sealed, Spool};
use crate::{utility_context, CdpClient, OperationDeadline, RwResult};
use serde_json::{json, Value};
#[cfg(feature = "python")]
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
#[cfg(feature = "python")]
use tokio::{sync::Semaphore, task::JoinSet};

#[derive(serde::Deserialize)]
struct Options {
    path: PathBuf,
    prefix: String,
    content: String,
    full: bool,
    zip: bool,
    #[serde(skip)]
    no_frames: bool,
    glob: Option<String>,
    base: Option<String>,
}

#[derive(Default)]
pub(crate) struct Registry(Vec<Subscription>);

struct Subscription {
    context: Option<String>,
    page: Option<String>,
    pages: HashMap<String, String>,
    full: bool,
    tx: mpsc::UnboundedSender<Event>,
    cutoff: watch::Sender<u64>,
    sockets: HashMap<u64, mpsc::UnboundedSender<Arc<Update>>>,
    spool: Arc<Spool>,
}

enum Event {
    Page(String, i64),
    Lifecycle(String, String, u64),
    Request(Handle, i64),
    Socket(u64, Arc<Update>, mpsc::UnboundedReceiver<Arc<Update>>, i64),
}

impl Subscription {
    fn add_page(&mut self, id: &str, frame: &str) {
        if self.page.as_deref().is_some_and(|p| p != id) {
            return;
        }
        self.pages.insert(id.into(), frame.into());
        if self.full {
            let _ = self.tx.send(Event::Page(id.into(), headers::now()));
        }
    }

    fn accepts(&self, owner: &Owner) -> bool {
        match &owner.service_worker {
            Some((_, ctx)) => self.page.is_none() && self.context.as_deref() == ctx.as_deref(),
            None => self.pages.contains_key(&*owner.page),
        }
    }
}

impl Registry {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn page(&mut self, context: &Option<String>, id: &str, frame: &str) {
        for sub in &mut self.0 {
            if &sub.context == context {
                sub.add_page(id, frame);
            }
        }
    }

    pub(crate) fn lifecycle(&self, id: &str, seq: u64) {
        for sub in &self.0 {
            if let Some(frame) = sub.pages.get(id).filter(|_| sub.full) {
                let _ = sub.tx.send(Event::Lifecycle(id.into(), frame.clone(), seq));
            }
        }
    }

    pub(crate) fn admit(&self, owner: &Owner, handle: &Handle) -> Option<Arc<Body>> {
        let mut body = None;
        for sub in &self.0 {
            if sub.accepts(owner) {
                body.get_or_insert_with(|| Body::new(&sub.spool));
                let _ = sub.tx.send(Event::Request(handle.clone(), headers::now()));
            }
        }
        body
    }
}

struct Page {
    id: String,
    start: i64,
    seq: u64,
    info: Value,
}

impl Page {
    fn render(self) -> Value {
        let offset = |k: &str| {
            self.info[k]
                .as_i64()
                .filter(|t| *t >= self.start)
                .map_or(-1, |t| t - self.start)
        };
        json!({"id":format!("page@{}",self.id),"startedDateTime":headers::iso(self.start),
            "title":self.info["title"].as_str().unwrap_or_default(),
            "pageTimings":{"onContentLoad":offset("dom"),"onLoad":offset("load")}})
    }
}

async fn page_info(client: &CdpClient, id: &str, frame: &str) -> RwResult<Value> {
    let deadline = OperationDeadline::new(Duration::from_secs(1));
    let (world, context) = utility_context(client, id, frame, deadline).await?;
    let params = json!({
        "contextId":context,"returnByValue":true,
        "expression":"({title:document.title,dom:performance.timing.domContentLoadedEventStart,load:performance.timing.loadEventStart})"
    });
    let command = client.send("Runtime.evaluate", params, Some(id), deadline.remaining()?);
    let mut result = world.until_retired(command).await?;
    Ok(result["result"]["value"].take())
}

struct Output {
    options: Arc<Options>,
    document: Sealed,
    files: content::Files,
}

impl Output {
    async fn publish(&self) -> RwResult<()> {
        let path = &self.options.path;
        if self.options.zip {
            let mut files = self.files.clone();
            files.insert("har.har".into(), self.document.clone());
            Archive::default().publish(path.clone(), files).await?;
        } else {
            let dir = path.with_file_name(&self.options.prefix);
            for (name, file) in &self.files {
                file.publish(dir.join(name)).await?;
            }
            self.document.publish(path.clone()).await?;
        }
        Ok(())
    }
}

enum Done {
    Entry(u64, Sealed, content::Files),
    Page(String, u64, Value),
    Skip,
}

type Filter = Arc<dyn Fn(&str) -> bool + Send + Sync>;

#[cfg(feature = "python")]
async fn run(
    client: Arc<CdpClient>,
    version: String,
    options: Options,
    filter: Option<Filter>,
    mut events: mpsc::UnboundedReceiver<Event>,
    stop: watch::Receiver<u64>,
    spool: Arc<Spool>,
) -> RwResult<Output> {
    let opts = Arc::new(options);
    let mut pages = Vec::<Page>::new();
    let mut jobs = JoinSet::<RwResult<Done>>::new();
    let mut entries = BTreeMap::new();
    let mut files = content::Files::new();
    let limit = Arc::new(Semaphore::new(8));
    let mut active = true;
    while active || !jobs.is_empty() {
        tokio::select! {
            event = events.recv(), if active => match event {
                None => active = false,
                Some(Event::Page(id, start)) => pages.push(Page { id, start, seq: 0, info: Value::Null }),
                Some(Event::Lifecycle(id, frame, seq)) => {
                    let client = client.clone();
                    jobs.spawn(async move {
                        let info = page_info(&client, &id, &frame).await.unwrap_or_default();
                        Ok(Done::Page(id, seq, info))
                    });
                }
                Some(Event::Socket(id, created, rx, start)) => {
                    jobs.spawn(socket::record(id, start, created, rx, opts.clone(), spool.clone(), filter.clone()));
                }
                Some(Event::Request(handle, start)) => {
                    let spool = spool.clone();
                    let (opts, filter) = (opts.clone(), filter.clone());
                    let (client, limit, stop) = (client.clone(), limit.clone(), stop.clone());
                    jobs.spawn(async move {
                        if let Some(filter) = filter {
                            let url = handle.url();
                            if !tokio::task::spawn_blocking(move || filter(&url)).await.unwrap_or(false) {
                                return Ok(Done::Skip);
                            }
                        }
                        handle.ready(stop.clone(), false).await;
                        let permit = limit.acquire().await.unwrap();
                        let body = if opts.full || opts.content != "omit" {
                            handle.recorded_body(&client, stop.clone()).await?
                        } else { None };
                        drop(permit);
                        handle.ready(stop.clone(), true).await;
                        let _encode = limit.acquire().await.unwrap();
                        let cutoff = *stop.borrow();
                        let request = handle.har_request(cutoff);
                        let mut files = content::Files::new();
                        let value = request.render(&handle.page, &opts, start, body, &spool, &mut files).await?;
                        let bytes = tokio::task::spawn_blocking(move || serde_json::to_vec(&value))
                            .await.map_err(std::io::Error::other)??;
                        let row = content::save(&spool, bytes).await?;
                        Ok(Done::Entry(handle.id, row, files))
                    });
                }
            },
            job = jobs.join_next(), if !jobs.is_empty() => match job.unwrap().map_err(std::io::Error::other)?? {
                Done::Entry(id, row, blobs) => {
                    entries.insert(id, row);
                    files.extend(blobs);
                }
                Done::Page(id, seq, info) => {
                    if let Some(page) = pages.iter_mut().find(|p| p.id == id && p.seq <= seq && info.is_object()) {
                        page.seq = seq;
                        page.info = info;
                    }
                }
                Done::Skip => {}
            }
        }
    }
    let mut log = json!({"version":"1.2","creator":{"name":"Rustwright","version":env!("CARGO_PKG_VERSION")},
        "browser":{"name":"chromium","version":version}});
    if !pages.is_empty() {
        log["pages"] = Value::Array(pages.into_iter().map(Page::render).collect());
    }
    // Leave the entries array open while copying the sealed rows in admission order.
    let mut header = br#"{"log":"#.to_vec();
    serde_json::to_writer(&mut header, &log)?;
    header.pop();
    header.extend_from_slice(br#","entries":["#);
    let mut file = spool.entry().await?;
    file.append(header).await?;
    file.append_files(entries.into_values().collect(), b',')
        .await?;
    file.append(b"]}}".to_vec()).await?;
    Ok(Output {
        options: opts,
        document: file.seal(),
        files,
    })
}
