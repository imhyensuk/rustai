//! The proxy a headless browser is made to go through.
//!
//! Checking the URL handed to Chrome says nothing about where it goes next. It
//! follows redirects, runs scripts that navigate and fetch, and resolves names
//! for itself, all out of sight of [`super::Fetcher`]. So it is launched with
//! this as its only way out: every connection names its destination here, and
//! the address that was vetted is the address dialled.
//!
//! It listens on loopback, where any local process can use it, and offers them
//! nothing they could not already reach.

use std::io::{Error, ErrorKind, Result};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use url::Url;

const MAX_HEAD_BYTES: usize = 64 * 1024;
const PATIENCE: Duration = Duration::from_secs(10);

/// Start listening. `refuse` decides which addresses are off limits.
pub(super) async fn start(refuse: fn(&IpAddr) -> bool) -> Result<(SocketAddr, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((client, _)) => drop(tokio::spawn(serve(client, refuse))),
                // Out of descriptors, usually; retrying at once would spin.
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    });
    Ok((addr, task))
}

async fn serve(mut client: TcpStream, refuse: fn(&IpAddr) -> bool) {
    let Ok(Ok((head, rest))) = tokio::time::timeout(PATIENCE, read_head(&mut client)).await else {
        return;
    };
    let Some(request) = parse(&head) else {
        let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await;
        return;
    };
    let mut server = match dial(&request.host, request.port, refuse).await {
        Ok(server) => server,
        Err(e) => {
            let status =
                if e.kind() == ErrorKind::PermissionDenied { "403 Forbidden" } else { "502 Bad" };
            let reply = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
            let _ = client.write_all(reply.as_bytes()).await;
            return;
        }
    };
    let opened = match &request.forward {
        Some(head) => server.write_all(head.as_bytes()).await,
        None => client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await,
    };
    if opened.is_ok() && server.write_all(&rest).await.is_ok() {
        let _ = copy_bidirectional(&mut client, &mut server).await;
    }
}

/// The request head, and whatever arrived after it in the same read.
async fn read_head(client: &mut TcpStream) -> Result<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    loop {
        if client.read_buf(&mut buf).await? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        if let Some(end) = memchr::memmem::find(&buf, b"\r\n\r\n") {
            let rest = buf.split_off(end + 4);
            let head = String::from_utf8(buf).map_err(|_| Error::from(ErrorKind::InvalidData))?;
            return Ok((head, rest));
        }
        if buf.len() > MAX_HEAD_BYTES {
            return Err(ErrorKind::InvalidData.into());
        }
    }
}

struct Request {
    host: String,
    port: u16,
    /// The head to send on. `None` for `CONNECT`, which only opens a tunnel.
    forward: Option<String>,
}

fn parse(head: &str) -> Option<Request> {
    let mut lines = head.split("\r\n");
    let mut words = lines.next()?.split(' ');
    let (method, target) = (words.next()?, words.next()?);

    let tunnel = method == "CONNECT";
    let url =
        Url::parse(&if tunnel { format!("http://{target}") } else { target.to_string() }).ok()?;
    if url.scheme() != "http" {
        return None;
    }
    let host = url.host_str()?.trim_matches(['[', ']']).to_string();
    let port = url.port_or_known_default()?;
    if tunnel {
        return Some(Request { host, port, forward: None });
    }

    // One request per connection: a second on the same one could name another
    // host, and nothing would look at it.
    let path = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let mut forward = format!("{method} {path} HTTP/1.1\r\n");
    for line in lines.take_while(|l| !l.is_empty()) {
        let name = line.split(':').next().unwrap_or_default().to_ascii_lowercase();
        if !matches!(name.as_str(), "connection" | "proxy-connection" | "keep-alive") {
            forward.push_str(line);
            forward.push_str("\r\n");
        }
    }
    forward.push_str("Connection: close\r\n\r\n");
    Some(Request { host, port, forward: Some(forward) })
}

async fn dial(host: &str, port: u16, refuse: fn(&IpAddr) -> bool) -> Result<TcpStream> {
    let mut last = Error::from(ErrorKind::PermissionDenied);
    for addr in tokio::net::lookup_host((host, port)).await? {
        if refuse(&addr.ip()) {
            continue;
        }
        match tokio::time::timeout(PATIENCE, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => last = e,
            Err(_) => last = ErrorKind::TimedOut.into(),
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-shot origin that replies with the request it was sent.
    async fn origin() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (head, _) = read_head(&mut stream).await.unwrap();
            stream
                .write_all(format!("HTTP/1.1 200 OK\r\n\r\nsaw {head}").as_bytes())
                .await
                .unwrap();
        });
        addr
    }

    async fn ask(gate: SocketAddr, request: String) -> String {
        let mut stream = TcpStream::connect(gate).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply).await;
        reply
    }

    #[tokio::test]
    async fn internal_destinations_are_refused_however_they_are_spelled() {
        let (gate, _task) = start(super::super::is_internal_ip).await.unwrap();
        let port = origin().await.port();
        for host in ["127.0.0.1", "localhost", "[::1]", "2130706433", "0x7f.1", "169.254.169.254"] {
            for request in [
                format!("CONNECT {host}:{port} HTTP/1.1\r\n\r\n"),
                format!("GET http://{host}:{port}/ HTTP/1.1\r\nHost: {host}\r\n\r\n"),
            ] {
                let reply = ask(gate, request.clone()).await;
                assert!(reply.starts_with("HTTP/1.1 403"), "{request:?} -> {reply:?}");
            }
        }
    }

    #[tokio::test]
    async fn permitted_destinations_get_through() {
        let (gate, _task) = start(|_| false).await.unwrap();

        let to = origin().await;
        let plain = format!(
            "GET http://{to}/a?b=1 HTTP/1.1\r\nHost: {to}\r\nProxy-Connection: keep-alive\r\n\r\n"
        );
        let reply = ask(gate, plain).await;
        assert!(reply.contains("saw GET /a?b=1 HTTP/1.1"), "{reply:?}");
        assert!(reply.contains("Connection: close") && !reply.contains("Proxy-"), "{reply:?}");

        let to = origin().await;
        let tunnel = format!("CONNECT {to} HTTP/1.1\r\n\r\nGET /inner HTTP/1.1\r\n\r\n");
        let reply = ask(gate, tunnel).await;
        assert!(reply.starts_with("HTTP/1.1 200 Connection Established"), "{reply:?}");
        assert!(reply.contains("saw GET /inner"), "{reply:?}");
    }

    #[tokio::test]
    async fn nonsense_is_rejected() {
        let (gate, _task) = start(|_| false).await.unwrap();
        for request in ["GET / HTTP/1.1\r\n\r\n", "GET ftp://a.dev/ HTTP/1.1\r\n\r\n", "\r\n\r\n"] {
            assert!(ask(gate, request.into()).await.starts_with("HTTP/1.1 400"), "{request:?}");
        }
    }
}
