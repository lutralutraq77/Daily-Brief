//! Cleaning text that arrives from feeds and APIs.

use unicode_normalization::UnicodeNormalization;

use crate::data::codepages::TABLES;

/// HTML5 named entities, one `name=value` per line, sorted by name.
static ENTITIES: &str = include_str!("data/entities.txt");

/// Look a name up by bisecting the text itself, so nothing is built at start-up.
fn entity(name: &str) -> Option<&'static str> {
    let (mut lo, mut hi) = (0, ENTITIES.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let bytes = &ENTITIES.as_bytes()[lo..mid];
        let start = bytes.iter().rposition(|b| *b == b'\n').map_or(lo, |i| lo + i + 1);
        let len = ENTITIES.as_bytes()[start..].iter().position(|b| *b == b'\n')?;
        let (key, value) = ENTITIES[start..start + len].split_once('=')?;
        match key.as_bytes().cmp(name.as_bytes()) {
            std::cmp::Ordering::Less => lo = start + len + 1,
            std::cmp::Ordering::Greater => hi = start,
            std::cmp::Ordering::Equal => {
                return Some(match value {
                    "\\n" => "\n",
                    "\\t" => "\t",
                    v => v,
                });
            }
        }
    }
    None
}

/// The text of a `&#...;` reference, by the HTML5 rules for bad numbers.
fn numeric_reference(num: u32) -> Option<char> {
    match num {
        0 => Some('\u{fffd}'),
        0x0d => Some('\r'),
        0x80..=0x9f => {
            let c = codepage("cp1252")[num as usize - 0x80];
            Some(if c == 0xfffd { num as u8 as char } else { char::from_u32(c.into())? })
        }
        0x01..=0x08 | 0x0b | 0x0e..=0x1f | 0x7f | 0xfdd0..=0xfdef => None,
        n if n & 0xfffe == 0xfffe && n <= 0x10ffff => None,
        n => Some(char::from_u32(n).unwrap_or('\u{fffd}')),
    }
}

/// Resolve every character reference, named or numeric.
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        if let Some(num) = rest.strip_prefix('#') {
            let hex = num.starts_with(['x', 'X']);
            let (digits, radix) = if hex { (&num[1..], 16) } else { (num, 10) };
            let len = digits.find(|c: char| !c.is_digit(radix)).unwrap_or(digits.len());
            if len == 0 {
                out.push('&');
                continue;
            }
            let value = u32::from_str_radix(&digits[..len], radix).unwrap_or(u32::MAX);
            out.extend(numeric_reference(value));
            rest = &digits[len..];
            rest = rest.strip_prefix(';').unwrap_or(rest);
            continue;
        }
        let stop = |c: char| matches!(c, '\t' | '\n' | '\x0c' | ' ' | '<' | '&' | '#' | ';');
        let mut len = rest
            .char_indices()
            .enumerate()
            .find(|(n, (_, c))| *n == 32 || stop(*c))
            .map_or(rest.len(), |(_, (i, _))| i);
        if len > 0 && rest[len..].starts_with(';') {
            len += 1;
        }
        // The longest matching name wins, which is how "&notit" becomes "¬it".
        let name = &rest[..len];
        let hit = entity(name).map(|v| (v, len)).or_else(|| {
            let ends = name.char_indices().map(|(i, _)| i).filter(|i| *i >= 2);
            ends.rev().find_map(|i| entity(&name[..i]).map(|v| (v, i)))
        });
        match hit {
            Some((value, used)) => {
                out.push_str(value);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                out.push_str(name);
                rest = &rest[len..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Escape for HTML text and, when `quotes` is set, for attribute values.
pub fn escape_into(out: &mut String, s: &str, quotes: bool) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if quotes => out.push_str("&quot;"),
            '\'' if quotes => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
}

pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    escape_into(&mut out, s, true);
    out
}

/// Resolve named entities that XML does not define before the parser sees them.
/// A single `&nbsp;` would otherwise lose the entire feed.
pub fn xml_safe(b: &[u8]) -> Vec<u8> {
    const XML: [&[u8]; 5] = [b"amp", b"lt", b"gt", b"quot", b"apos"];
    let mut out = Vec::with_capacity(b.len());
    let mut rest = b;
    while let Some(i) = rest.iter().position(|c| *c == b'&') {
        out.extend_from_slice(&rest[..i]);
        rest = &rest[i..];
        let name = &rest[1..];
        let len = name.iter().take(33).take_while(|c| c.is_ascii_alphanumeric()).count();
        let known = (2..=32).contains(&len)
            && name[0].is_ascii_alphabetic()
            && name.get(len) == Some(&b';')
            && !XML.contains(&&name[..len]);
        if known {
            let whole = std::str::from_utf8(&rest[..len + 2]).unwrap_or("");
            let mut escaped = String::new();
            escape_into(&mut escaped, &unescape(whole), true);
            out.extend_from_slice(escaped.as_bytes());
            rest = &rest[len + 2..];
        } else {
            out.push(b'&');
            rest = &rest[1..];
        }
    }
    out.extend_from_slice(rest);
    out
}

/// The upper half of a single-byte encoding, by any of its usual spellings.
pub fn find_codepage(label: &str) -> Option<&'static [u16; 128]> {
    let l = label.to_ascii_lowercase().replace(['_', ' '], "-");
    let name = match l.as_str() {
        "latin1" | "latin-1" | "l1" => "iso8859-1".into(),
        "macintosh" => "mac-roman".into(),
        "tis-620" | "windows-874" => "cp874".into(),
        _ => l.replacen("iso-8859", "iso8859", 1).replacen("windows-", "cp", 1),
    };
    TABLES.iter().find(|(n, _)| *n == name).map(|(_, t)| t)
}

fn codepage(name: &str) -> &'static [u16; 128] {
    find_codepage(name).expect("built-in table")
}

/// Repair UTF-8 that was decoded as cp1252 ("New Yearâ€™s Day").
pub fn demojibake(s: &str) -> Option<String> {
    if !(s.contains('Ã') || s.contains("â€")) {
        return None;
    }
    let table = codepage("cp1252");
    let bytes: Option<Vec<u8>> = s
        .chars()
        .map(|c| match c as u32 {
            n @ (0..=0x7f | 0xa0..=0xff) => Some(n as u8),
            0xfffd => None,
            n => table[..32].iter().position(|t| u32::from(*t) == n).map(|i| i as u8 + 0x80),
        })
        .collect();
    String::from_utf8(bytes?).ok()
}

#[rustfmt::skip]
const TAGS: &[&str] = &[
    "a", "abbr", "acronym", "address", "area", "article", "aside", "audio", "b", "bdi", "bdo",
    "big", "blockquote", "body", "br", "button", "caption", "center", "cite", "code", "col",
    "colgroup", "data", "dd", "del", "details", "dfn", "dialog", "div", "dl", "dt", "em", "embed",
    "fieldset", "figcaption", "figure", "font", "footer", "form", "h1", "h2", "h3", "h4", "h5",
    "h6", "head", "header", "hr", "html", "i", "iframe", "img", "input", "ins", "kbd", "label",
    "legend", "li", "link", "main", "map", "mark", "math", "menu", "meta", "meter", "mi", "mn",
    "mo", "mrow", "msub", "msup", "nav", "noscript", "object", "ol", "optgroup", "option",
    "output", "p", "param", "picture", "pre", "progress", "q", "rp", "rt", "ruby", "s", "samp",
    "script", "section", "select", "small", "source", "span", "strike", "strong", "style", "sub",
    "summary", "sup", "svg", "table", "tbody", "td", "template", "textarea", "tfoot", "th",
    "thead", "time", "title", "tr", "track", "tt", "u", "ul", "var", "video", "wbr",
];
#[rustfmt::skip]
const BARE_ATTRS: [&str; 9] = [
    "allowfullscreen", "autoplay", "controls", "download", "hidden", "loop", "muted", "open",
    "playsinline",
];

fn is_known_tag(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let prefixed = |p: &str| {
        n.strip_prefix(p).is_some_and(|r| {
            !r.is_empty() && r.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        })
    };
    TAGS.binary_search(&n.as_str()).is_ok() || prefixed("jats:") || prefixed("mml:")
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_attr_char(c: char) -> bool {
    is_word(c) || matches!(c, ':' | '.' | '-')
}

/// Whether the text after a `<` opens markup. Anything else is a less-than sign:
/// "k<n", "Vec<T>", "<i and j".
///
/// A tag name must be followed by its end, an attribute or the end of the string
/// (a description cut off mid-tag), after any attributes that take no value.
fn opens_markup(s: &str) -> bool {
    if s.starts_with(['!', '?']) {
        return true;
    }
    let s = s.strip_prefix('/').unwrap_or(s);
    let end = s.find(|c: char| is_ws(c) || c == '/' || c == '>').unwrap_or(s.len());
    if !is_known_tag(&s[..end]) {
        return false;
    }
    let mut rest = &s[end..];
    loop {
        let body = rest.trim_start_matches(is_ws);
        if body.is_empty() || body.starts_with('>') || body.starts_with("/>") {
            return true;
        }
        let name_end = body.find(|c| !is_attr_char(c)).unwrap_or(body.len());
        if body.len() == rest.len() || name_end == 0 {
            return false;
        }
        if body[name_end..].trim_start_matches(is_ws).starts_with('=') {
            return true;
        }
        if !BARE_ATTRS.iter().any(|a| a.eq_ignore_ascii_case(&body[..name_end])) {
            return false;
        }
        rest = &body[name_end..];
    }
}

fn html_ws(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | b'\r' | b'\x0c' | b' ')
}

/// The end of a tag whose name starts at `i`, or `None` when it never closes.
/// A `>` inside a quoted attribute value does not end it.
fn tag_end(b: &[u8], mut i: usize) -> Option<usize> {
    let gap = |c: u8| html_ws(c) || c == b'/';
    while i < b.len() && !gap(b[i]) && b[i] != b'>' {
        i += 1;
    }
    loop {
        while i < b.len() && gap(b[i]) {
            i += 1;
        }
        match b.get(i)? {
            b'>' => return Some(i + 1),
            _ if !(gap(b[i - 1]) || matches!(b[i - 1], b'"' | b'\'')) => return None,
            _ => i += 1,
        }
        while i < b.len() && !gap(b[i]) && !matches!(b[i], b'=' | b'>') {
            i += 1;
        }
        let mut v = i;
        while v < b.len() && html_ws(b[v]) {
            v += 1;
        }
        if b.get(v) == Some(&b'=') {
            v += 1;
            while v < b.len() && html_ws(b[v]) {
                v += 1;
            }
            match b.get(v) {
                Some(q @ (b'"' | b'\'')) => {
                    if let Some(n) = b[v + 1..].iter().position(|c| c == q) {
                        i = v + n + 2;
                    }
                }
                _ => {
                    while v < b.len() && !html_ws(b[v]) && b[v] != b'>' {
                        v += 1;
                    }
                    i = v;
                }
            }
        }
    }
}

/// Remove tags, keeping '<' where it means less-than.
pub fn strip_html(s: &str) -> String {
    const RAW: [&str; 8] =
        ["script", "style", "xmp", "iframe", "noembed", "noframes", "textarea", "title"];
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let Some(n) = s[i..].find('<') else {
            out.push_str(&unescape(&s[i..]));
            break;
        };
        // An escaped less-than joins the text around it.
        let mut text_end = i + n;
        while text_end < s.len() && !opens_markup(&s[text_end + 1..]) {
            text_end = s[text_end + 1..].find('<').map_or(s.len(), |n| text_end + 1 + n);
        }
        if text_end > i {
            out.push_str(&unescape(&s[i..text_end].replace('<', "&lt;")));
        }
        if text_end == s.len() {
            break;
        }
        i = text_end;
        let tail = &s[i..];
        let find =
            |pat: &str, from: usize| tail.get(from..)?.find(pat).map(|n| i + from + n + pat.len());
        let end = if let Some(comment) = tail.strip_prefix("<!--") {
            // "<!-->" and "<!--->" are complete, empty comments.
            if comment.starts_with('>') {
                Some(i + 5)
            } else if comment.starts_with("->") {
                Some(i + 6)
            } else {
                [find("-->", 4), find("--!>", 4)].into_iter().flatten().min()
            }
        } else if tail.starts_with("<![CDATA[") {
            find("]]>", 9)
        } else if tail.starts_with("<!") || tail.starts_with("<?") {
            find(">", 2)
        } else {
            let closing = tail.starts_with("</");
            let name_at = i + 1 + closing as usize;
            let end = tag_end(b, name_at);
            let name_len = s[name_at..].bytes().take_while(u8::is_ascii_alphanumeric).count();
            let name = s[name_at..name_at + name_len].to_ascii_lowercase();
            match end {
                Some(end)
                    if !closing && RAW.contains(&name.as_str()) && !s[..end].ends_with("/>") =>
                {
                    let close = raw_end(s, end, &name);
                    out.push_str(&unescape(&s[end..close]));
                    Some(close)
                }
                other => other,
            }
        };
        // Cut off mid-tag: everything after it is the tag.
        let Some(end) = end else { break };
        i = end;
    }
    out
}

/// Where the content of a raw-text element such as `<script>` stops.
fn raw_end(s: &str, from: usize, name: &str) -> usize {
    let b = s.as_bytes();
    let mut i = from;
    while let Some(n) = s[i..].find("</") {
        let at = i + n;
        let after = at + 2 + name.len();
        if b.get(at + 2..after).is_some_and(|t| t.eq_ignore_ascii_case(name.as_bytes()))
            && b.get(after).is_some_and(|c| html_ws(*c) || matches!(c, b'/' | b'>'))
        {
            return at;
        }
        i = at + 2;
    }
    s.len()
}

/// Unicode white space plus the four ASCII separators, as Python's `split` has it.
pub fn is_ws(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Normalise anything destined for the brief. `limit` 0 means no limit.
pub fn clean_text(s: &str, limit: usize) -> String {
    if s.is_empty() {
        return String::new();
    }
    let mut s = demojibake(s).unwrap_or_else(|| s.to_owned());
    if s.contains(['<', '&']) {
        s = unescape(&strip_html(&s));
    }
    // Everything below U+0300 is already in its composed form.
    if s.chars().any(|c| c >= '\u{300}') {
        s = s.nfc().collect();
    }
    let mut out = String::with_capacity(s.len());
    for word in s.split(is_ws).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if limit > 0 && out.chars().count() > limit {
        out = shorten(&out, limit);
    }
    out
}

/// Cut to `width` characters at a word or hyphen boundary, ending in "…".
/// `s` is already single-spaced.
fn shorten(s: &str, width: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut line: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < c.len() {
        let end = chunk_end(&c, at);
        if end <= width {
            line.push((at, end));
            at = end;
            continue;
        }
        if end - at > width {
            // Longer than any line could be: take what fits, after a hyphen if any.
            let mut cut = width;
            let left = &c[at..width];
            if let Some(h) = left.iter().rposition(|x| *x == '-')
                && left[..h].iter().any(|x| *x != '-')
            {
                cut = at + h + 1;
            }
            line.push((at, cut));
        }
        break;
    }
    while let Some((from, to)) = line.pop() {
        if to < width && c[from..to].iter().any(|x| !is_ws(*x)) {
            return c[..to].iter().chain(['…'].iter()).collect();
        }
    }
    "…".into()
}

/// Where the chunk starting at `p` ends: a run of spaces, a dash between words,
/// or a word up to a hyphen it may break after.
fn chunk_end(c: &[char], p: usize) -> usize {
    let at = |i: usize| c.get(i).copied().unwrap_or(' ');
    let back = |i: usize, n: usize| i.checked_sub(n).map_or(' ', |j| c[j]);
    let space = |i: usize| i >= c.len() || c[i] == ' ';
    let letter = |x: char| is_word(x) && !x.is_ascii_digit();
    let punct = |x: char| is_word(x) || matches!(x, '!' | '"' | '\'' | '&' | '.' | ',' | '?');
    let dashes_then_word = |i: usize| {
        let mut j = i;
        while at(j) == '-' {
            j += 1;
        }
        (j >= i + 2 && is_word(at(j))).then_some(j)
    };
    if c[p] == ' ' {
        return (p..c.len()).find(|i| c[*i] != ' ').unwrap_or(c.len());
    }
    if punct(back(p, 1))
        && let Some(end) = dashes_then_word(p)
    {
        return end;
    }
    let mut q = p + 1;
    loop {
        let hyphen_ok = at(q) == '-'
            && letter(back(q, 1))
            && (letter(back(q, 2)) || (back(q, 2) == '-' && letter(back(q, 3))))
            && letter(at(q + 1))
            && (letter(at(q + 2)) || (at(q + 2) == '-' && letter(at(q + 3))));
        if hyphen_ok {
            return q + 1;
        }
        if space(q) || (punct(back(q, 1)) && dashes_then_word(q).is_some()) {
            return q;
        }
        q += 1;
    }
}

#[rustfmt::skip]
const STOP: [&str; 16] = [
    "the", "a", "an", "of", "to", "in", "on", "for", "and", "as", "at", "is", "by", "with",
    "after", "",
];

/// For dedupe across outlets, whose addresses for one story never match.
pub fn title_fingerprint(title: &str) -> String {
    let low = title.to_lowercase();
    let mut words: Vec<&str> = low
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|w| w.len() > 2 && !STOP.contains(w))
        .collect();
    words.sort_unstable();
    words.truncate(8);
    words.join(" ")
}

/// The first `n` characters.
pub fn clip(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

/// Quoted the way messages here have always shown user input.
pub fn quoted(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') { format!("\"{s}\"") } else { format!("'{s}'") }
}
