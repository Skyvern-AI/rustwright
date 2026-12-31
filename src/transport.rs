use super::*;

struct WriteReceipt {
    tracker: Option<CdpWriteTracker>,
    diagnostic: Option<CdpOutstandingCommand>,
}

struct Writer {
    client: Weak<CdpClient>,
    outstanding: CdpOutstandingMap,
    event_log: Arc<Mutex<CdpEventLog>>,
    traffic_log: Arc<Mutex<CdpTrafficLog>>,
}

impl Writer {
    fn begin(&self, tracker: Option<CdpWriteTracker>, id: Option<u64>) -> Option<WriteReceipt> {
        let diagnostic = id.and_then(|id| self.outstanding.lock().unwrap().get(&id).cloned());
        // An abandoned write must never reach either transport.
        if let Some(tracker) = &tracker {
            if !tracker.begin_write() {
                return None;
            }
        } else if let Some(command) = &diagnostic {
            let _ = command.write_state.begin_write();
        }
        Some(WriteReceipt {
            tracker,
            diagnostic,
        })
    }

    fn finish(&self, receipt: WriteReceipt, written: bool) -> bool {
        if let Some(tracker) = receipt.tracker {
            tracker.finish(written);
        } else if let Some(command) = &receipt.diagnostic {
            command.write_state.finish(written);
        }
        if !written {
            if let Some(client) = self.client.upgrade() {
                client.mark_closed();
            }
        } else if let Some(command) = receipt.diagnostic {
            let gate = self.event_log.lock().unwrap().retention_gate.clone();
            if let Some(_guard) = gate.lock_for_write() {
                self.traffic_log
                    .lock()
                    .unwrap()
                    .push(command.traffic_entry("sent"));
            };
        }
        written
    }
}

impl CdpClient {
    fn transport() -> (Arc<Self>, Writer, mpsc::UnboundedReceiver<CdpOutgoing>) {
        let (write_tx, write_rx) = mpsc::unbounded_channel::<CdpOutgoing>();
        let pending: CdpPendingMap = Arc::new(Mutex::new(HashMap::new()));
        let outstanding: CdpOutstandingMap = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(4096);
        let event_log = Arc::new(Mutex::new(CdpEventLog::new()));
        let traffic_log = Arc::new(Mutex::new(CdpTrafficLog::new()));
        let (serializer_release_tx, serializer_release_rx) = mpsc::unbounded_channel();
        let runtime_state = Arc::new(Mutex::new(CdpRuntimeState::new(Some(
            serializer_release_tx,
        ))));
        let next_id = Arc::new(AtomicU64::new(1));
        spawn_serializer_release_pump(serializer_release_rx, write_tx.clone(), next_id.clone());
        let alive = Arc::new(AtomicBool::new(true));
        let (alive_tx, _) = watch::channel(true);
        let client = Arc::new(Self {
            write_tx,
            pending,
            outstanding,
            events,
            event_log,
            traffic_log,
            runtime_state,
            delivery: Arc::default(),
            next_id,
            sent_runtime_enable_count: AtomicU64::new(0),
            sent_target_close_count: AtomicU64::new(0),
            sent_context_dispose_count: AtomicU64::new(0),
            sent_get_frame_tree_count: AtomicU64::new(0),
            alive,
            alive_tx,
        });
        client.event_log.lock().unwrap().network.client = Arc::downgrade(&client);
        let writer = Writer {
            client: Arc::downgrade(&client),
            outstanding: client.outstanding.clone(),
            event_log: client.event_log.clone(),
            traffic_log: client.traffic_log.clone(),
        };
        (client, writer, write_rx)
    }

    fn dispatch(&self, packet: Value, detect: Option<&AtomicBool>) {
        dispatch_cdp_payload_with_diagnostics(
            packet,
            self.pending.clone(),
            self.outstanding.clone(),
            self.events.clone(),
            self.event_log.clone(),
            self.traffic_log.clone(),
            self.runtime_state.clone(),
            detect,
        );
    }

    pub(super) async fn from_websocket_stream<S>(
        stream: tokio_tungstenite::WebSocketStream<S>,
        direct: bool,
        close: Option<(oneshot::Sender<String>, bool)>,
    ) -> RwResult<Arc<Self>>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        Ok(Self::socket::<_, false>(stream, direct, close))
    }

    pub(super) fn socket<S, const MANAGED: bool>(
        stream: tokio_tungstenite::WebSocketStream<S>,
        direct: bool,
        close: Option<(oneshot::Sender<String>, bool)>,
    ) -> Arc<Self>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (mut write, mut read) = stream.split();
        let (client, writer, mut rx) = Self::transport();
        let reader = Arc::downgrade(&client);
        let detect = direct.then(|| AtomicBool::new(true));
        let mut alive = MANAGED.then(|| client.alive_tx.subscribe());
        let mut writing = alive.clone();
        tokio::spawn(async move {
            while let Some(message) = rx.recv().await {
                let CdpOutgoing::Text {
                    payload,
                    tracker,
                    diagnostic_id,
                } = message
                else {
                    let close = write.send(Message::Close(None));
                    if MANAGED {
                        let _ = tokio::time::timeout(CDP_WRITE_SETTLE_TIMEOUT, close).await;
                    } else {
                        let _ = close.await;
                    }
                    break;
                };
                let Some(receipt) = writer.begin(tracker, diagnostic_id) else {
                    continue;
                };
                let send = write.send(Message::Text(payload.into()));
                let written = if let Some(signal) = &mut writing {
                    tokio::select! {
                        _ = signal.changed() => false,
                        result = send => result.is_ok(),
                    }
                } else {
                    send.await.is_ok()
                };
                if !writer.finish(receipt, written) {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            loop {
                let next = if let Some(signal) = &mut alive {
                    tokio::select! {
                        _ = signal.changed() => break,
                        next = read.next() => next,
                    }
                } else {
                    read.next().await
                };
                let Some(Ok(message)) = next else { break };
                if let Message::Close(frame) = message {
                    if let Some((sender, allow)) = close {
                        let _ = sender.send(
                            frame
                                .filter(|_| allow)
                                .map(|f| f.reason.to_string())
                                .unwrap_or_default(),
                        );
                    }
                    break;
                }
                if MANAGED && !message.is_text() {
                    if message.is_binary() {
                        break;
                    }
                    continue;
                }
                let Ok(text) = message.into_text() else {
                    continue;
                };
                let packet = if MANAGED {
                    // The relay already repaired Chrome text and recorded header order.
                    let Ok(packet) = serde_json::from_str(&text) else {
                        break;
                    };
                    packet
                } else {
                    let Some(packet) = cdp_frame(text.as_bytes()) else {
                        continue;
                    };
                    packet
                };
                let Some(client) = reader.upgrade() else {
                    return;
                };
                if MANAGED && remote::is_control(&packet) {
                    if packet["method"] == "Rustwright.disconnect" {
                        break;
                    }
                    continue;
                }
                client.dispatch(packet, detect.as_ref());
            }
            if let Some(client) = reader.upgrade() {
                client.mark_closed();
                if MANAGED {
                    let _ = client.write_tx.send(CdpOutgoing::Close);
                }
            }
        });
        client
    }

    #[cfg(unix)]
    pub(super) async fn connect_pipe(
        pipe_read: fs::File,
        mut pipe_write: fs::File,
    ) -> RwResult<Arc<Self>> {
        let (client, writer, mut rx) = Self::transport();
        let reader = Arc::downgrade(&client);
        let (tx, mut incoming) = mpsc::unbounded_channel();
        tokio::task::spawn_blocking(move || {
            while let Some(CdpOutgoing::Text {
                payload,
                tracker,
                diagnostic_id,
            }) = rx.blocking_recv()
            {
                let Some(receipt) = writer.begin(tracker, diagnostic_id) else {
                    continue;
                };
                let written = pipe_write.write_all(payload.as_bytes()).is_ok()
                    && pipe_write.write_all(&[0]).is_ok();
                if !writer.finish(receipt, written) {
                    break;
                }
            }
        });
        tokio::task::spawn_blocking(move || read_pipe(pipe_read, |p| tx.send(p).is_ok()));
        tokio::spawn(async move {
            while let Some(packet) = incoming.recv().await {
                let Some(client) = reader.upgrade() else {
                    return;
                };
                client.dispatch(packet, None);
            }
            if let Some(client) = reader.upgrade() {
                client.mark_closed();
            }
        });
        Ok(client)
    }
}

#[cfg(unix)]
pub(super) fn read_pipe(mut file: fs::File, mut accept: impl FnMut(Value) -> bool) {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 8192];
    while let Ok(size) = file.read(&mut chunk) {
        if size == 0 {
            break;
        }
        let mut remaining = &chunk[..size];
        while let Some(index) = remaining.iter().position(|byte| *byte == 0) {
            buffer.extend_from_slice(&remaining[..index]);
            remaining = &remaining[index + 1..];
            if !buffer.is_empty() {
                let payload = cdp_frame(&buffer);
                buffer.clear();
                if let Some(packet) = payload {
                    if !accept(packet) {
                        return;
                    }
                }
            }
        }
        buffer.extend_from_slice(remaining);
    }
}
