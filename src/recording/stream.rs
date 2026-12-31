use super::files::{blocking, AtomicFile};
use crate::{BrowserInner, CdpClient, OutputFileError, RwError, RwResult};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::io::{self, Read, Seek, Write};
use std::path::PathBuf;

enum Sink {
    Memory(Vec<u8>),
    File(AtomicFile),
}

impl Sink {
    async fn write(self, chunk: Vec<u8>) -> io::Result<Self> {
        match self {
            Self::Memory(mut bytes) => {
                bytes.extend_from_slice(&chunk);
                Ok(Self::Memory(bytes))
            }
            Self::File(mut output) => {
                blocking(move || {
                    output.file().write_all(&chunk)?;
                    Ok(Self::File(output))
                })
                .await
            }
        }
    }

    async fn finish(self) -> io::Result<Vec<u8>> {
        match self {
            Self::Memory(bytes) => Ok(bytes),
            Self::File(mut output) => {
                blocking(move || {
                    // The public API returns the same bytes even for file output.
                    let mut bytes = Vec::new();
                    output.file().rewind()?;
                    output.file().read_to_end(&mut bytes)?;
                    output.publish()?;
                    Ok(bytes)
                })
                .await
            }
        }
    }
}

pub(super) async fn read(
    client: &CdpClient,
    session: Option<&str>,
    handle: &str,
    path: Option<PathBuf>,
) -> RwResult<Vec<u8>> {
    let file_error = |source: io::Error| match &path {
        Some(path) => RwError::Io(io::Error::new(
            source.kind(),
            OutputFileError {
                path: path.to_string_lossy().into_owned(),
                source,
            },
        )),
        None => RwError::Io(source),
    };
    let timeout = BrowserInner::command_timeout(None);
    let result: RwResult<Sink> = async {
        let mut sink = match path.clone() {
            Some(path) => Sink::File(
                blocking(move || AtomicFile::create(path))
                    .await
                    .map_err(file_error)?,
            ),
            None => Sink::Memory(Vec::new()),
        };
        loop {
            let mut reply = client
                .send("IO.read", json!({"handle": handle}), session, timeout)
                .await?;
            let Some(Value::String(data)) = reply.get_mut("data").map(Value::take) else {
                return Err(RwError::Message("Missing protocol stream data".into()));
            };
            let eof = reply["eof"]
                .as_bool()
                .ok_or_else(|| RwError::Message("Missing protocol stream EOF flag".into()))?;
            let bytes = if reply["base64Encoded"] == true {
                STANDARD
                    .decode(data)
                    .map_err(|e| RwError::Message(e.to_string()))?
            } else {
                data.into_bytes()
            };
            sink = sink.write(bytes).await.map_err(file_error)?;
            if eof {
                return Ok(sink);
            }
        }
    }
    .await;
    let closed = client
        .send("IO.close", json!({"handle": handle}), session, timeout)
        .await;
    let sink = result?;
    closed?;
    sink.finish().await.map_err(file_error)
}
