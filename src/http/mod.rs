//! HTTP/1.1 transport shared by the request engine, CDP and telemetry.
mod decode;
mod dial;
mod exchange;
mod tls;

use base64::Engine;
pub(crate) use exchange::Reply;
use serde_json::{json, Value};
use std::{
    io,
    net::SocketAddr,
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};
#[cfg(feature = "python")]
pub(crate) use tls::client_certificate;
pub use tls::{Identity, Trust};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::sync::oneshot;
use url::Url;

pub type Headers = Vec<(String, String)>;
pub(crate) fn values<'a>(headers: &'a Headers, name: &'a str) -> impl Iterator<Item = &'a str> {
    headers
        .iter()
        .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}
pub(crate) fn token(headers: &Headers, name: &str, word: &str) -> bool {
    values(headers, name)
        .flat_map(|v| v.split(','))
        .any(|v| v.trim().eq_ignore_ascii_case(word))
}

pub(crate) fn url_auth(url: &Url, headers: &mut Headers) -> crate::RwResult<()> {
    use crate::api_request::decode;
    if values(headers, "authorization").next().is_none()
        && (!url.username().is_empty() || url.password().is_some())
    {
        headers.push((
            "authorization".into(),
            basic(
                &decode(url.username())?,
                &decode(url.password().unwrap_or(""))?,
            ),
        ));
    }
    Ok(())
}

pub(crate) fn basic(user: &str, password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

pub(crate) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
pub(crate) type Socket = Box<dyn Stream>;

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub(crate) struct ConnectError(io::Error);

#[derive(Clone)]
pub struct Metadata {
    start: Instant,
    pub timing: Value,
    pub security: Value,
    pub peer: SocketAddr,
    /// Encoded body bytes consumed, excluding HTTP framing.
    pub size: usize,
}
impl Metadata {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            timing: json!({
                "startTime": SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as u64,
                "domainLookupStart": -1, "domainLookupEnd": -1, "connectStart": -1,
                "secureConnectionStart": -1, "connectEnd": -1, "requestStart": -1,
                "responseStart": -1, "responseEnd": -1
            }),
            security: Value::Null,
            peer: ([0; 4], 0).into(),
            size: 0,
        }
    }
    fn elapsed(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }
    pub(crate) fn finish(&mut self) {
        self.timing["responseEnd"] = json!(self.elapsed());
    }
}

#[derive(Clone, Debug, Default, serde::Deserialize, PartialEq)]
pub struct ProxyOptions {
    pub server: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub bypass: Option<String>,
}

struct Proxy {
    forward: bool,
    scheme: String,
    host: String,
    port: u16,
    username: Option<String>,
    password: String,
}
impl Proxy {
    fn auth(&self) -> Option<String> {
        self.username.as_ref().map(|u| basic(u, &self.password))
    }
}

#[derive(PartialEq)]
struct Key {
    origin: String,
    insecure: bool,
    identity: Option<usize>,
}
struct Connection {
    socket: Socket,
    peer: SocketAddr,
    security: Value,
}

// Idle readers discard a closed connection or unsolicited data before checkout.
type Checkout = oneshot::Sender<oneshot::Sender<Connection>>;
#[derive(Default)]
struct Pool(Mutex<Vec<(Key, Checkout)>>);
impl Pool {
    async fn take(&self, key: Option<&Key>) -> Option<Connection> {
        let key = key?;
        let checkout = {
            let mut idle = self.0.lock().unwrap();
            let index = idle.iter().rposition(|(k, _)| k == key)?;
            idle.remove(index).1
        };
        let (tx, rx) = oneshot::channel();
        checkout.send(tx).ok()?;
        rx.await.ok()
    }
    fn put(&self, key: Key, timeout: Duration, mut connection: Connection) {
        let (tx, rx) = oneshot::channel::<oneshot::Sender<Connection>>();
        let mut idle = self.0.lock().unwrap();
        idle.retain(|(_, c)| !c.is_closed());
        if idle.iter().filter(|(k, _)| k == &key).count() >= 256 {
            return;
        }
        idle.push((key, tx));
        drop(idle);
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = connection.socket.read_u8() => {},
                _ = tokio::time::sleep(timeout) => {},
                result = rx => {
                    if let Ok(tx) = result {
                        let _ = tx.send(connection);
                    }
                }
            }
        });
    }
}

#[derive(Default)]
pub(crate) struct Client {
    tls: tls::Tls,
    proxy: Option<ProxyOptions>,
    forward: bool,
    pool: Pool,
}
impl Client {
    pub fn new(
        trust: Trust,
        identities: Vec<Identity>,
        proxy: Option<ProxyOptions>,
        forward: bool,
    ) -> Self {
        Self {
            tls: tls::Tls::new(trust, identities),
            proxy,
            forward,
            pool: Pool::default(),
        }
    }
    pub fn clear(&self) {
        self.pool.0.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests;
