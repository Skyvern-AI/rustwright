use super::*;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
};

async fn request(peer: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        bytes.push(peer.read_u8().await.unwrap());
        assert!(bytes.len() < 65536);
    }
    String::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn heads_and_chunks() {
    for (wire, ok) in [
        (
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nA: b\r\na: c\r\n\r\n",
            true,
        ),
        ("HTTP/1.1 200 OK\r\nA: b\r\n", false),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
            false,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n",
            false,
        ),
    ] {
        let h = exchange::head(&mut wire.as_bytes()).await;
        assert_eq!(h.is_ok(), ok);
        if let Ok(h) = h {
            let expected: Headers = vec![("A".into(), "b".into()), ("a".into(), "c".into())];
            assert_eq!(h.headers, expected);
        }
    }
    let mut wire = &b"HTTP/1.1 201 cr\xe9\xe9\r\n\r\n"[..];
    assert_eq!(exchange::head(&mut wire).await.unwrap().reason, "créé");
    for (body, expected_error) in [
        ("3;ext=v\r\nabc\r\n0\r\nT: a\r\n\r\n", None),
        (
            "3\r\nabc__0\r\n\r\n",
            Some("Parse Error: Expected LF after chunk data"),
        ),
        ("1\r\na\r\n0\r\n", Some("aborted")),
        (
            "z\r\n",
            Some("Parse Error: Invalid character in chunk size"),
        ),
        ("6\r\nabc", Some("aborted")),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move {
            let (mut peer, _) = listener.accept().await.unwrap();
            assert!(request(&mut peer).await.contains("X-fOo: v\r\n"));
            peer.write_all(
                format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{body}").as_bytes(),
            )
            .await
            .unwrap();
        });
        let mut headers = vec![("X-fOo".into(), "v".into())];
        let mut reply = Client::default()
            .send(&url, "GET", &mut headers, &[], false)
            .await
            .unwrap();
        let result = reply.body().await;
        if let Some(expected) = expected_error {
            let error = result.unwrap_err();
            assert_ne!(error.kind(), io::ErrorKind::ConnectionReset);
            assert_eq!(error.to_string(), expected);
        } else {
            assert_eq!(result.unwrap(), b"abc");
        }
    }
}

#[tokio::test]
async fn proxies() {
    for (url, bypass) in [
        ("http://foo.test", true),
        ("http://sub.foo.test", true),
        ("http://notfoo.test", false),
    ] {
        let client = Client::new(
            Trust::default(),
            vec![],
            Some(ProxyOptions {
                server: "proxy.test:8080".into(),
                bypass: Some(".foo.test".into()),
                ..Default::default()
            }),
            false,
        );
        assert_eq!(
            client
                .proxy_for(&Url::parse(url).unwrap(), None)
                .unwrap()
                .is_none(),
            bypass
        );
    }
    for scheme in ["http", "socks5"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = ProxyOptions {
            server: format!("{scheme}://{}", listener.local_addr().unwrap()),
            ..Default::default()
        };
        let client = Client::new(Trust::default(), vec![], Some(proxy), false);
        let peer = tokio::spawn(async move {
            let (mut io, _) = listener.accept().await.unwrap();
            if scheme == "http" {
                assert!(request(&mut io)
                    .await
                    .starts_with("CONNECT dest.test:80 HTTP/1.1\r\n"));
                io.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            } else {
                let mut buf = [0; 16];
                io.read_exact(&mut buf[..3]).await.unwrap();
                assert_eq!(&buf[..3], &[5, 1, 0]);
                io.write_all(&[5, 0]).await.unwrap();
                io.read_exact(&mut buf).await.unwrap();
                assert_eq!(&buf, b"\x05\x01\0\x03\x09dest.test\0P");
                io.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
            }
            assert!(request(&mut io).await.starts_with("GET / HTTP/1.1\r\n"));
            io.write_all(b"HTTP/1.1 204 OK\r\n\r\n").await.unwrap();
        });
        let url = Url::parse("http://dest.test/").unwrap();
        assert_eq!(
            client
                .send(&url, "GET", &mut vec![], &[], false)
                .await
                .unwrap()
                .head
                .status,
            204
        );
        peer.await.unwrap();
    }
}

#[tokio::test]
async fn head_limits() {
    let interim = "HTTP/1.1 103 Early Hints\r\n\r\n";
    let end = "HTTP/1.1 204 No Content\r\n\r\n";
    let long = format!("X: {}\r\n", "a".repeat(65531));
    for (wire, ok) in [
        (format!("{}{end}", interim.repeat(100)), true),
        (format!("{}{end}", interim.repeat(101)), false),
        (format!("HTTP/1.1 200 OK\r\n{long}\r\n"), true),
        (format!("HTTP/1.1 200 OK\r\nX{long}\r\n"), false),
        (format!("HTTP/1.1 200 OK\r\n{}\r\n", long.repeat(4)), false),
    ] {
        assert_eq!(exchange::head(&mut wire.as_bytes()).await.is_ok(), ok);
    }
}

#[tokio::test]
async fn upgrade_keeps_read_ahead_and_upload_can_end_early() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let peer = tokio::spawn(async move {
        let (mut io, _) = listener.accept().await.unwrap();
        request(&mut io).await;
        io.write_all(b"HTTP/1.1 101 Upgrade\r\n\r\nframe")
            .await
            .unwrap();
        drop(io);
        let (mut io, _) = listener.accept().await.unwrap();
        request(&mut io).await;
        io.write_all(b"HTTP/1.1 413 Too Large\r\nContent-Length: 2\r\n\r\nno")
            .await
            .unwrap();
        tokio::io::copy(&mut io, &mut tokio::io::sink()).await.ok();
    });
    let client = Client::default();
    let response = client
        .send(&url, "GET", &mut vec![], &[], false)
        .await
        .unwrap();
    let (mut io, mut prefix) = response.upgrade();
    io.read_to_end(&mut prefix).await.unwrap();
    assert_eq!(prefix, b"frame");
    let data = vec![42; 8 * 1024 * 1024];
    let mut headers = vec![("Content-Length".into(), data.len().to_string())];
    let mut response = tokio::time::timeout(
        Duration::from_secs(5),
        client.send(&url, "POST", &mut headers, &data, false),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response.head.status, 413);
    assert_eq!(response.body().await.unwrap(), b"no");
    drop(response);
    peer.await.unwrap();
}

#[tokio::test]
async fn reuse_then_reconnect_and_dispose() {
    use crate::api_request::{Options, Request, RequestBody, RequestContext, RequestQuery};
    use std::sync::Arc;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (sent, ready) = oneshot::channel();
    let peer = tokio::spawn(async move {
        let (mut io, _) = listener.accept().await.unwrap();
        request(&mut io).await;
        io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nSet-Cookie: a=b\r\n\r\nx")
            .await
            .unwrap();
        let second = request(&mut io).await;
        assert!(second.contains("cookie: a=b\r\n"));
        io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        drop(io);
        let (mut io, _) = listener.accept().await.unwrap();
        request(&mut io).await;
        sent.send(()).unwrap();
        assert_eq!(io.read(&mut [0]).await.unwrap(), 0);
    });
    let ctx = Arc::new(RequestContext::new(
        Options::default(),
        Trust::default(),
        vec![],
    ));
    let get = || Request {
        method: "GET".into(),
        url: url.clone(),
        headers: vec![],
        query: RequestQuery::None,
        body: RequestBody::None,
        timeout_ms: Some(3000.),
        ignore_https_errors: None,
        fail_on_status_code: None,
        max_redirects: None,
        max_retries: 0,
        fallback_proxy: None,
    };
    for (wire, expected) in [
        (
            "HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nx",
            "aborted",
        ),
        (
            "HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nx",
            "aborted",
        ),
        (
            "HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\nz\r\n",
            "Parse Error:",
        ),
        ("HTTP/1.1 201 Created\r\n", "retry"),
        (
            "HTTP/1.1 201 Created\r\nContent-Encoding: gzip\r\nContent-Length: 2\r\n\r\n",
            "retry",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let peer = tokio::spawn(async move {
            let (mut io, _) = listener.accept().await.unwrap();
            assert!(request(&mut io).await.starts_with("POST "));
            io.write_all(wire.as_bytes()).await.unwrap();
            drop(io);
            if expected == "retry" {
                let (mut io, _) = tokio::time::timeout(Duration::from_secs(4), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                request(&mut io).await;
                io.write_all(b"HTTP/1.1 204 OK\r\n\r\n").await.unwrap();
            }
        });
        let result = ctx
            .fetch(Request {
                method: "POST".into(),
                url,
                max_retries: 1,
                ..get()
            })
            .await;
        if expected == "retry" {
            assert_eq!(result.unwrap().hop.status, 204);
        } else {
            assert!(result.err().unwrap().to_string().starts_with(expected));
        }
        peer.await.unwrap();
    }
    let first = ctx.fetch(get()).await.unwrap();
    assert_eq!(first.body().unwrap().as_slice(), b"x");
    let second = ctx.fetch(get()).await.unwrap();
    assert_eq!(second.hop.meta.timing["connectStart"], -1);
    // Let the idle reader observe the FIN before checkout.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (response, ()) = tokio::join!(ctx.fetch(get()), async {
        tokio::time::timeout(Duration::from_secs(4), ready)
            .await
            .unwrap()
            .unwrap();
        ctx.dispose(Some("shutdown".into()));
    });
    assert_eq!(response.err().unwrap().to_string(), "shutdown");
    assert!(first.body().is_none());
    peer.await.unwrap();
}
