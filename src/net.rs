//! HTTP for the brief.
//!
//! - An honest User-Agent everywhere: Wikimedia refuses default library agents,
//!   and some outlets refuse pretend browsers.
//! - One client for the whole process, so certificates are loaded once and
//!   connections are reused.
//! - Bodies are capped both as received and as decompressed, so one bad server
//!   cannot exhaust a phone's memory.

use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, Error, ResponseExt};

use crate::dates::parse_when;
use crate::proxy;

const USER_AGENT: &str =
    concat!("DailyBrief/", env!("CARGO_PKG_VERSION"), " (personal daily-brief app)");
const MAX_BYTES: usize = 5 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);
const RETRY_STATUSES: [u16; 6] = [408, 429, 500, 502, 503, 504];
/// The brief has a deadline; do not sleep past it.
const MAX_BACKOFF: f64 = 8.0;
/// arXiv's stated limit is one request per 3 s.
const MIN_RATE_LIMIT_BACKOFF: f64 = 3.0;
/// Longer than this, give up instead of waiting.
const MAX_RETRY_AFTER: f64 = 30.0;

const CONNECTIVITY_URL: &str = "http://www.msftconnecttest.com/connecttest.txt";
const CONNECTIVITY_EXPECT: &str = "Microsoft Connect Test";

/// Why no usable body arrived, in words fit for the brief.
#[derive(Debug, Clone, PartialEq)]
pub struct FetchError {
    pub reason: String,
    pub status: Option<u16>,
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

fn fail(reason: impl Into<String>) -> FetchError {
    FetchError { reason: reason.into(), status: None }
}

pub struct Response {
    pub url: String,
    pub body: Vec<u8>,
    pub redirected: bool,
}

pub struct Request<'a> {
    pub url: &'a str,
    pub accept: &'a str,
    pub retries: u32,
    pub timeout: Duration,
}

impl<'a> Request<'a> {
    pub fn new(url: &'a str, accept: &'a str) -> Self {
        Request { url, accept, retries: 2, timeout: TIMEOUT }
    }
}

fn agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        // Deprecated for having no post-quantum key exchange, which news does not
        // need. The alternative is three times the size and needs a C toolchain.
        #[allow(deprecated)]
        let crypto = rustls::crypto::ring::default_provider();
        let tls = TlsConfig::builder()
            .root_certs(root_certs())
            .unversioned_rustls_crypto_provider(crypto.into())
            .build();
        Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .proxy(None)
            .build()
            .new_agent()
    })
}

#[cfg(target_os = "android")]
fn root_certs() -> RootCerts {
    RootCerts::WebPki
}

#[cfg(not(target_os = "android"))]
fn root_certs() -> RootCerts {
    let found = rustls_native_certs::load_native_certs();
    found.certs.iter().map(|c| ureq::tls::Certificate::from_der(c).to_owned()).into()
}

pub fn fetch(url: &str, accept: &str) -> Result<Response, FetchError> {
    fetch_with(Request::new(url, accept))
}

pub fn fetch_json(url: &str) -> Result<Value, FetchError> {
    let body = fetch(url, "application/json")?.body;
    serde_json::from_str(&String::from_utf8_lossy(&body))
        .map_err(|e| fail(format!("invalid JSON: {e}")))
}

/// What one attempt says about the next.
enum Attempt {
    GiveUp(FetchError),
    Retry { error: FetchError, wait: Option<f64> },
}

/// GET with jittered backoff. Naive retries are how a passing 429 becomes a
/// lasting block.
pub fn fetch_with(req: Request) -> Result<Response, FetchError> {
    let mut attempt = 0;
    loop {
        let (error, wait) = match fetch_once(&req) {
            Ok(r) => return Ok(r),
            Err(Attempt::GiveUp(e)) => return Err(e),
            Err(Attempt::Retry { error, wait }) => (error, wait),
        };
        attempt += 1;
        if attempt > req.retries {
            return Err(error);
        }
        let backoff = (f64::from(1u32 << attempt) * (0.5 + jitter())).min(MAX_BACKOFF);
        let mut delay = wait.unwrap_or(backoff);
        if error.status == Some(429) {
            delay = delay.max(MIN_RATE_LIMIT_BACKOFF);
        }
        std::thread::sleep(Duration::from_secs_f64(delay));
    }
}

fn fetch_once(req: &Request) -> Result<Response, Attempt> {
    let retry = |reason: String| Attempt::Retry { error: fail(reason), wait: None };
    let give_up = |reason: String| Attempt::GiveUp(fail(reason));
    let explain = |e: Error| match e {
        Error::Http(_) | Error::BadUri(_) => give_up("invalid address".into()),
        Error::TooManyRedirects => give_up("too many redirects".into()),
        Error::Tls(e) => give_up(format!("TLS failure: {e}")),
        Error::Rustls(e) => give_up(format!("TLS failure: {e}")),
        Error::Timeout(_) => retry(format!("timed out after {}s", req.timeout.as_secs())),
        Error::HostNotFound => retry("network error: host not found".into()),
        Error::Protocol(e) => retry(format!("bad response ({e})")),
        Error::Io(e) => match e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
            Some(tls) => give_up(format!("TLS failure: {tls}")),
            None => retry(format!("network error: {e}")),
        },
        e => retry(format!("network error: {e}")),
    };

    let mut resp = agent()
        .get(req.url)
        .header("Accept", req.accept)
        .header("Accept-Encoding", "gzip")
        .header("Accept-Language", "en-GB,en;q=0.9")
        .config()
        .proxy(proxy::for_request(req.url))
        .timeout_resolve(Some(req.timeout))
        .timeout_connect(Some(req.timeout))
        .timeout_recv_response(Some(req.timeout))
        .timeout_per_read(Some(req.timeout))
        .build()
        .call()
        .map_err(explain)?;

    let header = |name: &str| {
        resp.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_owned()
    };
    let code = resp.status().as_u16();
    if !(200..300).contains(&code) {
        let mut error = FetchError { reason: format!("HTTP {code}"), status: Some(code) };
        if !RETRY_STATUSES.contains(&code) {
            return Err(Attempt::GiveUp(error));
        }
        // If the server wants longer than the brief can wait, say so now rather
        // than spend the other attempts on certain refusals.
        let wait = retry_after(&header("retry-after"));
        if let Some(s) = wait.filter(|s| *s > MAX_RETRY_AFTER) {
            error.reason = format!("HTTP {code}, server asked to wait {s:.0}s");
            return Err(Attempt::GiveUp(error));
        }
        return Err(Attempt::Retry { error, wait });
    }

    let gzip = header("content-encoding").eq_ignore_ascii_case("gzip");
    let date = header("date");
    let url = resp.get_uri().to_string();
    let body = read_capped(resp.body_mut().as_reader()).map_err(|e| match e {
        None => give_up(too_big()),
        Some(e) => explain(Error::from(e)),
    })?;
    let body = if gzip { gunzip(&body).map_err(give_up)? } else { body };
    note_server_date(&date);
    if req.url.starts_with("https") && !url.starts_with("https:") {
        return Err(give_up(format!("redirected off https to {url}")));
    }
    let redirected = url.trim_end_matches('/') != req.url.trim_end_matches('/');
    Ok(Response { url, body, redirected })
}

fn too_big() -> String {
    format!("body exceeded {} MB", MAX_BYTES / 1024 / 1024)
}

/// Read up to the cap. `Err(None)` means there was more.
fn read_capped(r: impl Read) -> Result<Vec<u8>, Option<std::io::Error>> {
    let mut out = Vec::new();
    r.take(MAX_BYTES as u64 + 1).read_to_end(&mut out).map_err(Some)?;
    if out.len() > MAX_BYTES { Err(None) } else { Ok(out) }
}

fn gunzip(raw: &[u8]) -> Result<Vec<u8>, String> {
    read_capped(flate2::read::GzDecoder::new(raw)).map_err(|e| match e {
        None => too_big(),
        // Half a feed must be a named failure, not a mystery parse error.
        Some(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => "gzip stream truncated".into(),
        Some(e) => format!("gzip decode failed: {e}"),
    })
}

/// Retry-After is either seconds or a date. `None` when absent or unusable.
fn retry_after(value: &str) -> Option<f64> {
    let v = value.trim();
    if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
        return v.parse().ok();
    }
    let ms = (parse_when(v)? - chrono::DateTime::from(SystemTime::now())).num_milliseconds();
    Some((ms as f64 / 1000.0).max(0.0))
}

/// 0 to 1, from the randomness the standard library already seeds its maps with.
fn jitter() -> f64 {
    let bits = std::hash::RandomState::new().build_hasher().finish();
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

/// Tell "no network" and "captive portal" apart from "nothing to report".
pub fn online() -> Result<(), String> {
    let req = Request {
        retries: 1,
        timeout: Duration::from_secs(8),
        ..Request::new(CONNECTIVITY_URL, "*/*")
    };
    let body = fetch_with(req).map_err(|e| e.reason)?.body;
    if String::from_utf8_lossy(&body).contains(CONNECTIVITY_EXPECT) {
        Ok(())
    } else {
        Err("captive portal intercepting requests".into())
    }
}

/// Smallest gap seen between this clock and a server's, in minutes. The smallest
/// wins, so one cached response with an old date cannot accuse a correct clock.
static SKEW: Mutex<Option<f64>> = Mutex::new(None);

/// Forget earlier readings. On a phone the process outlives a single run.
pub fn reset_clock_check() {
    *SKEW.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn clock_skew_minutes() -> Option<f64> {
    *SKEW.lock().unwrap_or_else(|e| e.into_inner())
}

fn note_server_date(value: &str) {
    let Some(when) = parse_when(value) else { return };
    let gap = chrono::DateTime::<chrono::Utc>::from(SystemTime::now()) - when;
    let minutes = gap.num_milliseconds().abs() as f64 / 60_000.0;
    let mut skew = SKEW.lock().unwrap_or_else(|e| e.into_inner());
    *skew = Some(skew.map_or(minutes, |s| s.min(minutes)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_skew_is_per_run_and_the_smallest_reading_wins() {
        reset_clock_check();
        note_server_date("Mon, 01 Jan 2001 00:00:00 GMT");
        note_server_date(&chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string());
        assert!(clock_skew_minutes().unwrap() < 1.0);
        reset_clock_check();
        assert_eq!(clock_skew_minutes(), None);
    }

    #[test]
    fn retry_after_reads_seconds_and_dates() {
        assert_eq!(retry_after("7"), Some(7.0));
        assert_eq!(retry_after(""), None);
        assert_eq!(retry_after("soon"), None);
        assert_eq!(retry_after("Mon, 01 Jan 2001 00:00:00 GMT"), Some(0.0));
    }

    #[test]
    fn gzip_is_bounded_and_truncation_is_named() {
        use std::io::Write;
        let pack = |data: &[u8]| {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        };
        assert_eq!(gunzip(&pack(b"hello")).unwrap(), b"hello");
        let whole = pack(&b"hello world ".repeat(100));
        assert_eq!(gunzip(&whole[..whole.len() - 12]).unwrap_err(), "gzip stream truncated");
        assert_eq!(gunzip(&pack(&vec![0; MAX_BYTES + 1])).unwrap_err(), "body exceeded 5 MB");
        assert!(gunzip(b"not gzip at all").unwrap_err().starts_with("gzip decode failed"));
    }
}
