use super::{Identity, Options, Request, RequestBody, RequestContext, RequestQuery, Response};
use crate::{
    endpoint::Environment, py_err, python_future_on, run_blocking_detached, PyBrowserContext,
    PyCookieJar, PyPage, RwError,
};
use pyo3::{
    prelude::*,
    types::{PyBytes, PyDict, PyModule, PyString, PyTuple},
    IntoPyObjectExt,
};
use rustls::RootCertStore;
use rustls_pki_types::CertificateDer;
use serde_json::json;
use std::{
    io,
    sync::{Arc, Mutex},
};
use tokio::runtime::Runtime;

fn certificate_call<T>(load: impl FnOnce(Python<'_>) -> PyResult<T>) -> io::Result<T> {
    let closed = || io::Error::other("Python runtime closed");
    let _activity = crate::PythonSettlementActivity::begin().ok_or_else(closed)?;
    Python::try_attach(|py| load(py).map_err(|e| io::Error::other(e.value(py).to_string())))
        .ok_or_else(closed)?
}

pub(crate) fn roots() -> io::Result<RootCertStore> {
    static ROOTS: Mutex<Option<RootCertStore>> = Mutex::new(None);
    let mut cached = ROOTS.lock().unwrap();
    if let Some(roots) = cached.as_ref() {
        return Ok(roots.clone());
    }
    let certs: Vec<Vec<u8>> = certificate_call(|py| {
        let context = PyModule::import(py, "ssl")?.call_method0("create_default_context")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("binary_form", true)?;
        context
            .call_method("get_ca_certs", (), Some(&kwargs))?
            .extract()
    })?;
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(certs.into_iter().map(CertificateDer::from));
    *cached = Some(roots.clone());
    Ok(roots)
}

fn standalone_runtime() -> PyResult<&'static Runtime> {
    static CURRENT: Mutex<Option<(u32, &'static Runtime)>> = Mutex::new(None);
    let mut slot = CURRENT.lock().unwrap();
    let pid = std::process::id();
    if let Some((owner, rt)) = *slot {
        if owner == pid {
            return Ok(rt);
        }
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()?;
    // After fork the child must never drop the parent's thread pool.
    let rt: &'static Runtime = Box::leak(Box::new(runtime));
    *slot = Some((pid, rt));
    Ok(rt)
}

#[pyclass(name = "_RequestContext")]
pub(crate) struct PyContext(Arc<RequestContext>, Option<super::ProxySelector>);

#[pyclass(name = "_RequestResponse")]
pub(crate) struct PyResponse(Arc<super::engine::Body>);

#[pymethods]
impl PyResponse {
    fn body<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyBytes>> {
        self.0.body().map(|bytes| PyBytes::new(py, &bytes))
    }
    fn dispose(&self) {
        self.0.dispose();
    }
}

fn wrap(py: Python<'_>, result: Response) -> PyResult<Py<PyAny>> {
    let h = &result.hop;
    let info = json!({
        "url": h.url, "status": h.status, "status_text": h.reason, "headers": h.headers,
        "log": result.log, "timing": h.meta.timing, "security": h.meta.security,
        "server": {"ipAddress": h.meta.peer.ip().to_string(), "port": h.meta.peer.port()}
    });
    (info.to_string(), Py::new(py, PyResponse(result.data))?).into_py_any(py)
}

#[pymethods]
impl PyContext {
    #[staticmethod]
    fn validate_client_certificate(cert: &[u8], key: &[u8]) -> PyResult<()> {
        crate::http::client_certificate(&rustls::crypto::ring::default_provider(), cert, key)
            .map(|_| ())
            .map_err(|e| py_err(e.into()))
    }

    #[new]
    #[pyo3(signature = (options, environment, browser, jar, certificates))]
    fn new(
        options: &str,
        environment: PyRef<'_, Environment>,
        browser: Option<PyRef<'_, PyBrowserContext>>,
        jar: Option<PyRef<'_, PyCookieJar>>,
        certificates: Vec<(String, Py<PyAny>)>,
    ) -> PyResult<Self> {
        let mut options: Options = serde_json::from_str(options)
            .map_err(RwError::from)
            .map_err(py_err)?;
        options.ignore_https_errors |= environment.trust.node_insecure;
        let mut identities = Vec::<Identity>::new();
        for (origin, load) in certificates {
            identities.push((
                origin,
                Arc::new(move || certificate_call(|py| load.bind(py).call0()?.extract())),
            ));
        }
        // The browser certificate relay follows the driver environment. Ordinary API calls
        // use only their configured proxy, including on redirects.
        let mut route_proxy: Option<super::ProxySelector> = None;
        if browser.is_some() && !identities.is_empty() {
            let env = (*environment).clone();
            route_proxy = Some(Arc::new(move |url| {
                env.proxy(url).map(|server| super::ProxyOptions {
                    server: server.to_owned(),
                    ..Default::default()
                })
            }));
        }
        let mut inner = RequestContext::new(options, environment.trust.clone(), identities);
        inner.browser = browser.map(|c| c.inner.clone());
        if let Some(jar) = jar {
            inner.jar = jar.jar.clone();
        }
        Ok(Self(Arc::new(inner), route_proxy))
    }

    #[pyo3(signature = (reason=None))]
    fn dispose(&self, reason: Option<String>) {
        self.0.dispose(reason);
    }

    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (method, url, query, headers, body, timeout_ms, fail, insecure, redirects, retries, asynchronous, page))]
    fn fetch(
        &self,
        py: Python<'_>,
        method: String,
        url: String,
        query: Option<&Bound<'_, PyAny>>,
        headers: super::Headers,
        body: Option<&Bound<'_, PyAny>>,
        timeout_ms: f64,
        fail: Option<bool>,
        insecure: Option<bool>,
        redirects: Option<usize>,
        retries: usize,
        asynchronous: bool,
        page: Option<PyRef<'_, PyPage>>,
    ) -> PyResult<Py<PyAny>> {
        let query = match query {
            None => RequestQuery::None,
            Some(q) if q.is_instance_of::<PyString>() => RequestQuery::Encoded(q.extract()?),
            Some(q) => RequestQuery::Pairs(q.extract()?),
        };
        let body = match body {
            None => RequestBody::None,
            Some(b) if b.is_instance_of::<PyString>() => RequestBody::Json(b.extract()?),
            Some(b) if b.is_instance_of::<PyBytes>() => {
                RequestBody::Bytes(b.extract::<&[u8]>()?.to_vec())
            }
            Some(b) if b.is_instance_of::<PyTuple>() => RequestBody::Multipart(b.extract()?),
            Some(b) => RequestBody::Form(b.extract()?),
        };
        let request = Request {
            method,
            url,
            query,
            headers,
            body,
            timeout_ms: Some(timeout_ms),
            fail_on_status_code: fail,
            ignore_https_errors: insecure,
            max_redirects: redirects,
            max_retries: retries,
            fallback_proxy: if page.is_some() { self.1.clone() } else { None },
        };
        let runtime = match &self.0.browser {
            Some(c) => &*c.browser.runtime,
            None => standalone_runtime()?,
        };
        let context = self.0.clone();
        let page = page.map(|p| p.inner.clone());
        let operation = async move {
            let result = context.fetch(request);
            let route = page.is_some();
            let result = match page {
                Some(page) => page.until_closed(result).await,
                None => result.await,
            };
            result.map_err(|e| match e {
                RwError::Disconnected | RwError::Closed => {
                    RwError::ClosedWithReason("Request context disposed.".into())
                }
                RwError::Io(e) if route => RwError::Message(format!("route.fetch() failed: {e}")),
                other => other,
            })
        };
        if asynchronous {
            let client = match &self.0.browser {
                Some(ctx) => crate::delivery::async_client(&ctx.browser.client)?,
                None => None,
            };
            python_future_on(py, client, runtime.handle().clone(), operation, wrap)
        } else {
            wrap(
                py,
                run_blocking_detached(runtime, operation).map_err(py_err)?,
            )
        }
    }
}
