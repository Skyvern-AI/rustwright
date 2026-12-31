use crate::recording::files::{Sealed, Spool};
use crate::{CdpClient, RwError, RwResult};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::watch;

pub(super) type Files = BTreeMap<String, Sealed>;
type Answer = Result<Option<Sealed>, Arc<io::Error>>;

// The command outlives cancellation of an individual waiting call.
pub(crate) struct Body {
    result: OnceLock<watch::Receiver<Option<Answer>>>,
    spool: Arc<Spool>,
    pub(crate) start: std::time::Instant,
}

impl Body {
    pub(super) fn new(spool: &Arc<Spool>) -> Arc<Self> {
        Arc::new(Self {
            result: OnceLock::new(),
            spool: spool.clone(),
            start: std::time::Instant::now(),
        })
    }

    pub(crate) async fn read(
        &self,
        client: &Arc<CdpClient>,
        session: Arc<str>,
        wire: Arc<str>,
    ) -> RwResult<Option<Sealed>> {
        let mut rx = self
            .result
            .get_or_init(|| {
                let (tx, rx) = watch::channel(None);
                let (client, spool) = (client.clone(), self.spool.clone());
                tokio::spawn(async move {
                    let params = json!({"requestId": &*wire});
                    let result = client
                        .send(
                            "Network.getResponseBody",
                            params,
                            Some(&session),
                            Duration::from_secs(5),
                        )
                        .await;
                    let data = result.ok().and_then(|mut v| {
                        let Value::String(s) = v["body"].take() else {
                            return None;
                        };
                        if v["base64Encoded"] == true {
                            STANDARD.decode(s).ok()
                        } else {
                            Some(s.into_bytes())
                        }
                    });
                    let answer = match data {
                        Some(bytes) => save(&spool, bytes).await.map(Some).map_err(Arc::new),
                        None => Ok(None),
                    };
                    let _ = tx.send_replace(Some(answer));
                });
                rx
            })
            .clone();
        let answer = rx
            .wait_for(Option::is_some)
            .await
            .map_err(|_| RwError::Disconnected)?
            .clone()
            .unwrap();
        answer.map_err(|e| RwError::Io(io::Error::other(e)))
    }
}

pub(super) async fn save(spool: &Spool, bytes: Vec<u8>) -> io::Result<Sealed> {
    let mut file = spool.entry().await?;
    file.append(bytes).await?;
    Ok(file.seal())
}

fn kind(mime: &str) -> (&'static str, bool) {
    let mime = mime.split(';').next().unwrap().trim().to_ascii_lowercase();
    let ext = match mime.as_str() {
        "text/html" => "html",
        "text/css" => "css",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "text/javascript" | "application/javascript" => "js",
        "application/json" => "json",
        "application/xml" | "text/xml" => "xml",
        "application/octet-stream" => "bin",
        "application/pdf" => "pdf",
        "application/wasm" => "wasm",
        "application/zip" => "zip",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/svg+xml" => "svg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "font/woff" => "woff",
        "font/woff2" => "woff2",
        "video/mp4" => "mp4",
        "audio/mpeg" => "mp3",
        _ => "dat",
    };
    (ext, crate::is_text_content_type(&mime))
}

pub(super) async fn attach(
    target: &mut Value,
    mime: &str,
    file: Sealed,
    prefix: &str,
    files: &mut Files,
) -> io::Result<()> {
    let name = format!("{}.{}", file.sha1().await?, kind(mime).0);
    target["_file"] = json!(format!("{prefix}{name}"));
    files.insert(name, file);
    Ok(())
}

pub(super) fn embed(target: &mut Value, mime: &str, bytes: Vec<u8>) {
    if kind(mime).1 && std::str::from_utf8(&bytes).is_ok() {
        target["text"] = Value::String(String::from_utf8(bytes).unwrap());
    } else {
        target["encoding"] = json!("base64");
        target["text"] = Value::String(STANDARD.encode(bytes));
    }
}

#[test]
fn names_and_encoding() {
    for (mime, expected) in [
        ("text/html; charset=UTF-8", "html"),
        ("image/png", "png"),
        ("x-unknown", "dat"),
    ] {
        assert_eq!(kind(mime).0, expected);
    }
    let mut target = json!({});
    embed(&mut target, "text/plain", vec![255]);
    assert_eq!(target["text"], "/w==");
}
