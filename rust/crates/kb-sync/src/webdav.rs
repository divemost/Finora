//! The WebDAV store (Nextcloud, ownCloud, Synology, QNAP, Koofr, pCloud, a NAS, ...). Port of `WebDavStore` of src/core/sync-store.ts.
//!
//! The network is behind [`Transport`], which the service fills in with its one HTTP client (TLS against the operating system's
//! trust store, never switched off; proxies; redirects that leave a secret header behind). This crate asks it for what it needs
//! and nothing more: the requests are PROPFIND, GET, PUT, MOVE, DELETE and MKCOL, with the user name and password only in the
//! `Authorization` header (never in an address), and every request and redirect limited to the host the person entered.
use crate::error::{SyncError, SyncResult};
use crate::store::{random_suffix, StoreEntry, SyncStore, SYNC_DIR};
use crate::time::parse_date;
use kb_crypto::encoding::base64_encode;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use regex::Regex;
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::LazyLock;
use url::Url;
use zeroize::Zeroizing;

/// One request of the store. The service sends it with the client of the app.
#[derive(Debug, Clone)]
pub struct DavRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Longest reply body accepted.
    pub max_body: usize,
    /// The only host (lower case, as in the address) the request and its redirects may go to.
    pub host: String,
}

#[derive(Debug, Clone)]
pub struct DavResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// No connection, name lookup, TLS or protocol failure, or a refused redirect. For the log line, not for a decision.
    Network(String),
    TooLarge,
    Cancelled,
}

pub trait Transport: Send + Sync {
    /// One request; any status is an answer (a 404 is not an error).
    fn send(&self, req: DavRequest) -> Result<DavResponse, TransportError>;
}

/// What the person enters for a WebDAV server.
pub struct WebDavConfig {
    /// The folder on the server to sync through, e.g. `https://cloud.example.com/remote.php/dav/files/me/`.
    pub url: String,
    pub user: String,
    pub password: Zeroizing<String>,
}

fn private_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let octets = |rest: &str, n: usize| {
        let parts: Vec<&str> = rest.split('.').collect();
        parts.len() == n && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    };
    if h == "localhost" || h == "[::1]" {
        return true;
    }
    if let Some(rest) = h.strip_prefix("127.") {
        return octets(rest, 3);
    }
    if let Some(rest) = h.strip_prefix("10.") {
        return octets(rest, 3);
    }
    if let Some(rest) = h.strip_prefix("192.168.") {
        return octets(rest, 2);
    }
    if let Some(rest) = h.strip_prefix("172.") {
        let (second, tail) = rest.split_once('.').unwrap_or(("", ""));
        let in_range = second.parse::<u8>().is_ok_and(|n| (16..=31).contains(&n)) && second.len() == 2;
        return in_range && octets(tail, 2);
    }
    h.strip_suffix(".local").is_some_and(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// The server address, checked: https, or http only inside the home network (a NAS). Ends with a slash, without a query or fragment.
pub fn normalize_url(input: &str) -> SyncResult<String> {
    let mut u = Url::parse(input.trim())
        .map_err(|_| SyncError::new("webdav.bad_url", "Enter the full address of the WebDAV folder, starting with https://"))?;
    let home = u.scheme() == "http" && u.host_str().is_some_and(private_host);
    if u.scheme() != "https" && !home {
        return Err(SyncError::new(
            "webdav.insecure",
            "Use an https:// address. Plain http:// is only allowed for a server in your home network.",
        ));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(SyncError::new("webdav.bad_url", "Enter the user name and password in their own fields, not in the address."));
    }
    u.set_fragment(None);
    u.set_query(None);
    if !u.path().ends_with('/') {
        let path = format!("{}/", u.path());
        u.set_path(&path);
    }
    Ok(u.to_string())
}

/// `encodeURIComponent`.
const COMPONENT: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');

fn encode_path(path: &str) -> String {
    path.split('/').filter(|p| !p.is_empty()).map(|p| utf8_percent_encode(p, COMPONENT).to_string()).collect::<Vec<_>>().join("/")
}

/// One `<response>` of a PROPFIND answer.
#[derive(Debug, Clone, PartialEq)]
pub struct DavEntry {
    pub href: String,
    pub dir: bool,
    pub mtime: f64,
}

static RESPONSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:[A-Za-z0-9_-]+:)?response\b[^>]*>(.*?)</(?:[A-Za-z0-9_-]+:)?response>").expect("a valid pattern")
});
static HREF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<(?:[A-Za-z0-9_-]+:)?href\b[^>]*>(.*?)</(?:[A-Za-z0-9_-]+:)?href>").expect("a valid pattern"));
static COLLECTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<(?:[A-Za-z0-9_-]+:)?collection\b").expect("a valid pattern"));
static MODIFIED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:[A-Za-z0-9_-]+:)?getlastmodified\b[^>]*>(.*?)</(?:[A-Za-z0-9_-]+:)?getlastmodified>").expect("a valid pattern")
});

/// The parts of a PROPFIND answer Kasboek needs, without an XML library (namespace prefixes vary).
pub fn parse_propfind(xml: &str) -> Vec<DavEntry> {
    let mut out = Vec::new();
    for response in RESPONSE.captures_iter(xml) {
        let body = &response[1];
        let Some(href) = HREF.captures(body).map(|c| c[1].trim().to_owned()).filter(|h| !h.is_empty()) else { continue };
        let mtime = MODIFIED.captures(body).map_or(0.0, |c| parse_date(&c[1]));
        out.push(DavEntry { href: href.replace("&amp;", "&"), dir: COLLECTION.is_match(body), mtime });
    }
    out
}

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getlastmodified/></d:prop></d:propfind>"#;
const OCTET: (&str, &str) = ("Content-Type", "application/octet-stream");
/// What a PROPFIND answer, and the answer to any other request, may weigh.
const MAX_LISTING: usize = 8 * 1024 * 1024;
const MAX_NOTE: usize = 1024 * 1024;

pub struct WebDavStore<'a> {
    label: String,
    root: String,
    host: String,
    auth: Zeroizing<String>,
    transport: &'a dyn Transport,
    made: RefCell<HashSet<String>>,
}

impl<'a> WebDavStore<'a> {
    pub fn new(config: &WebDavConfig, transport: &'a dyn Transport) -> SyncResult<Self> {
        let base = normalize_url(&config.url)?;
        let parsed = Url::parse(&base)
            .map_err(|_| SyncError::new("webdav.bad_url", "Enter the full address of the WebDAV folder, starting with https://"))?;
        let root = parsed
            .join(&format!("{}/", utf8_percent_encode(SYNC_DIR, COMPONENT)))
            .map_err(|_| SyncError::new("webdav.bad_url", "Enter the full address of the WebDAV folder, starting with https://"))?;
        let credentials = Zeroizing::new(format!("{}:{}", config.user, config.password.as_str()));
        let auth = Zeroizing::new(format!("Basic {}", base64_encode(credentials.as_bytes())));
        Ok(Self {
            label: base,
            root: root.to_string(),
            host: parsed.host_str().unwrap_or_default().to_ascii_lowercase(),
            auth,
            transport,
            made: RefCell::default(),
        })
    }

    fn url(&self, path: &str, dir: bool) -> String {
        let p = encode_path(path);
        let slash = if dir && !p.is_empty() { "/" } else { "" };
        format!("{}{p}{slash}", self.root)
    }

    fn req(&self, method: &str, url: &str, body: Option<Vec<u8>>, headers: &[(&str, &str)], max_body: usize) -> SyncResult<DavResponse> {
        let mut all = vec![("Authorization".to_owned(), self.auth.to_string())];
        all.extend(headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())));
        let request = DavRequest { method: method.to_owned(), url: url.to_owned(), headers: all, body, max_body, host: self.host.clone() };
        match self.transport.send(request) {
            Ok(res) if res.status == 401 || res.status == 403 => {
                Err(SyncError::new("webdav.auth", "The WebDAV server didn’t accept the user name or password."))
            }
            Ok(res) => Ok(res),
            Err(TransportError::TooLarge) => {
                Err(SyncError::new("webdav.too_large", "The WebDAV server sent a file that is much too large."))
            }
            Err(TransportError::Cancelled) => Err(SyncError::new("job.cancelled", "The job was cancelled.")),
            Err(TransportError::Network(why)) => {
                Err(SyncError::new("webdav.unreachable", format!("Can’t reach the WebDAV server ({why}).")))
            }
        }
    }

    fn fail(what: &str, res: &DavResponse) -> SyncError {
        SyncError::new("webdav.failed", format!("The WebDAV server refused to {what} (HTTP {}).", res.status))
    }
}

fn ok(res: &DavResponse) -> bool {
    (200..300).contains(&res.status)
}

impl SyncStore for WebDavStore<'_> {
    fn label(&self) -> &str {
        &self.label
    }

    fn read(&self, path: &str, max_len: u64) -> SyncResult<Option<Vec<u8>>> {
        let res = self.req("GET", &self.url(path, false), None, &[], usize::try_from(max_len).unwrap_or(usize::MAX))?;
        if res.status == 404 {
            return Ok(None);
        }
        if !ok(&res) {
            return Err(Self::fail("send a file", &res));
        }
        Ok(Some(res.body))
    }

    fn write(&self, path: &str, data: &[u8]) -> SyncResult<()> {
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let name = parts.pop().unwrap_or_default();
        self.mkdir(&parts.join("/"))?;
        // Upload under a temporary name, then rename over the target, so readers never see half a file.
        parts.push("");
        let tmp = format!("{}.{name}.{}.partial", parts.join("/"), random_suffix());
        let put = self.req("PUT", &self.url(&tmp, false), Some(data.to_vec()), &[OCTET], MAX_NOTE)?;
        if !ok(&put) {
            return Err(Self::fail("store a file", &put));
        }
        let destination = self.url(path, false);
        let moved = self.req("MOVE", &self.url(&tmp, false), None, &[("Destination", &destination), ("Overwrite", "T")], MAX_NOTE)?;
        if ok(&moved) {
            return Ok(());
        }
        // A server without MOVE: write the file directly instead.
        let _ = self.req("DELETE", &self.url(&tmp, false), None, &[], MAX_NOTE);
        let direct = self.req("PUT", &destination, Some(data.to_vec()), &[OCTET], MAX_NOTE)?;
        if ok(&direct) {
            Ok(())
        } else {
            Err(Self::fail("store a file", &direct))
        }
    }

    fn list(&self, dir: &str) -> SyncResult<Vec<StoreEntry>> {
        let url = self.url(dir, true);
        let res = self.req(
            "PROPFIND",
            &url,
            Some(PROPFIND_BODY.as_bytes().to_vec()),
            &[("Depth", "1"), ("Content-Type", "application/xml; charset=utf-8")],
            MAX_LISTING,
        )?;
        if res.status == 404 {
            return Ok(Vec::new());
        }
        if !ok(&res) {
            return Err(Self::fail("list a folder", &res));
        }
        let base = Url::parse(&url)
            .map_err(|_| SyncError::new("webdav.bad_url", "Enter the full address of the WebDAV folder, starting with https://"))?;
        let own = base.path().trim_end_matches('/').to_owned();
        let mut out = Vec::new();
        for e in parse_propfind(&String::from_utf8_lossy(&res.body)) {
            let Ok(href) = base.join(&e.href) else { continue };
            let p = href.path().trim_end_matches('/');
            if p == own {
                continue;
            }
            let Some(rest) = p.strip_prefix(&own).and_then(|r| r.strip_prefix('/')) else { continue };
            let Ok(name) = percent_decode_str(rest).decode_utf8() else { continue };
            if name.is_empty() || name.contains('/') || name.ends_with(".partial") {
                continue;
            }
            out.push(StoreEntry { name: name.into_owned(), dir: e.dir, mtime: e.mtime });
        }
        Ok(out)
    }

    fn mkdir(&self, dir: &str) -> SyncResult<()> {
        let mut path = String::new();
        for part in std::iter::once("").chain(dir.split('/').filter(|p| !p.is_empty())) {
            path = if path.is_empty() { part.to_owned() } else { format!("{path}/{part}") };
            let url = if path.is_empty() { self.root.clone() } else { self.url(&path, true) };
            if self.made.borrow().contains(&url) {
                continue;
            }
            let res = self.req("MKCOL", &url, None, &[], MAX_NOTE)?;
            // 405: it exists already. 301/302 can come back for an existing folder without a final slash.
            if !ok(&res) && !matches!(res.status, 405 | 301 | 302) {
                return Err(Self::fail("create a folder", &res));
            }
            self.made.borrow_mut().insert(url);
        }
        Ok(())
    }

    fn remove(&self, path: &str) -> SyncResult<()> {
        let res = self.req("DELETE", &self.url(path, false), None, &[], MAX_NOTE)?;
        if !ok(&res) && res.status != 404 {
            return Err(Self::fail("remove a file", &res));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_checked_and_made_whole() {
        assert_eq!(
            normalize_url(" https://Cloud.example.com/remote.php/dav/files/me ").unwrap(),
            "https://cloud.example.com/remote.php/dav/files/me/"
        );
        assert_eq!(normalize_url("https://x.example/a/?q=1#f").unwrap(), "https://x.example/a/");
        assert_eq!(normalize_url("http://192.168.1.5:5005/dav").unwrap(), "http://192.168.1.5:5005/dav/");
        assert_eq!(normalize_url("http://nas.local/dav/").unwrap(), "http://nas.local/dav/");
        assert_eq!(normalize_url("http://localhost:8080").unwrap(), "http://localhost:8080/");
        assert_eq!(normalize_url("http://[::1]:8080/x").unwrap(), "http://[::1]:8080/x/");
        for (input, code) in [
            ("http://example.com/dav", "webdav.insecure"),
            ("http://172.32.0.1/", "webdav.insecure"),
            ("http://10.0.0.1.example.com/", "webdav.insecure"),
            ("ftp://example.com/", "webdav.insecure"),
            ("https://me:secret@example.com/", "webdav.bad_url"),
            ("not a url", "webdav.bad_url"),
            ("", "webdav.bad_url"),
        ] {
            assert_eq!(normalize_url(input).unwrap_err().code, code, "{input}");
        }
        assert!(normalize_url("http://172.16.0.1/").is_ok() && normalize_url("http://172.31.255.1/").is_ok());
    }

    #[test]
    fn a_propfind_answer_is_read_with_any_prefix() {
        let xml = r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/Kasboek%20sync/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
          <D:response><D:href>/dav/Kasboek%20sync/abcd1234abcd1234/</D:href><D:propstat><D:prop><D:getlastmodified>Wed, 21 Oct 2026 07:28:00 GMT</D:getlastmodified><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
          <response><href>/dav/Kasboek%20sync/group.json</href><propstat><prop><getlastmodified>2026-10-21T07:28:00.000Z</getlastmodified><resourcetype/></prop></propstat></response>
          <d:response><d:propstat/></d:response><d:response><d:href>/x?a=1&amp;b=2</d:href></d:response></d:multistatus>"#;
        let found = parse_propfind(xml);
        assert_eq!(found.len(), 4);
        assert_eq!((found[0].dir, found[0].mtime), (true, 0.0));
        assert_eq!((found[1].dir, found[1].mtime), (true, 1_792_567_680_000.0));
        assert_eq!((found[2].href.as_str(), found[2].dir, found[2].mtime), ("/dav/Kasboek%20sync/group.json", false, 1_792_567_680_000.0));
        assert_eq!(found[3].href, "/x?a=1&b=2");
    }

    #[test]
    fn paths_are_encoded_like_encode_uri_component() {
        assert_eq!(encode_path("/a b/é(1)!.txt/"), "a%20b/%C3%A9(1)!.txt");
        assert_eq!(encode_path("x/y+z&w"), "x/y%2Bz%26w");
    }
}
