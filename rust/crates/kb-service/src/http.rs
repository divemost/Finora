//! The one HTTP client of the app (ECB rates, assistant providers, updater, WebDAV), behind the [`Http`] trait so that the
//! scenarios and tests serve recorded answers ([`FakeHttp`]) and nothing in the test suite touches the network.
//!
//! [`UreqHttp`] is blocking `ureq` 3 with rustls (the `ring` provider) and the operating system's trust store
//! (`rustls-platform-verifier`: Windows CryptoAPI, macOS Security.framework, the system certificate files on Linux). Proxies
//! come from `HTTPS_PROXY` / `ALL_PROXY` and, on Windows, the registry; a PAC script is not evaluated. Decision and reasons:
//! docs/rust-port-plan.md section 11.2 (O0).
//!
//! Calls block their thread: they run on job threads (`jobs.rs`), never on the database worker.
use crate::jobs::Cancel;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A reply is refused above this many bytes unless the request says otherwise.
pub const DEFAULT_MAX_BODY: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Longest reply body `send` accepts (`HttpError::TooLarge` above it).
    pub max_body: usize,
    /// Time for the whole call; `None` is the client's default of 60 seconds.
    pub timeout: Option<Duration>,
    /// The hosts (lower case) the request and every redirect of it may go to; any other is refused before it is called.
    /// `None` is any host.
    pub only_hosts: Option<Vec<String>>,
}

impl HttpRequest {
    pub fn new(method: &str, url: &str) -> Self {
        Self {
            method: method.to_owned(),
            url: url.to_owned(),
            headers: Vec::new(),
            body: None,
            max_body: DEFAULT_MAX_BODY,
            timeout: None,
            only_hosts: None,
        }
    }

    pub fn get(url: &str) -> Self {
        Self::new("GET", url)
    }

    pub fn post(url: &str, body: Vec<u8>) -> Self {
        Self { body: Some(body), ..Self::new("POST", url) }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Limits the request, and the redirects it follows, to these hosts.
    pub fn only_hosts(mut self, hosts: &[&str]) -> Self {
        self.only_hosts = Some(hosts.iter().map(|h| (*h).to_owned()).collect());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first header called `name` (case does not matter).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// No connection, DNS, TLS or protocol failure. The text is for the log, not for the person.
    Network(String),
    Timeout,
    /// The reply body is longer than `max_body`.
    TooLarge,
    /// The job was cancelled (the person locked the app or asked to stop).
    Cancelled,
    /// [`FakeHttp`] only: the call does not match the next recorded answer.
    Unexpected(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(why) => write!(f, "network error: {why}"),
            Self::Timeout => f.write_str("the request timed out"),
            Self::TooLarge => f.write_str("the reply is too large"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Unexpected(why) => write!(f, "unexpected request: {why}"),
        }
    }
}

impl std::error::Error for HttpError {}

pub trait Http: Send + Sync {
    /// One request, the whole reply (any status: a 404 is a response, not an error).
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, HttpError>;

    /// One request whose reply is read line by line (server-sent events): `line` gets every line without its line ending
    /// (blank lines too). Returns the status; the lines of a non-2xx reply are delivered the same way. Stops with
    /// `HttpError::Cancelled` when `cancel` is set, checked between lines.
    fn stream(&self, req: HttpRequest, cancel: &Cancel, line: &mut dyn FnMut(&str)) -> Result<u16, HttpError>;
}

/// No network: every call fails. The default of a service whose app gave it no client.
pub struct NoHttp;

impl Http for NoHttp {
    fn send(&self, _req: HttpRequest) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Network("no HTTP client".into()))
    }

    fn stream(&self, _req: HttpRequest, _cancel: &Cancel, _line: &mut dyn FnMut(&str)) -> Result<u16, HttpError> {
        Err(HttpError::Network("no HTTP client".into()))
    }
}

/// The real client.
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl Default for UreqHttp {
    fn default() -> Self {
        Self::new()
    }
}

impl UreqHttp {
    pub fn new() -> Self {
        use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .user_agent("Kasboek")
            .timeout_global(Some(Duration::from_secs(60)))
            // Redirects are followed by `call`, which drops secret headers when the origin changes.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .build()
            .new_agent();
        Self { agent }
    }

    /// One request, following up to [`MAX_REDIRECTS`] redirects by hand: a header that may hold a secret (an API key, a
    /// token, cookies) is only sent on to the origin it was meant for, and a redirect from https to http is refused.
    fn call(&self, req: &HttpRequest) -> Result<Reply, HttpError> {
        let started = Instant::now();
        let total = req.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let (mut url, mut method, mut headers, mut body) = (req.url.clone(), req.method.clone(), req.headers.clone(), req.body.clone());
        host_allowed(req, &url)?;
        for _ in 0..=MAX_REDIRECTS {
            let left = total.checked_sub(started.elapsed()).filter(|d| !d.is_zero()).ok_or(HttpError::Timeout)?;
            let response = self.once(&method, &url, &headers, body.clone(), left, req.max_body)?;
            let status = response.status();
            let location = response.location();
            let (true, Some(location)) = (matches!(status, 301 | 302 | 303 | 307 | 308), location) else { return Ok(response) };
            let next = next_hop(&url, &location)?;
            host_allowed(req, &next)?;
            let same_origin = origin_of(&url) == origin_of(&next);
            let to_get = status == 303 || (matches!(status, 301 | 302) && method == "POST");
            if to_get {
                if method != "HEAD" {
                    method = "GET".into();
                }
                body = None;
                headers.retain(|(n, _)| !n.eq_ignore_ascii_case("content-type") && !n.eq_ignore_ascii_case("content-length"));
            } else if body.is_some() && !same_origin {
                return Err(HttpError::Network("refusing to send a request body to another site".into()));
            }
            if !same_origin {
                headers.retain(|(n, _)| SAFE_ACROSS_ORIGINS.iter().any(|s| n.eq_ignore_ascii_case(s)));
            }
            url = next;
        }
        Err(HttpError::Network("too many redirects".into()))
    }

    fn once(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
        timeout: Duration,
        max_body: usize,
    ) -> Result<Reply, HttpError> {
        use ureq::RequestExt;
        // WebDAV's methods are not ones `ureq` will send: the same rules, a client of their own (http_raw.rs).
        if !crate::http_raw::is_standard(method) {
            return crate::http_raw::request(method, url, headers, body.as_deref(), timeout, max_body).map(Reply::Raw);
        }
        let mut builder = ureq::http::Request::builder().method(method).uri(url);
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let request = builder.body(body.unwrap_or_default()).map_err(|e| HttpError::Network(e.to_string()))?;
        request.with_agent(&self.agent).configure().timeout_global(Some(timeout)).run().map(Reply::Ureq).map_err(map_error)
    }
}

/// What one request got back: from `ureq`, or from the client of `http_raw.rs` (whose body is read already).
enum Reply {
    Ureq(ureq::http::Response<ureq::Body>),
    Raw(crate::http_raw::RawReply),
}

impl Reply {
    fn status(&self) -> u16 {
        match self {
            Self::Ureq(r) => r.status().as_u16(),
            Self::Raw(r) => r.status,
        }
    }

    fn location(&self) -> Option<String> {
        match self {
            Self::Ureq(r) => r.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_owned),
            Self::Raw(r) => r.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("location")).map(|(_, v)| v.clone()),
        }
    }
}

/// Redirects followed per call.
const MAX_REDIRECTS: usize = 5;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// The headers that go along to another origin after a redirect; everything else (keys, tokens, cookies) stays behind.
const SAFE_ACROSS_ORIGINS: [&str; 4] = ["accept", "accept-language", "user-agent", "range"];

/// `(scheme, host, port)` of a URL, lower case, with the default port filled in.
fn origin_of(url: &str) -> Option<(String, String, u16)> {
    let uri: ureq::http::Uri = url.parse().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let port = uri.port_u16().unwrap_or(if scheme == "https" { 443 } else { 80 });
    Some((scheme, uri.host()?.to_ascii_lowercase(), port))
}

/// Refuses a URL whose host is not one the request is limited to.
fn host_allowed(req: &HttpRequest, url: &str) -> Result<(), HttpError> {
    let Some(hosts) = &req.only_hosts else { return Ok(()) };
    match origin_of(url) {
        Some((_, host, _)) if hosts.contains(&host) => Ok(()),
        _ => Err(HttpError::Network("refusing to go to a host that is not allowed".into())),
    }
}

/// The URL a redirect from `from` points to (`location` may be relative). A redirect from https to anything else is refused.
fn next_hop(from: &str, location: &str) -> Result<String, HttpError> {
    let bad = || HttpError::Network("the redirect is not a usable address".into());
    let uri: ureq::http::Uri = from.parse().map_err(|_| bad())?;
    let (scheme, authority) = (uri.scheme_str().ok_or_else(bad)?, uri.authority().ok_or_else(bad)?);
    let has_scheme =
        location.split_once(':').is_some_and(|(s, _)| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b)));
    let next = if has_scheme {
        location.to_owned()
    } else if let Some(rest) = location.strip_prefix("//") {
        format!("{scheme}://{rest}")
    } else if location.starts_with('/') {
        format!("{scheme}://{authority}{location}")
    } else {
        let dir = uri.path().rsplit_once('/').map_or("", |(d, _)| d);
        format!("{scheme}://{authority}{dir}/{location}")
    };
    let to = origin_of(&next).ok_or_else(bad)?;
    if scheme.eq_ignore_ascii_case("https") && to.0 != "https" {
        return Err(HttpError::Network("refusing a redirect from https to http".into()));
    }
    if to.0 != "http" && to.0 != "https" {
        return Err(bad());
    }
    Ok(next)
}

fn map_error(e: ureq::Error) -> HttpError {
    match e {
        ureq::Error::Timeout(_) => HttpError::Timeout,
        ureq::Error::BodyExceedsLimit(_) => HttpError::TooLarge,
        other => HttpError::Network(other.to_string()),
    }
}

fn headers_of(response: &ureq::http::Response<ureq::Body>) -> Vec<(String, String)> {
    response.headers().iter().filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned()))).collect()
}

impl Http for UreqHttp {
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        match self.call(&req)? {
            Reply::Ureq(mut response) => {
                let (status, headers) = (response.status().as_u16(), headers_of(&response));
                let body = response.body_mut().with_config().limit(req.max_body as u64).read_to_vec().map_err(map_error)?;
                Ok(HttpResponse { status, headers, body })
            }
            Reply::Raw(raw) => Ok(HttpResponse { status: raw.status, headers: raw.headers, body: raw.body }),
        }
    }

    fn stream(&self, req: HttpRequest, cancel: &Cancel, line: &mut dyn FnMut(&str)) -> Result<u16, HttpError> {
        let mut response = match self.call(&req)? {
            Reply::Ureq(response) => response,
            // A method that streams is never one of these (they answer whole).
            Reply::Raw(raw) => {
                for text in String::from_utf8_lossy(&raw.body).lines() {
                    if cancel.is_cancelled() {
                        return Err(HttpError::Cancelled);
                    }
                    line(text);
                }
                return Ok(raw.status);
            }
        };
        let status = response.status().as_u16();
        let mut reader = BufReader::new(response.body_mut().as_reader());
        let mut text = String::new();
        loop {
            if cancel.is_cancelled() {
                return Err(HttpError::Cancelled);
            }
            text.clear();
            match reader.read_line(&mut text) {
                Ok(0) => return Ok(status),
                Ok(_) => line(text.trim_end_matches(['\r', '\n'])),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Err(HttpError::Timeout),
                Err(e) => return Err(HttpError::Network(e.to_string())),
            }
        }
    }
}

/// One recorded answer of a scenario's `http` list: `{"url", "status"?, "body"? | "sse"? | "bodyBase64"?, "hang"?}`. `sse` is a list of
/// event data strings and is served as `data: <text>` lines each followed by a blank line; `bodyBase64` is a binary body (a ZIP).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub url: String,
    pub status: u16,
    pub body: Vec<u8>,
    /// A stream that sends its lines and then stays open until the caller cancels (`"hang": true`): for a scenario that stops an
    /// answer half way.
    pub hang: bool,
}

impl Recorded {
    pub fn new(url: &str, status: u16, body: &str) -> Self {
        Self { url: url.to_owned(), status, body: body.as_bytes().to_vec(), hang: false }
    }

    /// From the scenario JSON (`status` defaults to 200, `body` to the empty string).
    pub fn from_json(entry: &serde_json::Value) -> Option<Self> {
        let url = entry.get("url")?.as_str()?.to_owned();
        let status = entry.get("status").and_then(serde_json::Value::as_u64).unwrap_or(200) as u16;
        if let Some(encoded) = entry.get("bodyBase64").and_then(serde_json::Value::as_str) {
            return Some(Self { url, status, body: kb_crypto::encoding::base64_decode(encoded)?, hang: false });
        }
        let body = match entry.get("sse").and_then(serde_json::Value::as_array) {
            Some(events) => events.iter().filter_map(serde_json::Value::as_str).map(|e| format!("data: {e}\n\n")).collect(),
            None => entry.get("body").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned(),
        };
        let hang = entry.get("hang").and_then(serde_json::Value::as_bool).unwrap_or(false);
        Some(Self { url, status, body: body.into_bytes(), hang })
    }
}

/// Replays recorded answers in order, one per request, and keeps the requests it saw. A request whose URL is not the next
/// recorded one (or with none left) fails with `HttpError::Unexpected`, so a scenario also pins the calls an operation makes.
#[derive(Default)]
pub struct FakeHttp {
    answers: Mutex<VecDeque<Recorded>>,
    seen: Mutex<Vec<HttpRequest>>,
}

impl FakeHttp {
    pub fn new(answers: Vec<Recorded>) -> Self {
        Self { answers: Mutex::new(answers.into()), seen: Mutex::new(Vec::new()) }
    }

    /// The requests received so far, in order.
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn next(&self, req: &HttpRequest) -> Result<Recorded, HttpError> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).push(req.clone());
        match self.answers.lock().unwrap_or_else(|e| e.into_inner()).pop_front() {
            Some(answer) if answer.url == req.url => Ok(answer),
            Some(answer) => Err(HttpError::Unexpected(format!("{} {} (the next answer is for {})", req.method, req.url, answer.url))),
            None => Err(HttpError::Unexpected(format!("{} {} (no answer left)", req.method, req.url))),
        }
    }
}

impl Http for FakeHttp {
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        let answer = self.next(&req)?;
        if answer.body.len() > req.max_body {
            return Err(HttpError::TooLarge);
        }
        Ok(HttpResponse { status: answer.status, headers: Vec::new(), body: answer.body })
    }

    fn stream(&self, req: HttpRequest, cancel: &Cancel, line: &mut dyn FnMut(&str)) -> Result<u16, HttpError> {
        let answer = self.next(&req)?;
        for text in String::from_utf8_lossy(&answer.body).lines() {
            if cancel.is_cancelled() {
                return Err(HttpError::Cancelled);
            }
            line(text);
        }
        // A stream that does not end until it is cancelled.
        if answer.hang {
            while !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            return Err(HttpError::Cancelled);
        }
        Ok(answer.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{channel, Receiver};

    /// The length of the body a request announces, once its head is complete: (end of the head, Content-Length).
    fn head_of(seen: &[u8]) -> Option<(usize, usize)> {
        let end = seen.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
        let head = String::from_utf8_lossy(&seen[..end]).to_lowercase();
        let length = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        Some((end, length))
    }

    /// A server on a free loopback port that answers each connection with the next reply and sends back the request it read.
    /// It reads the whole request, body included, before it answers: closing a connection with unread data makes Windows reset it
    /// and the client then reports the reset instead of the reply.
    fn serve(replies: Vec<String>) -> (u16, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((mut conn, _)) = listener.accept() else { return };
                let mut seen = Vec::new();
                let mut buf = [0u8; 1024];
                while !head_of(&seen).is_some_and(|(end, length)| seen.len() >= end + length) {
                    match conn.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => seen.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&seen).to_lowercase());
                let _ = conn.write_all(reply.as_bytes());
            }
        });
        (port, rx)
    }

    fn redirect(status: u16, to: &str) -> String {
        format!("HTTP/1.1 {status} Moved\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";

    #[test]
    fn a_redirect_to_another_origin_leaves_secret_headers_behind() {
        let (b, seen_b) = serve(vec![OK.into()]);
        let (a, seen_a) = serve(vec![redirect(302, &format!("http://127.0.0.1:{b}/next"))]);
        let req = HttpRequest::get(&format!("http://127.0.0.1:{a}/start")).header("x-api-key", "SECRET-1").header("Accept", "text/plain");
        let answer = UreqHttp::new().send(req).unwrap();
        assert_eq!((answer.status, answer.body), (200, b"ok".to_vec()));
        let (first, second) = (seen_a.recv().unwrap(), seen_b.recv().unwrap());
        assert!(first.contains("x-api-key: secret-1"));
        assert!(second.starts_with("get /next "), "{second}");
        assert!(!second.contains("secret-1") && !second.contains("x-api-key"), "{second}");
        assert!(second.contains("accept: text/plain"));
    }

    #[test]
    fn a_redirect_within_the_origin_keeps_the_headers() {
        let (a, seen) = serve(vec![redirect(307, "/again"), OK.into()]);
        let req = HttpRequest::get(&format!("http://127.0.0.1:{a}/start")).header("x-api-key", "SECRET-2");
        assert_eq!(UreqHttp::new().send(req).unwrap().status, 200);
        let (first, second) = (seen.recv().unwrap(), seen.recv().unwrap());
        assert!(first.contains("x-api-key: secret-2") && second.contains("x-api-key: secret-2") && second.starts_with("get /again "));
    }

    #[test]
    fn a_post_is_not_sent_on_to_another_origin_and_a_303_turns_into_a_get() {
        let (b, _seen_b) = serve(vec![OK.into()]);
        let (a, _seen_a) = serve(vec![redirect(307, &format!("http://127.0.0.1:{b}/x"))]);
        let err = UreqHttp::new().send(HttpRequest::post(&format!("http://127.0.0.1:{a}/"), b"secret body".to_vec())).unwrap_err();
        assert!(matches!(err, HttpError::Network(m) if m.contains("request body")));
        let (a, seen) = serve(vec![redirect(303, "/get"), OK.into()]);
        let req = HttpRequest::post(&format!("http://127.0.0.1:{a}/"), b"x".to_vec()).header("Content-Type", "application/json");
        assert_eq!(UreqHttp::new().send(req).unwrap().status, 200);
        let _ = seen.recv().unwrap();
        let second = seen.recv().unwrap();
        assert!(second.starts_with("get /get ") && !second.contains("content-type"), "{second}");
    }

    #[test]
    fn a_request_limited_to_hosts_refuses_other_hosts_before_calling_them() {
        // The first host is fine, the redirect goes elsewhere: the second host is never called.
        let (a, _seen) = serve(vec![redirect(302, "http://evil.invalid/next")]);
        let req = HttpRequest::get(&format!("http://127.0.0.1:{a}/start")).only_hosts(&["127.0.0.1"]);
        let err = UreqHttp::new().send(req).unwrap_err();
        assert!(matches!(err, HttpError::Network(m) if m.contains("not allowed")));
        let err = UreqHttp::new().send(HttpRequest::get("http://evil.invalid/").only_hosts(&["api.github.com"])).unwrap_err();
        assert!(matches!(err, HttpError::Network(m) if m.contains("not allowed")));
        let (b, _seen) = serve(vec![OK.into()]);
        let ok = UreqHttp::new().send(HttpRequest::get(&format!("http://127.0.0.1:{b}/")).only_hosts(&["127.0.0.1"])).unwrap();
        assert_eq!(ok.status, 200);
    }

    #[test]
    fn redirects_are_limited() {
        let (a, _seen) = serve((0..=MAX_REDIRECTS).map(|_| redirect(302, "/loop")).collect());
        let err = UreqHttp::new().send(HttpRequest::get(&format!("http://127.0.0.1:{a}/"))).unwrap_err();
        assert!(matches!(err, HttpError::Network(m) if m.contains("too many")));
    }

    #[test]
    fn next_hop_resolves_addresses_and_refuses_a_downgrade() {
        assert_eq!(next_hop("https://a.example/x/y?q=1", "/z").unwrap(), "https://a.example/z");
        assert_eq!(next_hop("https://a.example/x/y", "z").unwrap(), "https://a.example/x/z");
        assert_eq!(next_hop("https://a.example/x", "//b.example/p").unwrap(), "https://b.example/p");
        assert_eq!(next_hop("http://a.example/x", "https://b.example/").unwrap(), "https://b.example/");
        assert!(matches!(next_hop("https://a.example/x", "http://b.example/"), Err(HttpError::Network(m)) if m.contains("https to http")));
        assert!(next_hop("https://a.example/x", "ftp://b.example/").is_err());
        assert_ne!(origin_of("https://a.example/"), origin_of("https://a.example:444/"));
        assert_eq!(origin_of("https://A.example/"), origin_of("https://a.example:443/"));
    }

    #[test]
    fn a_redirect_to_a_blob_address_is_refused_without_overflowing_the_stack() {
        let nested = format!("{}https://example.com/", "blob:".repeat(10_000));
        let refused = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                ["blob:https://example.com/", "blob:ws://example.com/", nested.as_str()]
                    .iter()
                    .all(|to| next_hop("https://a.example/x", to).is_err() && next_hop("http://a.example/x", to).is_err())
            })
            .unwrap()
            .join()
            .expect("no stack overflow");
        assert!(refused);
    }
}
