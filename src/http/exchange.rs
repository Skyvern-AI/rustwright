use super::{decode::Decoder, *};
use std::io::ErrorKind::{ConnectionReset, UnexpectedEof};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf,
};
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

const LINE: usize = 65536;
const HEAD: usize = 4 * LINE;

#[derive(Debug, PartialEq)]
enum Framing {
    Chunked,
    Length(u64),
    Eof,
}

fn framing(headers: &Headers) -> io::Result<Framing> {
    let mut length = None;
    let mut chunked = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-length") {
            for n in value.split(',').map(str::trim) {
                let invalid = || io::Error::other("Invalid Content-Length");
                let size = n.parse::<u64>().map_err(|_| invalid())?;
                if !n.bytes().all(|b| b.is_ascii_digit())
                    || length.replace(size).is_some_and(|old| old != size)
                {
                    return Err(invalid());
                }
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !value.eq_ignore_ascii_case("chunked") {
                return Err(io::Error::other("Invalid Transfer-Encoding"));
            }
            chunked = true;
        }
    }
    match (length, chunked) {
        (Some(_), true) => Err(io::Error::other("Transfer-Encoding with Content-Length")),
        (None, true) => Ok(Framing::Chunked),
        (Some(n), false) => Ok(Framing::Length(n)),
        _ => Ok(Framing::Eof),
    }
}

#[derive(Debug)]
pub(crate) struct Head {
    pub status: u16,
    pub reason: String,
    pub headers: Headers,
    pub version: u8,
    framing: Framing,
}

fn reset(message: &'static str) -> io::Error {
    io::Error::new(ConnectionReset, message)
}

async fn line(input: &mut (impl AsyncBufRead + Unpin), bytes: &mut Vec<u8>) -> io::Result<usize> {
    let n = input.take(LINE as u64 + 1).read_until(b'\n', bytes).await?;
    if n > LINE || bytes.len() > HEAD {
        return Err(io::Error::other("HTTP header too large"));
    }
    if n == 0 || !bytes.ends_with(b"\n") {
        return Err(reset("aborted (ECONNRESET)"));
    }
    if !bytes.ends_with(b"\r\n") {
        return Err(io::Error::other("Parse Error: Expected CRLF"));
    }
    Ok(n)
}

pub(super) async fn head(input: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Head> {
    let mut bytes = Vec::new();
    for _ in 0..=100 {
        bytes.clear();
        let mut lines = 0;
        while line(input, &mut bytes).await.map_err(|e| match e.kind() {
            ConnectionReset | UnexpectedEof => reset("socket hang up (ECONNRESET)"),
            _ => e,
        })? != 2
        {
            lines += 1;
        }
        let mut slots = vec![httparse::EMPTY_HEADER; lines];
        let mut parsed = httparse::Response::new(&mut slots);
        if !matches!(parsed.parse(&bytes), Ok(httparse::Status::Complete(n)) if n == bytes.len()) {
            return Err(io::Error::other("Parse Error: Expected HTTP/"));
        }
        let status = parsed.code.unwrap();
        let latin1 = |bytes: &[u8]| bytes.iter().copied().map(char::from).collect::<String>();
        let headers = parsed
            .headers
            .iter()
            .map(|h| (h.name.to_owned(), latin1(h.value)))
            .collect();
        let framing = framing(&headers)?;
        if status == 101 || status >= 200 {
            // httparse omits the reason when it contains non-ASCII bytes.
            let status_line = bytes.split(|&b| b == b'\r').next().unwrap();
            return Ok(Head {
                status,
                reason: latin1(status_line.get(13..).unwrap_or_default()),
                version: parsed.version.unwrap(),
                headers,
                framing,
            });
        }
    }
    Err(io::Error::other("Too many provisional responses"))
}

fn encode(method: &str, target: &str, headers: &Headers, size: usize) -> io::Result<Vec<u8>> {
    if HeaderName::from_bytes(method.as_bytes()).is_err()
        || target.bytes().any(|b| b <= 32 || b == 127)
    {
        return Err(io::Error::other("Invalid request line"));
    }
    match framing(headers)? {
        Framing::Length(n) if n == size as u64 => (),
        Framing::Eof if size == 0 => (),
        _ => return Err(io::Error::other("Invalid request body length")),
    }
    let mut bytes = format!("{method} {target} HTTP/1.1\r\n").into_bytes();
    for (name, value) in headers {
        let raw: Vec<_> = value
            .chars()
            .map(|c| u8::try_from(c as u32))
            .collect::<Result<_, _>>()
            .map_err(io::Error::other)?;
        if HeaderName::from_bytes(name.as_bytes()).is_err()
            || HeaderValue::from_bytes(&raw).is_err()
        {
            return Err(io::Error::other("Invalid request header"));
        }
        bytes.extend(name.as_bytes());
        bytes.extend(b": ");
        bytes.extend(raw);
        bytes.extend(b"\r\n");
    }
    bytes.extend(b"\r\n");
    Ok(bytes)
}

async fn read_body(
    input: &mut (impl AsyncBufRead + Unpin),
    framing: &Framing,
    decoder: &mut Decoder,
    limit: usize,
) -> io::Result<()> {
    let mut line_buf = Vec::new();
    loop {
        let mut left = match framing {
            Framing::Length(n) => *n,
            Framing::Eof => u64::MAX,
            Framing::Chunked => {
                line_buf.clear();
                let read = line(input, &mut line_buf).await;
                let n = match (read, httparse::parse_chunk_size(&line_buf)) {
                    (Ok(_), Ok(httparse::Status::Complete((_, n))))
                        if line_buf[0].is_ascii_hexdigit() =>
                    {
                        n
                    }
                    (Err(e), Ok(httparse::Status::Partial)) => return Err(e),
                    _ => {
                        return Err(io::Error::other(
                            "Parse Error: Invalid character in chunk size",
                        ))
                    }
                };
                if n == 0 {
                    line_buf.clear();
                    let mut count = 0;
                    while line(input, &mut line_buf).await? != 2 {
                        count += 1;
                    }
                    let mut fields = vec![httparse::EMPTY_HEADER; count];
                    if !matches!(
                        httparse::parse_headers(&line_buf, &mut fields),
                        Ok(httparse::Status::Complete(_))
                    ) {
                        return Err(io::Error::other("aborted"));
                    }
                    return Ok(());
                }
                n
            }
        };
        while left > 0 {
            let bytes = input.fill_buf().await?;
            if bytes.is_empty() {
                if *framing == Framing::Eof {
                    return Ok(());
                }
                return Err(reset("aborted (ECONNRESET)"));
            }
            let n = (left.min(bytes.len() as u64) as usize).min(limit - decoder.size);
            decoder.push(&bytes[..n])?;
            input.consume(n);
            if decoder.size == limit {
                return Ok(());
            }
            left -= n as u64;
            tokio::task::consume_budget().await;
        }
        if *framing != Framing::Chunked {
            return Ok(());
        }
        let mut end = [0; 2];
        input.read_exact(&mut end).await?;
        if end != *b"\r\n" {
            return Err(io::Error::other(
                "Parse Error: Expected LF after chunk data",
            ));
        }
    }
}

fn range_size(value: &str) -> Option<u64> {
    let (range, _) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    end.parse::<u64>()
        .ok()?
        .checked_sub(start.parse().ok()?)?
        .checked_add(1)
}

pub(crate) struct Reply {
    pub head: Head,
    pub meta: Metadata,
    pub proxy_error: bool,
    read: BufReader<ReadHalf<Socket>>,
    write: WriteHalf<Socket>,
    recycle: Option<Key>,
    empty: bool,
}

impl Reply {
    pub fn upgrade(self) -> (Socket, Vec<u8>) {
        let prefix = self.read.buffer().to_vec();
        (self.read.into_inner().unsplit(self.write), prefix)
    }

    pub async fn preview(&mut self) -> Vec<u8> {
        let mut decoder = Decoder::new(String::new());
        if !self.empty {
            let _ = read_body(&mut self.read, &self.head.framing, &mut decoder, 1024).await;
        }
        decoder.finish().unwrap_or_default()
    }

    pub async fn body(&mut self) -> io::Result<Vec<u8>> {
        let mut decoder = Decoder::new(
            values(&self.head.headers, "content-encoding")
                .collect::<Vec<_>>()
                .join(",")
                .to_ascii_lowercase(),
        );
        if !self.empty {
            read_body(&mut self.read, &self.head.framing, &mut decoder, usize::MAX)
                .await
                .map_err(|e| match e.kind() {
                    ConnectionReset | UnexpectedEof => {
                        if decoder.compressed() {
                            reset("aborted (ECONNRESET)")
                        } else {
                            io::Error::other("aborted")
                        }
                    }
                    _ => e,
                })?;
        }
        // Reject a contradictory range even if excess bytes are still in the kernel.
        let bad_range = self.head.status == 206
            && values(&self.head.headers, "content-range")
                .filter_map(range_size)
                .any(|n| n != decoder.size as u64);
        if !self.empty && (bad_range || !self.read.buffer().is_empty()) {
            return Err(io::Error::other("Parse Error: Expected HTTP/"));
        }
        self.meta.size = decoder.size;
        let body = decoder.finish()?;
        self.meta.finish();
        Ok(body)
    }

    pub fn release(self, client: &Client) {
        if !self.read.buffer().is_empty() {
            return;
        }
        if let Some(key) = self.recycle {
            let timeout = values(&self.head.headers, "keep-alive")
                .flat_map(|v| v.split(','))
                .filter_map(|v| v.trim().split_once('='))
                .find(|(k, _)| k.eq_ignore_ascii_case("timeout"))
                .and_then(|(_, v)| v.parse::<u64>().ok())
                .unwrap_or(6)
                .saturating_sub(1)
                .min(5);
            if timeout == 0 {
                return;
            }
            client.pool.put(
                key,
                Duration::from_secs(timeout),
                Connection {
                    socket: self.read.into_inner().unsplit(self.write),
                    peer: self.meta.peer,
                    security: self.meta.security,
                },
            );
        }
    }
}

impl Client {
    pub async fn send(
        &self,
        url: &Url,
        method: &str,
        headers: &mut Headers,
        body: &[u8],
        insecure: bool,
    ) -> io::Result<Reply> {
        self.send_via(url, method, headers, body, insecure, None)
            .await
    }

    pub async fn send_via(
        &self,
        url: &Url,
        method: &str,
        headers: &mut Headers,
        body: &[u8],
        insecure: bool,
        fallback: Option<&ProxyOptions>,
    ) -> io::Result<Reply> {
        let proxy = self.proxy_for(url, fallback)?;
        let key = Key {
            origin: url.origin().ascii_serialization(),
            insecure,
            identity: self.tls.identity(url),
        };
        let mut meta = Metadata::new();
        let mut proxy_reply = None;
        let connection = match self.pool.take(proxy.is_none().then_some(&key)).await {
            Some(c) => c,
            None => {
                self.connect(url, &key, proxy.as_ref(), &mut meta, &mut proxy_reply)
                    .await?
            }
        };
        meta.peer = connection.peer;
        meta.security = connection.security;
        if values(headers, "host").next().is_none() {
            headers.push((
                "Host".into(),
                url[url::Position::BeforeHost..url::Position::AfterPort].into(),
            ));
        }
        if body.is_empty()
            && !matches!(
                method,
                "GET" | "HEAD" | "DELETE" | "OPTIONS" | "TRACE" | "CONNECT"
            )
            && values(headers, "content-length").next().is_none()
        {
            headers.push(("Content-Length".into(), "0".into()));
        }
        let mut target = url[url::Position::BeforePath..url::Position::AfterQuery].to_owned();
        if let Some(proxy) = proxy.as_ref().filter(|p| p.forward) {
            target = format!("{}{}", url.origin().ascii_serialization(), target);
            if let Some(auth) = proxy.auth() {
                headers.push(("Proxy-Authorization".into(), auth));
            }
        }
        let (read, mut write) = tokio::io::split(connection.socket);
        let mut read = BufReader::new(read);
        let proxy_error = proxy_reply.is_some();
        let mut sent = false;
        meta.timing["requestStart"] = json!(meta.elapsed());
        if meta.timing["connectStart"] != -1 {
            meta.timing["connectEnd"] = meta.timing["requestStart"].clone();
        }
        let head = if let Some(h) = proxy_reply {
            h
        } else {
            write
                .write_all(&encode(method, &target, headers, body.len())?)
                .await?;
            write.flush().await?;
            // The peer may reject a large upload before reading it. Keep polling the head.
            let upload = async {
                write.write_all(body).await?;
                write.flush().await
            };
            let response = head(&mut read);
            tokio::pin!(response);
            tokio::select! {
                biased;
                result = upload => {
                    sent = result.is_ok();
                    if let Err(e) = result {
                        use io::ErrorKind::*;
                        if !matches!(e.kind(), BrokenPipe | ConnectionReset | ConnectionAborted) {
                            return Err(e);
                        }
                    }
                    response.await?
                },
                result = &mut response => result?,
            }
        };
        meta.timing["responseStart"] = json!(meta.elapsed());
        let empty = method == "HEAD" || matches!(head.status, 101 | 204 | 304);
        let reusable = proxy.is_none()
            && sent
            && head.status != 101
            && head.version == 1
            && (empty || head.framing != Framing::Eof)
            && ![headers as &Headers, &head.headers]
                .iter()
                .any(|h| token(h, "connection", "close"));
        Ok(Reply {
            head,
            meta,
            proxy_error,
            read,
            write,
            empty,
            recycle: reusable.then_some(key),
        })
    }
}
