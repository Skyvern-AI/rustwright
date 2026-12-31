use super::*;
use crate::{py_err, url_glob::UrlGlob, BrowserInner, RwError};
use pyo3::prelude::*;
use std::sync::Mutex;
use tokio::task::JoinHandle;

#[pyclass(name = "_HarRecording")]
pub(crate) struct Recording {
    browser: Arc<BrowserInner>,
    tx: mpsc::WeakUnboundedSender<Event>,
    job: Mutex<Option<JoinHandle<RwResult<Output>>>>,
    output: Mutex<Option<Output>>,
}

pub(crate) fn start(
    browser: &Arc<BrowserInner>,
    options: &str,
    context: Option<String>,
    page: Option<String>,
    regex: Option<Py<PyAny>>,
) -> PyResult<Recording> {
    let mut opts: Options = serde_json::from_str(options).map_err(|e| py_err(e.into()))?;
    opts.no_frames =
        std::env::var_os("PLAYWRIGHT_HAR_NO_WEBSOCKET_FRAMES").is_some_and(|v| !v.is_empty());
    let glob = opts
        .glob
        .as_deref()
        .map(|s| UrlGlob::new(s, opts.base.as_deref(), false))
        .transpose()
        .map_err(|e| py_err(RwError::Message(e.to_string())))?;
    let filter = regex.map(|regex| {
        Arc::new(move |url: &str| {
            Python::attach(|py| {
                regex
                    .bind(py)
                    .call_method1("search", (url,))
                    .is_ok_and(|m| !m.is_none())
            })
        }) as Filter
    });
    let filter =
        filter.or_else(|| glob.map(|g| Arc::new(move |url: &str| g.is_match(url)) as Filter));
    let spool = Arc::new(
        browser
            .block_on(async { Spool::new().await.map_err(RwError::Io) })
            .map_err(py_err)?,
    );
    let (tx, rx) = mpsc::unbounded_channel();
    let (cutoff, stop) = watch::channel(u64::MAX);
    let weak = tx.downgrade();
    let mut sub = Subscription {
        context,
        page,
        pages: HashMap::new(),
        sockets: HashMap::new(),
        full: opts.full,
        tx,
        cutoff,
        spool: spool.clone(),
    };
    {
        let mut log = browser.client.event_log.lock().unwrap();
        for (id, frame) in log.documents.har_pages(&sub.context) {
            sub.add_page(&id, &frame);
        }
        log.network.har.0.push(sub);
    }
    let job = browser.runtime.spawn(run(
        browser.client.clone(),
        browser.identity.version.clone(),
        opts,
        filter,
        rx,
        stop,
        spool,
    ));
    Ok(Recording {
        browser: browser.clone(),
        tx: weak,
        job: Mutex::new(Some(job)),
        output: Mutex::new(None),
    })
}

impl Recording {
    fn unsubscribe(&self) {
        let Some(tx) = self.tx.upgrade() else { return };
        let mut log = self.browser.client.event_log.lock().unwrap();
        let seq = log.next_seq;
        log.network.har.0.retain(|sub| {
            if !sub.tx.same_channel(&tx) {
                return true;
            }
            sub.cutoff.send_replace(seq);
            false
        });
        if log.network.har.is_empty() {
            log.network.sockets = Default::default();
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.unsubscribe();
        if let Some(job) = self.job.lock().unwrap().take() {
            job.abort();
        }
    }
}

#[pymethods]
impl Recording {
    fn stop(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| {
            self.unsubscribe();
            let mut output = self.output.lock().unwrap();
            if let Some(job) = self.job.lock().unwrap().take() {
                *output = Some(
                    self.browser
                        .block_on_raw(job)
                        .map_err(|e| RwError::Message(e.to_string()))??,
                );
            }
            if let Some(files) = output.as_ref() {
                self.browser.block_on_raw(files.publish())?;
                *output = None;
            }
            Ok(())
        })
        .map_err(|error| match error {
            RwError::Io(e) => {
                pyo3::exceptions::PyOSError::new_err((e.raw_os_error(), e.to_string()))
            }
            other => py_err(other),
        })
    }
}
