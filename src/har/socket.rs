use super::*;
use crate::network::sizes::Transfer;
use crate::network::socket::Update;
use crate::HeaderList;

fn received_size(opcode: u64, data: &str) -> usize {
    let len = if opcode == 1 {
        data.len()
    } else {
        data.trim_end_matches('=').len() * 3 / 4
    };
    len + match len {
        0..=125 => 6,
        126..=65535 => 8,
        _ => 14,
    }
}

impl Registry {
    pub(crate) fn socket(&mut self, owner: &Owner, id: u64, update: Arc<Update>) {
        for sub in &mut self.0 {
            match &*update {
                Update::Created(..) if sub.accepts(owner) => {
                    let (tx, rx) = mpsc::unbounded_channel();
                    sub.sockets.insert(id, tx);
                    let _ = sub
                        .tx
                        .send(Event::Socket(id, update.clone(), rx, headers::now()));
                }
                Update::Closed => {
                    sub.sockets.remove(&id);
                }
                _ => {
                    if let Some(tx) = sub.sockets.get(&id) {
                        let _ = tx.send(update.clone());
                    }
                }
            }
        }
    }

    pub(crate) fn close_socket(&mut self, id: u64) {
        for sub in &mut self.0 {
            sub.sockets.remove(&id);
        }
    }
}

pub(super) async fn record(
    id: u64,
    start: i64,
    created: Arc<Update>,
    mut rx: mpsc::UnboundedReceiver<Arc<Update>>,
    opts: Arc<Options>,
    spool: Arc<Spool>,
    filter: Option<Filter>,
) -> RwResult<Done> {
    let Update::Created(page, frame, url) = &*created else {
        unreachable!()
    };
    if let Some(filter) = filter {
        let url = url.clone();
        if !tokio::task::spawn_blocking(move || filter(&url))
            .await
            .unwrap_or(false)
        {
            return Ok(Done::Skip);
        }
    }
    let mut r = entry::Request {
        url: url.clone(),
        method: "GET".into(),
        resource: "websocket".into(),
        frame: Some(frame.clone()),
        status: -1,
        ..Default::default()
    };
    let (mut request, mut response) = (HeaderList::default(), HeaderList::default());
    let (mut first, mut last) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut incoming = 0;
    let mut messages: Option<crate::recording::files::Entry> = None;
    let attach = opts.content == "attach";
    while let Some(update) = rx.recv().await {
        match &*update {
            Update::Request(headers, wall, time) => {
                request = headers.clone();
                r.wall = *wall;
                r.timestamp = Some(*time);
            }
            Update::Response(headers, status, text) => {
                response = headers.clone();
                r.status = *status;
                r.phrase = text.clone();
                if *status >= 400 {
                    r.failure = Some(format!("{status} {text}"));
                }
            }
            Update::Error(error) => r.failure = Some(error.clone()),
            Update::Frame(receive, time, opcode, data) => {
                first = first.min(*time);
                last = last.max(*time);
                if *receive {
                    incoming += received_size(*opcode, data);
                }
                if opts.content == "omit" || opts.no_frames {
                    continue;
                }
                let mut row = Vec::new();
                if messages.is_none() {
                    messages = Some(spool.entry().await?);
                } else if !attach {
                    row.push(b',');
                }
                serde_json::to_writer(
                    &mut row,
                    &json!({"type":if *receive {"receive"} else {"send"},"time":if opts.full {*time} else {-1.0},"opcode":opcode,"data":data}),
                )?;
                if attach {
                    row.push(b'\n');
                }
                messages.as_mut().unwrap().append(row).await?;
            }
            _ => {}
        }
    }
    let sizes = Transfer {
        url,
        method: "GET",
        post_len: 0,
        request: &request,
        status_text: &r.phrase,
        response: &response,
        extra: None,
        encoded: None,
    }
    .sizes();
    r.headers = request.pairs;
    r.response = response.pairs;
    let mut e = r.base(page, opts.full, start);
    if opts.full {
        if r.wall.is_some() {
            e["request"]["headersSize"] = sizes["requestHeadersSize"].clone();
        }
        if r.status >= 0 {
            e["response"]["headersSize"] = sizes["responseHeadersSize"].clone();
            e["response"]["_transferSize"] =
                json!(sizes["responseHeadersSize"].as_u64().unwrap_or_default() + incoming as u64);
        }
        if first <= last {
            e["time"] = json!(last - first);
        }
    }
    let mut files = content::Files::new();
    let mut row = spool.entry().await?;
    if let Some(messages) = messages {
        let file = messages.seal();
        if attach {
            let name = format!("{}.jsonl", file.sha1().await?);
            e["response"]["content"]["_file"] = json!(format!("{}{name}", opts.prefix));
            files.insert(name, file);
        } else {
            let mut bytes = serde_json::to_vec(&e)?;
            bytes.pop();
            bytes.extend_from_slice(br#","_webSocketMessages":["#);
            row.append(bytes).await?;
            row.append_files(vec![file], b',').await?;
            row.append(b"]}".to_vec()).await?;
            return Ok(Done::Entry(id, row.seal(), files));
        }
    }
    row.append(serde_json::to_vec(&e)?).await?;
    Ok(Done::Entry(id, row.seal(), files))
}

#[test]
fn frame_sizes() {
    for (n, overhead) in [(125, 6), (126, 8), (65535, 8), (65536, 14)] {
        assert_eq!(received_size(1, &"a".repeat(n)), n + overhead);
    }
    assert_eq!(received_size(2, "AAE="), 8);
    assert_eq!(received_size(1, "é"), 8);
}
