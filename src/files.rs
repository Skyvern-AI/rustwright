use super::*;

const LIMIT: u64 = 50 * 1024 * 1024;

pub(super) struct Chooser<'a> {
    pub session: &'a str,
    pub frame: &'a str,
    pub backend: u64,
}

struct Upload {
    paths: Vec<PathBuf>,
    directory: bool,
    payloads: Vec<Value>,
}

// Remote transports can replace this decision with staging on the browser host.
fn browser_can_read_paths(browser: &BrowserInner) -> bool {
    browser.owned
        || url::Url::parse(&browser.ws_endpoint).is_ok_and(|url| match url.host() {
            Some(url::Host::Domain("localhost")) => true,
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        })
}

fn prepare(items: Vec<Value>, local: bool, drop: bool) -> RwResult<Upload> {
    let count = items.iter().filter(|item| item["path"].is_string()).count();
    if count != 0 && count != items.len() {
        return Err(RwError::Message(
            "File paths cannot be mixed with buffers".into(),
        ));
    }
    let mut paths = Vec::new();
    let mut payloads = Vec::new();
    let mut directories = 0;
    let mut total = 0u64;
    for item in &items {
        if let Some(path) = item["path"].as_str() {
            let path = std::path::absolute(path)?;
            let meta = fs::metadata(&path).map_err(|source| file_error(&path, source))?;
            directories += usize::from(meta.is_dir());
            total = total.saturating_add(meta.len());
            paths.push(path);
        } else if let Some(data) = item["buffer"].as_str() {
            total = total.saturating_add(
                (data.len() / 4 * 3)
                    .saturating_sub(data.bytes().rev().take_while(|&c| c == b'=').count().min(2))
                    as u64,
            );
        }
    }
    if directories > 1 {
        return Err(RwError::Message(
            "Multiple directories are not supported".into(),
        ));
    }
    if directories == 1 {
        if paths.len() != 1 {
            return Err(RwError::Message(
                "File paths must be all files or a single directory".into(),
            ));
        }
        if drop {
            return Err(RwError::Message(
                "Dropping a directory is not supported — pass individual files.".into(),
            ));
        }
        if !local {
            return Err(RwError::Message(
                "Directory uploads require file staging on the remote browser.".into(),
            ));
        }
    }
    if paths.is_empty() {
        if total >= LIMIT {
            return Err(RwError::Message("Cannot set buffer larger than 50Mb, please write it to a file and pass its path instead.".into()));
        }
        payloads = items;
    } else if !local || drop {
        if total >= LIMIT {
            return Err(RwError::Message(
                "File transfers of 50 MiB or more require browser-side file staging.".into(),
            ));
        }
        let mut remaining = LIMIT;
        for (path, item) in paths.drain(..).zip(items) {
            let file = fs::File::open(&path).map_err(|source| file_error(&path, source))?;
            let modified = file
                .metadata()?
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let mut bytes = Vec::new();
            file.take(remaining).read_to_end(&mut bytes)?;
            remaining -= bytes.len() as u64;
            if remaining == 0 {
                return Err(RwError::Message(
                    "File transfer exceeds the 50 MiB limit.".into(),
                ));
            }
            payloads.push(json!({"name":path.file_name().unwrap_or_default().to_string_lossy(),"mimeType":item["mimeType"],"lastModified":modified,"buffer":base64::engine::general_purpose::STANDARD.encode(bytes)}));
        }
    }
    Ok(Upload {
        paths,
        directory: directories == 1,
        payloads,
    })
}

#[derive(Debug, Error)]
#[error("Failed to read {path}: {source}")]
pub(super) struct ReadError {
    pub path: String,
    pub source: std::io::Error,
}

fn file_error(path: &Path, source: std::io::Error) -> RwError {
    RwError::Io(std::io::Error::new(
        source.kind(),
        ReadError {
            path: path.to_string_lossy().into_owned(),
            source,
        },
    ))
}

const TRANSFER: &str = r#"
const transfer = new DataTransfer();
for (const file of options.payloads) {
    const raw = atob(file.buffer), bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    transfer.items.add(new File([bytes], file.name, {
        type: file.mimeType || 'application/octet-stream', lastModified: file.lastModified ?? undefined
    }));
}
"#;

const INPUT: &str = r#"function(options) {
    let input = this;
    if (input.nodeType !== 1) input = input.parentElement;
    if (!input?.matches('input,textarea,select,button,[role=button],[role=checkbox],[role=radio]') && !input?.isContentEditable)
        input = input?.closest('label')?.control || input;
    if (!(input instanceof HTMLInputElement)) throw new Error('Node is not an HTMLInputElement');
    if (options.multiple && !input.multiple && !input.webkitdirectory)
        throw new Error('Non-multiple file input can only accept single file');
    if (options.directory && !input.webkitdirectory)
        throw new Error('File input does not support directories, pass individual files instead');
    if (!options.directory && input.webkitdirectory)
        throw new Error('[webkitdirectory] input requires passing a path to a directory');
    if (input.type !== 'file') throw new Error('Not an input[type=file] element');
    if (options.paths) return input;
    __TRANSFER__
    input.files = transfer.files;
    input.dispatchEvent(new Event('input', {bubbles:true, composed:true}));
    input.dispatchEvent(new Event('change', {bubbles:true}));
}"#;

const DIRECTORY: &str = r#"function(ms) {
    let complete;
    const ready = new Promise(resolve => complete = resolve);
    const done = () => { clearTimeout(timer); complete(); };
    const timer = setTimeout(() => this.removeEventListener('input', done), ms);
    this.addEventListener('input', done, {once:true});
    return ready;
}"#;

const DROP: &str = r#"function(options) {
    if (!this.isConnected) throw new Error('Element is not attached to the DOM');
    __TRANSFER__
    for (const [type, value] of options.data) transfer.setData(type, value);
    const fire = type => this.dispatchEvent(new DragEvent(type, {
        dataTransfer:transfer, clientX:options.x, clientY:options.y,
        bubbles:true, composed:true, cancelable:true
    }));
    fire('dragenter');
    if (fire('dragover')) {
        fire('dragleave');
        throw new Error('Drop target did not accept the drop — its dragover handler did not call preventDefault()');
    }
    fire('drop');
}"#;

async fn mutate(
    client: &CdpClient,
    session: &str,
    method: &str,
    params: Value,
    deadline: OperationDeadline,
) -> RwResult<Value> {
    let outcome = client
        .send_with_write_status(method, params, Some(session), deadline.remaining()?)
        .await;
    outcome.result.map_err(|error| {
        if outcome.write_status == TransportWriteStatus::NotWritten
            || matches!(error, RwError::Cdp { .. })
        {
            return error;
        }
        let mut metadata = classify_tracked_input_failure(outcome.write_status, &error);
        metadata.kind = Some(FailureKind::UnknownOutcome);
        metadata.retryable = Some(false);
        RwError::ActionFailure(ActionFailureError::new(error, metadata))
    })
}

async fn call(
    temp: &mut TemporaryObjects<'_>,
    node: &Value,
    script: &str,
    options: Value,
    deadline: OperationDeadline,
) -> RwResult<Value> {
    let params = json!({"objectId":node["objectId"],"functionDeclaration":script.replace("__TRANSFER__",TRANSFER),
        "arguments":[{"value":options}],"objectGroup":temp.group(),"userGesture":true});
    let reply = if script == DROP || (script == INPUT && options["paths"] == false) {
        mutate(
            temp.client,
            temp.session,
            "Runtime.callFunctionOn",
            params,
            deadline,
        )
        .await?
    } else {
        temp.client
            .send(
                "Runtime.callFunctionOn",
                params,
                Some(temp.session),
                deadline.remaining()?,
            )
            .await?
    };
    Ok(check_evaluation_reply(temp.client, temp.session, &reply, ExceptionStack::Raw)?.clone())
}

async fn assign(
    temp: &mut TemporaryObjects<'_>,
    node: &Value,
    upload: Upload,
    deadline: OperationDeadline,
) -> RwResult<()> {
    let options = json!({"multiple":upload.paths.len()>1 || upload.payloads.len()>1,"directory":upload.directory,
        "paths":!upload.paths.is_empty(),"payloads":upload.payloads});
    let input = call(temp, node, INPUT, options, deadline).await?;
    if upload.paths.is_empty() {
        return Ok(());
    }
    let ready = if upload.directory {
        Some(
            call(
                temp,
                &input,
                DIRECTORY,
                json!(duration_millis_u64(deadline.remaining()?)),
                deadline,
            )
            .await?,
        )
    } else {
        None
    };
    let client = temp.client;
    let session = Some(temp.session);
    let params = json!({"objectId":input["objectId"],"files":upload.paths});
    mutate(
        client,
        temp.session,
        "DOM.setFileInputFiles",
        params,
        deadline,
    )
    .await?;
    if let Some(promise) = ready {
        let reply = client
            .send(
                "Runtime.awaitPromise",
                json!({"promiseObjectId":promise["objectId"],"returnByValue":true}),
                session,
                deadline.remaining()?,
            )
            .await?;
        check_evaluation_reply(client, temp.session, &reply, ExceptionStack::Raw)?;
    }
    Ok(())
}

pub(super) async fn run(
    page: &Arc<PageInner>,
    compiled: Option<Arc<Compiled>>,
    strict: bool,
    chooser: Option<Chooser<'_>>,
    items: Vec<Value>,
    drop: Option<Value>,
    deadline: OperationDeadline,
    cancel: Option<CancelToken>,
) -> RwResult<()> {
    let local = browser_can_read_paths(&page.browser);
    let dropping = drop.is_some();
    let upload = cancelable(cancel.clone(), async {
        tokio::time::timeout_at(
            deadline.at,
            tokio::task::spawn_blocking(move || prepare(items, local, dropping)),
        )
        .await
        .map_err(|_| locator_wait_timeout(deadline.timeout))?
        .map_err(|e| RwError::Message(e.to_string()))?
    })
    .await?;
    let client = &page.browser.client;
    if let Some(chooser) = chooser {
        page.check_route(chooser.session)?;
        let route = page
            .resolve_frame(Some(chooser.frame), deadline, false)
            .await?;
        if route.session_id != chooser.session {
            return Err(RwError::FrameDetached);
        }
        let (_, context) = execution_context_for_locator_resolution(page, &route, deadline).await?;
        let mut temp = TemporaryObjects::new(client, chooser.session);
        let params = json!({"backendNodeId":chooser.backend,"executionContextId":context,"objectGroup":temp.group()});
        let reply = client
            .send(
                "DOM.resolveNode",
                params,
                Some(chooser.session),
                deadline.remaining()?,
            )
            .await?;
        route.check(page)?;
        return dispatch_committed_physical_action(
            cancel.as_ref(),
            assign(&mut temp, &reply["object"], upload, deadline),
        )
        .await;
    }
    let compiled = compiled.ok_or(RwError::LocatorMissing)?;
    if let Some(options) = drop {
        if upload.payloads.is_empty() && options["data"].as_array().is_none_or(Vec::is_empty) {
            return Err(RwError::Message(
                "At least one of \"files\" or \"data\" must be provided.".into(),
            ));
        }
        let plan = input::drag::plan(
            compiled,
            strict,
            &options["position"],
            false,
            deadline.remaining()?,
        )?;
        let (pin, [x, y], _lock) =
            actions::prepare_point(page, plan, false, cancel.clone()).await?;
        let session = &pin.resolution.session_id;
        let mut temp = TemporaryObjects::new(client, session);
        let remote = pin.node(deadline).await?;
        temp.one_off = remote["objectId"].as_str().map(str::to_owned);
        let (world, _) =
            locator_context(page, &pin.resolution, Some(WorldKind::Main), deadline).await?;
        let node = adopt(&mut temp, &world, &remote, deadline).await?;
        let args = json!({"payloads":upload.payloads,"data":options["data"],"x":x,"y":y});
        pin.check_documents()?;
        return dispatch_committed_physical_action(
            cancel.as_ref(),
            call(&mut temp, &node, DROP, args, deadline),
        )
        .await
        .map(|_| ());
    }
    loop {
        ensure_not_cancelled(cancel.as_ref())?;
        checkpoint::check(
            page,
            Some(deadline),
            cancel.as_ref(),
            &mut call_log::CallLog::default(),
        )
        .await?;
        let route =
            resolve_locator_action_session(page.clone(), compiled.wire(strict), deadline).await?;
        if !route.chain.missing {
            let mut temp = TemporaryObjects::new(client, &route.session_id);
            let (world, _) =
                execution_context_for_locator_resolution(page, &route, deadline).await?;
            let nodes = adopt_matches(
                page,
                &route,
                &world,
                &mut temp,
                (!strict).then_some(0),
                deadline,
            )
            .await?;
            if nodes.len() > 1 {
                return Err(RwError::StrictViolation(format!(
                    "strict mode violation: {} resolved to {} elements",
                    compiled.source(),
                    nodes.len()
                )));
            }
            if let Some(node) = nodes.first() {
                route.check(page)?;
                return dispatch_committed_physical_action(
                    cancel.as_ref(),
                    assign(&mut temp, node, upload, deadline),
                )
                .await;
            }
        }
        cancelable(
            cancel.clone(),
            wait_before_rearming_locator_wait(page, deadline),
        )
        .await?;
    }
}
