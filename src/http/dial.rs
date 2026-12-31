use super::*;
use futures_util::{stream::FuturesUnordered, StreamExt};
use std::net::IpAddr;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{lookup_host, TcpStream};

fn host(s: &str) -> &str {
    s.trim_matches(['[', ']'])
}

async fn tcp(name: &str, port: u16, meta: &mut Metadata) -> io::Result<TcpStream> {
    let mut addresses = Vec::new();
    if let Ok(ip) = name.parse::<IpAddr>() {
        addresses.push(SocketAddr::new(ip, port));
        meta.timing["connectStart"] = json!(0);
    } else {
        let dns = || {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("getaddrinfo ENOTFOUND {name}"),
            )
        };
        let (v6, v4): (Vec<_>, Vec<_>) = lookup_host((name, port))
            .await
            .map_err(|_| dns())?
            .partition(SocketAddr::is_ipv6);
        for i in 0..v6.len().max(v4.len()) {
            addresses.extend(v6.get(i).copied());
            addresses.extend(v4.get(i).copied());
        }
        if addresses.is_empty() {
            return Err(dns());
        }
        meta.timing["domainLookupStart"] = json!(0);
        meta.timing["domainLookupEnd"] = json!(meta.elapsed());
        meta.timing["connectStart"] = meta.timing["domainLookupEnd"].clone();
    }
    // A refusal advances the race immediately. Other pending connects stay alive.
    let mut attempts = FuturesUnordered::new();
    let mut remaining = addresses.into_iter();
    let mut next = remaining.next();
    loop {
        if let Some(address) = next.take() {
            attempts.push(async move { (address, TcpStream::connect(address).await) });
        }
        tokio::select! {
            result = attempts.next() => {
                let (addr, result) = result.unwrap();
                match result {
                    Ok(stream) => return Ok(stream),
                    Err(e) if attempts.is_empty() && remaining.len() == 0 => {
                        return Err(if e.kind() == io::ErrorKind::ConnectionRefused {
                            io::Error::new(e.kind(), format!("connect ECONNREFUSED {addr} (ECONNREFUSED)"))
                        } else { e });
                    }
                    Err(_) => next = remaining.next(),
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(300)), if remaining.len() != 0 => {
                next = remaining.next();
            }
        }
    }
}

impl Client {
    pub(super) fn proxy_for(
        &self,
        url: &Url,
        fallback: Option<&ProxyOptions>,
    ) -> io::Result<Option<Proxy>> {
        let Some(options) = self.proxy.as_ref().or(fallback) else {
            return Ok(None);
        };
        let Some((scheme, host, port, user, password)) = crate::api_request::proxy_parts(
            &options.server,
            Some(url),
            options.bypass.as_deref().unwrap_or_default(),
        )
        .map_err(|_| io::Error::other("Invalid proxy URL"))?
        else {
            return Ok(None);
        };
        let default = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            "socks" | "socks5" | "socks5h" => 1080,
            _ => return Err(io::Error::other("Unsupported proxy protocol")),
        };
        let (username, password) = match &options.username {
            Some(u) => (Some(u.clone()), options.password.clone()),
            None => (user, password),
        };
        Ok(Some(Proxy {
            forward: self.forward && url.scheme() == "http" && !scheme.starts_with("socks"),
            scheme,
            host,
            port: port.unwrap_or(default),
            username,
            password: password.unwrap_or_default(),
        }))
    }

    pub(super) async fn connect(
        &self,
        url: &Url,
        key: &Key,
        proxy: Option<&Proxy>,
        meta: &mut Metadata,
        reply: &mut Option<exchange::Head>,
    ) -> io::Result<Connection> {
        let dest = url
            .host_str()
            .ok_or_else(|| io::Error::other("Invalid URL"))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| io::Error::other("Invalid port"))?;
        let (name, remote) = proxy.map_or((host(dest), port), |p| (host(&p.host), p.port));
        let stream = tcp(name, remote, meta)
            .await
            .map_err(|e| io::Error::new(e.kind(), ConnectError(e)))?;
        let peer = stream.peer_addr()?;
        let _ = stream.set_nodelay(true);
        let mut socket: Socket = Box::new(stream);
        if let Some(p) = proxy {
            if p.scheme == "https" {
                socket = self
                    .tls
                    .wrap(socket, name, (self.tls.trust.node_insecure, None))
                    .await?
                    .0;
            }
            if p.scheme.starts_with("socks") {
                socks(&mut socket, p, host(dest), port).await?;
            } else if !p.forward {
                let authority = format!("{dest}:{port}");
                let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
                if let Some(auth) = p.auth() {
                    request.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
                }
                socket
                    .write_all(format!("{request}\r\n").as_bytes())
                    .await?;
                socket.flush().await?;
                let mut reader = BufReader::new(socket);
                let head = exchange::head(&mut reader).await.map_err(|_| {
                    io::Error::other("Proxy connection ended before receiving CONNECT response")
                })?;
                if head.status != 200 {
                    *reply = Some(head);
                    return Ok(Connection {
                        socket: Box::new(reader),
                        peer,
                        security: Value::Null,
                    });
                }
                if !reader.buffer().is_empty() {
                    return Err(io::Error::other("Unexpected CONNECT data"));
                }
                socket = reader.into_inner();
            }
        }
        let mut security = Value::Null;
        if url.scheme() == "https" {
            meta.timing["secureConnectionStart"] = json!(meta.elapsed());
            (socket, security) = self
                .tls
                .wrap(socket, host(dest), (key.insecure, key.identity))
                .await?;
        }
        Ok(Connection {
            socket,
            peer,
            security,
        })
    }
}

async fn socks(io: &mut Socket, proxy: &Proxy, name: &str, port: u16) -> io::Result<()> {
    let failed = || io::Error::other("SOCKS5 connection failed");
    let field = |v: &str, buf: &mut Vec<u8>| -> io::Result<()> {
        buf.push(v.len().try_into().map_err(|_| failed())?);
        buf.extend(v.as_bytes());
        Ok(())
    };
    let auth = proxy.username.as_deref();
    io.write_all(if auth.is_some() {
        &[5, 2, 0, 2]
    } else {
        &[5, 1, 0]
    })
    .await?;
    match io.read_u16().await? {
        0x0500 => (),
        0x0502 => {
            let mut packet = vec![1];
            field(auth.ok_or_else(failed)?, &mut packet)?;
            field(&proxy.password, &mut packet)?;
            io.write_all(&packet).await?;
            if io.read_u16().await? != 0x0100 {
                return Err(failed());
            }
        }
        _ => return Err(failed()),
    }
    let mut packet = vec![5, 1, 0];
    match name.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            packet.push(1);
            packet.extend(ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            packet.push(4);
            packet.extend(ip.octets());
        }
        Err(_) => {
            packet.push(3);
            field(name, &mut packet)?;
        }
    }
    packet.extend(port.to_be_bytes());
    io.write_all(&packet).await?;
    if io.read_u16().await? != 0x0500 || io.read_u8().await? != 0 {
        return Err(failed());
    }
    let n = match io.read_u8().await? {
        1 => 4,
        4 => 16,
        3 => io.read_u8().await? as usize,
        _ => return Err(failed()),
    };
    io.read_exact(&mut [0; 257][..n + 2]).await?;
    Ok(())
}
