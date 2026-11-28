//! The network as the assistant sees it. `kb-service` owns the one real HTTP client (its `Http` trait: ureq with rustls, the
//! recorded answers of the scenarios) and cannot be a dependency of this crate, so the few types the providers need are
//! defined here and `kb-service` adapts its client to [`HttpClient`] (`ops/assistant.rs`). Nothing is copied into a second
//! network stack: the adapter only converts between the two sets of types.
use std::time::Duration;

/// Header names whose values are secrets; [`Request`]'s `Debug` hides them.
const SECRET_HEADERS: [&str; 3] = ["authorization", "x-api-key", "proxy-authorization"];

#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Longest reply body accepted.
    pub max_body: usize,
    /// Time for the whole call.
    pub timeout: Duration,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(n, v)| (n.as_str(), if SECRET_HEADERS.iter().any(|s| n.eq_ignore_ascii_case(s)) { "<hidden>" } else { v.as_str() }))
            .collect();
        f.debug_struct("Request").field("method", &self.method).field("url", &self.url).field("headers", &headers).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// The first header called `name` (case does not matter).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// 2xx, as `Response.ok`.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Why no answer came. The text of `Network` is for the person to read next to "Can't reach ...": it never holds a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Network(String),
    Timeout,
    TooLarge,
    /// The job was cancelled (the lock, or the person stopped it).
    Cancelled,
}

pub trait HttpClient: Send + Sync {
    /// One request, the whole reply (any status is a reply).
    fn send(&self, req: Request) -> Result<Response, Failure>;

    /// One request whose reply is read line by line (server-sent events): `line` gets each line without its line ending (blank
    /// lines too). Returns the status; the lines of a non-2xx reply are delivered the same way. `Failure::Cancelled` once
    /// `cancelled` says so, checked between lines. (Used by the chat calls, `providers::{claude_chat, openai_chat}`.)
    fn stream(&self, req: Request, cancelled: &dyn Fn() -> bool, line: &mut dyn FnMut(&str)) -> Result<u16, Failure>;

    /// Waits `ms` milliseconds (a retry's pause); `false` when cancelled meanwhile. A test client does not wait.
    fn pause(&self, ms: u64, cancelled: &dyn Fn() -> bool) -> bool {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < end {
            if cancelled() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20).min(end.saturating_duration_since(std::time::Instant::now())));
        }
        !cancelled()
    }
}
