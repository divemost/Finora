//! HTTP/1.1 for the methods `ureq` refuses: its protocol layer only knows the standard ones, and WebDAV needs PROPFIND, MKCOL and
//! MOVE. One request per connection (`Connection: close`), over a plain socket for `http://` (a NAS in the home network) or over TLS
//! for `https://`, verified against the operating system's trust store exactly as the client of `http.rs` does (the same
//! `rustls-platform-verifier`, the same `ring` provider); verification is never switched off. An `https://` request goes through the
//! proxy of `HTTPS_PROXY` / `ALL_PROXY` with CONNECT when one is set (the registry proxy of Windows and PAC scripts are not read here,
//! as `http.rs` documents). Heads, headers and bodies are bounded; redirects are the caller's (`http.rs` follows them under its policy).
use crate::http::HttpError;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// The longest status line and header block accepted.
const MAX_HEAD: usize = 64 * 1024;

pub(crate) struct RawReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Whether `ureq` can send this method itself.
pub(crate) fn is_standard(method: &str) -> bool {
    ["GET", "HEAD", "POST", "PUT", "DELETE", "OPTIONS", "PATCH"].iter().any(|m| m.eq_ignore_ascii_case(method))
}

fn net(e: impl std::fmt::Display) -> HttpError {
    HttpError::Network(e.to_string())
}

fn io(e: std::io::Error) -> HttpError {
    match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => HttpError::Timeout,
        _ => net(e),
    }
}

static TLS: LazyLock<Result<Arc<rustls::ClientConfig>, String>> = LazyLock::new(|| {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls_platform_verifier::Verifier::new(provider.clone()).map_err(|e| e.to_string())?;
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(rustls::ALL_VERSIONS)
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok(Arc::new(config))
});

/// `host:port` of the proxy for an `https://` request, from the environment; none for a computer on this machine.
fn proxy_for(host: &str) -> Option<String> {
    if host == "localhost" || host.starts_with("127.") || host == "[::1]" {
        return None;
    }
    let value =
        ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"].iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))?;
    let uri: ureq::http::Uri = if value.contains("://") { value.parse().ok()? } else { format!("http://{value}").parse().ok()? };
    // Only a plain `http://` proxy (CONNECT to it is in the clear; the TLS to the server is inside).
    if uri.scheme_str().is_some_and(|s| s != "http") {
        return None;
    }
    let authority = uri.authority()?;
    Some(format!("{}:{}", authority.host(), authority.port_u16().unwrap_or(80)))
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => match s.read(buf) {
                // A server that closes without the TLS goodbye ends its body there.
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(0),
                other => other,
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

fn connect(addr: &str, deadline: Instant) -> Result<TcpStream, HttpError> {
    let mut last = HttpError::Network("no address".into());
    for target in addr.to_socket_addrs().map_err(net)? {
        let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or(HttpError::Timeout)?;
        match TcpStream::connect_timeout(&target, left) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = io(e),
        }
    }
    Err(last)
}

fn set_timeouts(stream: &TcpStream, deadline: Instant) -> Result<(), HttpError> {
    let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or(HttpError::Timeout)?;
    stream.set_read_timeout(Some(left)).map_err(io)?;
    stream.set_write_timeout(Some(left)).map_err(io)
}

/// One line (up to the line ending) of the head, counted against the head's budget.
fn head_line<R: BufRead>(reader: &mut R, budget: &mut usize) -> Result<String, HttpError> {
    let mut line = Vec::new();
    let read = reader.by_ref().take(*budget as u64 + 1).read_until(b'\n', &mut line).map_err(io)?;
    if read == 0 {
        return Err(net("the connection closed before the answer"));
    }
    if read > *budget {
        return Err(net("the answer's head is too long"));
    }
    *budget -= read;
    Ok(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_owned())
}

/// The status and the headers of an answer; an interim `100 Continue` is skipped.
fn read_head<R: BufRead>(reader: &mut R) -> Result<(u16, Vec<(String, String)>), HttpError> {
    let mut budget = MAX_HEAD;
    loop {
        let status_line = head_line(reader, &mut budget)?;
        let mut parts = status_line.split_whitespace();
        let (version, code) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let status: u16 = code.parse().map_err(|_| net("the answer is not HTTP"))?;
        if !version.starts_with("HTTP/1.") {
            return Err(net("the answer is not HTTP/1"));
        }
        let mut headers = Vec::new();
        loop {
            let line = head_line(reader, &mut budget)?;
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_owned(), value.trim().to_owned()));
            }
        }
        if status != 100 {
            return Ok((status, headers));
        }
    }
}

/// A body read in full, at most `max` bytes: by Content-Length, chunked, or to the end of the connection.
fn read_body<R: BufRead>(reader: &mut R, headers: &[(String, String)], max: usize) -> Result<Vec<u8>, HttpError> {
    let header = |n: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str());
    let mut body = Vec::new();
    if header("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        loop {
            let mut budget = 1024;
            let size_line = head_line(reader, &mut budget)?;
            let size = usize::from_str_radix(size_line.split(';').next().unwrap_or_default().trim(), 16).map_err(|_| net("a bad chunk"))?;
            if size == 0 {
                // Trailers, up to the empty line.
                let mut trailer = MAX_HEAD;
                while !head_line(reader, &mut trailer)?.is_empty() {}
                return Ok(body);
            }
            if body.len().saturating_add(size) > max {
                return Err(HttpError::TooLarge);
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader.read_exact(&mut body[start..]).map_err(io)?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).map_err(io)?;
        }
    }
    if let Some(length) = header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        if length > max {
            return Err(HttpError::TooLarge);
        }
        body.resize(length, 0);
        reader.read_exact(&mut body).map_err(io)?;
        return Ok(body);
    }
    reader.take(max as u64 + 1).read_to_end(&mut body).map_err(io)?;
    if body.len() > max {
        return Err(HttpError::TooLarge);
    }
    Ok(body)
}

/// A header name or value that could split the request.
fn safe(text: &str) -> bool {
    !text.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

pub(crate) fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout: Duration,
    max_body: usize,
) -> Result<RawReply, HttpError> {
    let deadline = Instant::now() + timeout;
    let uri: ureq::http::Uri = url.parse().map_err(net)?;
    let https = match uri.scheme_str() {
        Some("https") => true,
        Some("http") => false,
        _ => return Err(net("not an http or https address")),
    };
    let host = uri.host().ok_or_else(|| net("no host"))?.to_owned();
    let port = uri.port_u16().unwrap_or(if https { 443 } else { 80 });
    let target = uri.path_and_query().map_or("/", |p| p.as_str());
    if !method.bytes().all(|b| b.is_ascii_alphabetic()) || !safe(target) {
        return Err(net("the request is not valid"));
    }

    // The way to the server: straight, or CONNECT through the proxy for https.
    let socket_addr = format!("{host}:{port}");
    let stream = match proxy_for(&host.to_ascii_lowercase()).filter(|_| https) {
        Some(proxy) => {
            let mut stream = connect(&proxy, deadline)?;
            set_timeouts(&stream, deadline)?;
            write!(stream, "CONNECT {socket_addr} HTTP/1.1\r\nHost: {socket_addr}\r\n\r\n").map_err(io)?;
            let mut reader = BufReader::new(&stream);
            let (status, _) = read_head(&mut reader)?;
            if !(200..300).contains(&status) {
                return Err(net(format!("the proxy refused the connection (HTTP {status})")));
            }
            // Nothing the proxy sent may be left in the buffer: the next bytes are the server's TLS.
            if !reader.buffer().is_empty() {
                return Err(net("the proxy sent more than it should"));
            }
            drop(reader);
            stream
        }
        None => connect(&socket_addr, deadline)?,
    };
    set_timeouts(&stream, deadline)?;
    let mut stream = if https {
        let config = TLS.as_ref().map_err(|e| net(format!("TLS could not start: {e}")))?.clone();
        let name = rustls::pki_types::ServerName::try_from(host.trim_matches(['[', ']']).to_owned()).map_err(net)?;
        let connection = rustls::ClientConnection::new(config, name).map_err(net)?;
        Stream::Tls(Box::new(rustls::StreamOwned::new(connection, stream)))
    } else {
        Stream::Plain(stream)
    };

    let default_port = if https { 443 } else { 80 };
    let host_header = if port == default_port { host.clone() } else { format!("{host}:{port}") };
    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: Kasboek\r\nConnection: close\r\n");
    for (name, value) in headers {
        let own = ["host", "content-length", "connection", "transfer-encoding", "user-agent"].iter().any(|n| name.eq_ignore_ascii_case(n));
        if own || !safe(name) || !safe(value) || name.contains(':') {
            continue;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if body.is_some() || !matches!(method, "GET" | "HEAD" | "DELETE") {
        head.push_str(&format!("Content-Length: {}\r\n", body.map_or(0, <[u8]>::len)));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).map_err(io)?;
    if let Some(body) = body {
        stream.write_all(body).map_err(io)?;
    }
    stream.flush().map_err(io)?;

    let mut reader = BufReader::new(stream);
    let (status, reply_headers) = read_head(&mut reader)?;
    let no_body = method == "HEAD" || status == 204 || status == 304 || (100..200).contains(&status);
    let body = if no_body { Vec::new() } else { read_body(&mut reader, &reply_headers, max_body)? };
    Ok(RawReply { status, headers: reply_headers, body })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A server on a free loopback port that reads the whole request (head and body) before it answers: closing with unread data
    /// makes Windows reset the connection.
    fn serve(reply: &'static str) -> (u16, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                let n = conn.read(&mut buf).unwrap_or(0);
                seen.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&seen).to_lowercase();
                let Some(end) = text.find("\r\n\r\n") else {
                    if n == 0 {
                        break;
                    }
                    continue;
                };
                let length =
                    text.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
                if seen.len() >= end + 4 + length || n == 0 {
                    break;
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&seen).into_owned());
            let _ = conn.write_all(reply.as_bytes());
        });
        (port, rx)
    }

    #[test]
    fn webdav_methods_go_out_with_their_headers_and_the_answer_is_read_whole() {
        let (port, seen) = serve(
            "HTTP/1.1 207 Multi-Status\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\n<xml>\r\n3\r\n</x\r\n0\r\n\r\n",
        );
        let headers = vec![
            ("Depth".to_owned(), "1".to_owned()),
            ("Authorization".to_owned(), "Basic abc".to_owned()),
            ("Host".to_owned(), "evil".to_owned()),
        ];
        let reply =
            request("PROPFIND", &format!("http://127.0.0.1:{port}/dav/a%20b/"), &headers, Some(b"<body/>"), Duration::from_secs(20), 1024)
                .unwrap();
        assert_eq!((reply.status, reply.body.as_slice()), (207, b"<xml></x".as_slice()));
        let request = seen.recv().unwrap();
        assert!(request.starts_with("PROPFIND /dav/a%20b/ HTTP/1.1\r\n"), "{request}");
        assert!(request.contains(&format!("Host: 127.0.0.1:{port}\r\n")) && !request.contains("evil"));
        assert!(
            request.contains("Depth: 1\r\n")
                && request.contains("Authorization: Basic abc\r\n")
                && request.contains("Content-Length: 7\r\n")
        );
        assert!(request.ends_with("<body/>"));
    }

    #[test]
    fn a_body_over_the_cap_and_a_split_request_are_refused() {
        let (port, _seen) = serve("HTTP/1.1 200 OK\r\nContent-Length: 2000\r\n\r\n");
        let url = format!("http://127.0.0.1:{port}/");
        assert_eq!(request("MKCOL", &url, &[], None, Duration::from_secs(20), 1000).err(), Some(HttpError::TooLarge));
        assert!(request("PROP\r\nFIND", &url, &[], None, Duration::from_secs(20), 1000).is_err());
        assert!(request("MOVE", "ftp://example.com/", &[], None, Duration::from_secs(20), 1000).is_err());
    }

    #[test]
    fn standard_methods_stay_with_the_normal_client() {
        assert!(is_standard("put") && is_standard("GET") && !is_standard("PROPFIND") && !is_standard("MKCOL") && !is_standard("MOVE"));
    }
}
