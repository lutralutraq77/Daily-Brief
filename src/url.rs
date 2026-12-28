//! Small URL helpers. Feeds contain addresses that strict parsers reject, so
//! these only split the text and never re-encode it.

pub struct Split<'a> {
    pub scheme: String,
    pub netloc: &'a str,
    pub path: &'a str,
    pub query: &'a str,
}

/// Split an address, or `None` when its host has unbalanced brackets.
pub fn split(url: &str) -> Option<Split<'_>> {
    let mut rest = url.trim_start_matches(|c: char| c <= ' ');
    let mut scheme = String::new();
    if let Some(i) = rest.find(':') {
        let (head, tail) = rest.split_at(i);
        if head.starts_with(|c: char| c.is_ascii_alphabetic())
            && head.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        {
            scheme = head.to_ascii_lowercase();
            rest = &tail[1..];
        }
    }
    let mut netloc = "";
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        (netloc, rest) = after.split_at(end);
        if netloc.contains('[') != netloc.contains(']') {
            return None;
        }
    }
    let rest = rest.split_once('#').map_or(rest, |(r, _)| r);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    Some(Split { scheme, netloc, path, query })
}

/// Bare hostname for display (`zed.dev`), empty on anything unparsable.
pub fn host(link: &str) -> String {
    let host = split(link).map(|u| u.netloc.to_lowercase()).unwrap_or_default();
    host.strip_prefix("www.").map(str::to_owned).unwrap_or(host)
}

const TRACKING: [&str; 7] =
    ["utm_", "at_medium", "at_campaign", "at_custom", "traffic_source", "cmp", "ns_"];

/// Force https and drop tracking parameters and the fragment.
///
/// The https scheme is what makes a `javascript:` or `data:` link inert.
pub fn normalise(link: &str) -> String {
    let link: String = link.chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect();
    let Some(u) = split(&link) else { return link };
    let path = u.path.trim_end_matches('/');
    let mut out = String::with_capacity(link.len() + 8);
    out.push_str("https:");
    if !u.netloc.is_empty() || !path.starts_with("//") {
        out.push_str("//");
        out.push_str(&u.netloc.to_lowercase());
        if !path.is_empty() && !path.starts_with('/') {
            out.push('/');
        }
    }
    out.push_str(path);
    // Pieces are dropped whole, never re-encoded: '?12345' has no '=' to keep.
    let mut sep = '?';
    for piece in u.query.split('&').filter(|p| !p.is_empty()) {
        let key = unquote_plus(piece.split('=').next().unwrap_or("")).to_lowercase();
        if TRACKING.iter().any(|t| key.starts_with(t)) {
            continue;
        }
        out.push(sep);
        out.push_str(piece);
        sep = '&';
    }
    out
}

fn unquote_plus(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |i: usize| b.get(i).and_then(|c| (*c as char).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(hi), Some(lo)) => {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
            (b'+', ..) => out.push(b' '),
            (c, ..) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encode everything but unreserved characters and `safe`.
pub fn quote(s: &str, safe: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) || safe.as_bytes().contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
