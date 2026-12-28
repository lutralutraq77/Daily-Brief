//! The part of Markdown that briefs use, as HTML.

use crate::text::{clip, esc, escape_into, is_ws};
use crate::url;

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    escape_into(&mut out, s, false);
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `javascript:` and friends stay text.
fn safe_href(href: &str) -> bool {
    url::split(href)
        .is_some_and(|u| ["", "http", "https", "mailto", "dailybrief"].contains(&u.scheme.as_str()))
}

/// The length of a run of URL characters, allowing one level of round brackets
/// (as in Wikipedia titles). `stop` lists what else ends it.
fn url_len(s: &str, stop: &[char]) -> usize {
    let plain = |c: char| !is_ws(c) && c != '(' && c != ')' && !stop.contains(&c);
    let mut at = 0;
    while let Some(c) = s[at..].chars().next() {
        if plain(c) {
            at += c.len_utf8();
            continue;
        }
        let Some(inner) = s[at..].strip_prefix('(') else { break };
        match inner.find(|c| !plain(c)) {
            Some(i) if inner[i..].starts_with(')') => at += i + 2,
            _ => break,
        }
    }
    at
}

/// `[label](url "title")` at the start of `s`: the label, the address and the length.
fn link_at(s: &str) -> Option<(&str, &str, usize)> {
    let close = s.find(']')?;
    let label = &s[1..close];
    let rest = s[close + 1..].strip_prefix('(')?.trim_start_matches(is_ws);
    let rest = rest.strip_prefix('<').unwrap_or(rest);
    let len = url_len(rest, &['>']);
    if len == 0 {
        return None;
    }
    let (href, rest) = rest.split_at(len);
    let rest = rest.strip_prefix('>').unwrap_or(rest);
    let after = rest.trim_start_matches(is_ws);
    let titled = (after.len() < rest.len())
        .then(|| after.strip_prefix('"')?.split_once('"'))
        .flatten()
        .and_then(|(_, tail)| tail.trim_start_matches(is_ws).strip_prefix(')'));
    let tail = titled.or_else(|| after.strip_prefix(')'))?;
    Some((label, href, s.len() - tail.len()))
}

/// Wrap `delim…delim` in a tag, taking the nearest close. Neither end may touch
/// white space on the inside.
fn wrap_pairs(s: &str, delim: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(delim) {
        let inner = &rest[i + delim.len()..];
        let Some(first) = inner.chars().next() else { break };
        let mut end = None;
        let mut from = first.len_utf8();
        while let Some(j) = inner.get(from..).and_then(|t| t.find(delim)).map(|j| j + from) {
            if !inner[..j].ends_with(is_ws) {
                end = Some(j);
                break;
            }
            from = j + 1;
        }
        // No close from here means none from any later start either.
        let Some(j) = end else { break };
        if is_ws(first) {
            let step = i + delim.chars().next().map_or(1, char::len_utf8);
            out.push_str(&rest[..step]);
            rest = &rest[step..];
            continue;
        }
        out.extend([&rest[..i], open, &inner[..j], close]);
        rest = &inner[j + delim.len()..];
    }
    out + rest
}

/// `*em*` and `_em_`: a single mark that `guard` characters may not adjoin.
fn wrap_single(s: &str, mark: char, guard: fn(char) -> bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut at = 0; // everything before this is already written
    let mut from = 0;
    while let Some(i) = s[from..].find(mark).map(|i| i + from) {
        from = i + 1;
        let inner = &s[from..];
        let Some(j) = inner.find(mark) else { break };
        let (body, after) = (&inner[..j], &inner[j + 1..]);
        let good = !body.is_empty()
            && !body.starts_with(is_ws)
            && !body.ends_with(is_ws)
            && !s[..i].ends_with(guard)
            && !after.starts_with(guard);
        if good {
            out.extend([&s[at..i], "<em>", body, "</em>"]);
            from += j + 1;
            at = from;
        }
    }
    out + &s[at..]
}

fn emphasis(s: &str) -> String {
    if !s.contains(['*', '_', '~']) {
        return s.to_owned();
    }
    let s = wrap_pairs(s, "***", "<strong><em>", "</em></strong>");
    let s = wrap_pairs(&s, "**", "<strong>", "</strong>");
    let s = wrap_single(&s, '*', |c| c == '*');
    let s = wrap_single(&s, '_', |c| c.is_ascii_alphanumeric() || c == '_');
    wrap_pairs(&s, "~~", "<del>", "</del>")
}

/// Turn bare addresses in already escaped text into links.
///
/// They open a new window because the brief itself has no back button: a link
/// that navigated in place would strand the reader on the article.
fn link_bare_urls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    let mut from = 0;
    while let Some(i) = rest[from..].find("http").map(|i| i + from) {
        let tail = &rest[i..];
        let scheme = if tail.starts_with("https://") {
            8
        } else if tail.starts_with("http://") {
            7
        } else {
            0
        };
        let free =
            rest[..i].chars().next_back().is_none_or(|c| !is_word(c) && !"\"'>=".contains(c));
        let len =
            if free && scheme > 0 { url_len(&tail[scheme..], &['<', '>', '[', ']']) } else { 0 };
        if len == 0 {
            from = i + 4;
            continue;
        }
        let href = &tail[..scheme + len];
        out.push_str(&rest[..i]);
        out.push_str(&anchor(href, href));
        rest = &tail[scheme + len..];
        from = 0;
    }
    out + rest
}

/// Both arguments are already HTML.
fn anchor(href: &str, label: &str) -> String {
    format!(r#"<a href="{href}" target="_blank" rel="noopener noreferrer">{label}</a>"#)
}

/// Inline Markdown to HTML. Code and links are set aside first, as `\0C1\0` and
/// `\0L1\0`, so that later passes cannot corrupt them.
pub fn inline(text: &str) -> String {
    let mut codes: Vec<&str> = Vec::new();
    let mut links: Vec<(String, String)> = Vec::new();

    let mut coded = String::with_capacity(text.len());
    let mut rest = text;
    let mut from = 0;
    while let Some(i) = rest[from..].find('`').map(|i| i + from) {
        match rest[i + 1..].find(['`', '\n']) {
            Some(n) if n > 0 && rest[i + 1 + n..].starts_with('`') => {
                coded += &rest[..i];
                coded += &format!("\0C{}\0", codes.len());
                codes.push(&rest[i + 1..i + 1 + n]);
                rest = &rest[i + n + 2..];
                from = 0;
            }
            _ => from = i + 1,
        }
    }
    coded += rest;

    let mut linked = String::with_capacity(coded.len());
    let mut rest = coded.as_str();
    while let Some(i) = rest.find('[') {
        linked += &rest[..i];
        rest = &rest[i..];
        match link_at(rest) {
            Some((label, href, len)) => {
                if safe_href(href) {
                    linked += &format!("\0L{}\0", links.len());
                    links.push((label.to_owned(), href.to_owned()));
                } else {
                    linked += label;
                }
                rest = &rest[len..];
            }
            None => {
                linked.push('[');
                rest = &rest[1..];
            }
        }
    }
    linked += rest;

    let html = emphasis(&link_bare_urls(&escape(&linked)));
    let html = restore(&html, 'L', |n| {
        let (label, href) = links.get(n)?;
        let shown = if label.is_empty() { escape(href) } else { emphasis(&escape(label)) };
        Some(anchor(&esc(href), &shown))
    });
    restore(&html, 'C', |n| Some(format!("<code>{}</code>", escape(codes.get(n)?))))
}

/// Put back what `inline` set aside under `kind`.
fn restore(s: &str, kind: char, html: impl Fn(usize) -> Option<String>) -> String {
    let mark = format!("\0{kind}");
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(&mark) {
        out += &rest[..i];
        rest = &rest[i + mark.len()..];
        let Some((n, tail)) = rest.split_once('\0') else { break };
        out.extend(n.parse().ok().and_then(&html));
        rest = tail;
    }
    out + rest
}

/// The heading's level and text.
fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|b| *b == b'#').count();
    let rest = &line[level..];
    let text = rest.trim_start_matches(is_ws);
    if !(1..=6).contains(&level) || text.len() == rest.len() {
        return None;
    }
    Some((level, text.trim_end_matches(is_ws).trim_end_matches('#').trim_end_matches(is_ws)))
}

fn is_rule(line: &str) -> bool {
    let body = line.trim_start_matches(is_ws);
    let indent = line[..line.len() - body.len()].chars().count();
    let Some(mark) = body.chars().next().filter(|c| "-*_".contains(*c)) else { return false };
    indent <= 3
        && body.chars().all(|c| c == mark || is_ws(c))
        && body.chars().filter(|c| *c == mark).count() >= 3
}

/// The marker and language of a code fence.
fn fence(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_matches(is_ws);
    let mark = line.chars().next().filter(|c| "`~".contains(*c))?;
    let len = line.len() - line.trim_start_matches(mark).len();
    let lang = line[len..].trim_start_matches(is_ws);
    let ok = lang.chars().all(|c| c.is_ascii_alphanumeric() || "_+-".contains(c));
    (len >= 3 && ok).then_some((&line[..len], lang))
}

fn split_row(line: &str) -> Vec<&str> {
    let line = line.trim_matches(is_ws);
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = line.strip_suffix('|').unwrap_or(line);
    line.split('|').map(|c| c.trim_matches(is_ws)).collect()
}

/// The `|---|:--:|` line under a table's header.
fn is_table_rule(line: &str) -> bool {
    let cells = split_row(line);
    cells.len() > 1
        && cells.iter().all(|c| {
            let c = c.strip_prefix(':').unwrap_or(c);
            let c = c.strip_suffix(':').unwrap_or(c);
            c.len() >= 2 && c.bytes().all(|b| b == b'-')
        })
}

fn align(cell: &str) -> &'static str {
    match (cell.starts_with(':'), cell.ends_with(':')) {
        (true, true) => "center",
        (_, true) => "right",
        _ => "left",
    }
}

/// A bullet's indent in columns, its list tag and its text.
fn list_item(line: &str) -> Option<(i64, &'static str, &str)> {
    let body = line.trim_start_matches(is_ws);
    let (tag, rest) = match body.strip_prefix(['-', '*', '+']) {
        Some(rest) => ("ul", rest),
        None => {
            let rest = body.trim_start_matches(|c: char| c.is_ascii_digit());
            ("ol", (rest.len() < body.len()).then(|| rest.strip_prefix(['.', ')']))??)
        }
    };
    let text = rest.trim_start_matches(is_ws);
    let indent = line[..line.len() - body.len()]
        .chars()
        .fold(0, |col, c| if c == '\t' { col + 4 - col % 4 } else { col + 1 });
    (text.len() < rest.len()).then_some((indent, tag, text))
}

#[derive(Default)]
struct Writer {
    out: Vec<String>,
    /// Open lists, as (tag, indent).
    lists: Vec<(&'static str, i64)>,
    para: Vec<String>,
    quote: Vec<String>,
}

impl Writer {
    fn close_lists(&mut self, to_indent: i64) {
        while let Some((tag, _)) = self.lists.pop_if(|(_, indent)| *indent > to_indent) {
            self.out.push(format!("</li></{tag}>"));
        }
    }

    fn flush_para(&mut self) {
        if !self.para.is_empty() {
            let text = std::mem::take(&mut self.para).join(" ");
            self.out.push(format!("<p>{}</p>", inline(text.trim_matches(is_ws))));
        }
    }

    fn flush_quote(&mut self) {
        if !self.quote.is_empty() {
            let text = std::mem::take(&mut self.quote).join("\n");
            self.out.push(format!("<blockquote>{}</blockquote>", to_html(&text)));
        }
    }

    fn flush(&mut self) {
        self.flush_para();
        self.flush_quote();
        self.close_lists(-1);
    }

    fn list_item(&mut self, indent: i64, tag: &'static str, text: &str) {
        self.flush_para();
        self.close_lists(indent);
        match self.lists.last().copied() {
            Some((open, at)) if at == indent => {
                if open == tag {
                    self.out.push("</li>".into());
                } else {
                    self.lists.pop();
                    self.out.push(format!("</li></{open}>"));
                    self.out.push(format!("<{tag}>"));
                    self.lists.push((tag, indent));
                }
            }
            _ => {
                self.out.push(format!("<{tag}>"));
                self.lists.push((tag, indent));
            }
        }
        self.out.push(format!("<li>{}", inline(text)));
    }
}

pub fn to_html(md: &str) -> String {
    let md = md.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = md.split('\n').peekable();
    let mut w = Writer::default();
    while let Some(line) = lines.next() {
        if let Some((marker, lang)) = fence(line) {
            w.flush();
            let closes = |l: &str| {
                let l = l.trim_matches(is_ws);
                l.starts_with(marker) && l.bytes().all(|b| b == marker.as_bytes()[0])
            };
            let body: Vec<&str> = lines.by_ref().take_while(|l| !closes(l)).collect();
            let class =
                if lang.is_empty() { String::new() } else { format!(r#" class="lang-{lang}""#) };
            w.out.push(format!("<pre><code{class}>{}</code></pre>", escape(&body.join("\n"))));
            continue;
        }
        let trimmed = line.trim_matches(is_ws);
        if trimmed.is_empty() {
            w.flush();
            continue;
        }
        if let Some(rest) = trimmed_start(line).strip_prefix('>') {
            w.flush_para();
            w.close_lists(-1);
            w.quote.push(rest.strip_prefix(is_ws).unwrap_or(rest).to_owned());
            continue;
        }
        w.flush_quote();
        if is_rule(line) {
            w.flush();
            w.out.push("<hr>".into());
        } else if let Some((level, text)) = heading(line) {
            w.flush();
            w.out.push(format!("<h{level}>{}</h{level}>", inline(text)));
        } else if let Some(rule) = lines.next_if(|l| line.contains('|') && is_table_rule(l)) {
            w.flush();
            let aligns: Vec<&str> = split_row(rule).into_iter().map(align).collect();
            let row = |line: &str, tag: &str| {
                let mut html = String::from("<tr>");
                for (n, cell) in split_row(line).into_iter().enumerate() {
                    let side = aligns.get(n).unwrap_or(&"left");
                    html +=
                        &format!(r#"<{tag} style="text-align:{side}">{}</{tag}>"#, inline(cell));
                }
                html + "</tr>"
            };
            let mut html = format!(
                r#"<div class="table-wrap"><table><thead>{}</thead><tbody>"#,
                row(line, "th")
            );
            while let Some(l) = lines.next_if(|l| l.contains('|')) {
                html += &row(l, "td");
            }
            w.out.push(html + "</tbody></table></div>");
        } else if let Some((indent, tag, text)) = list_item(line) {
            w.list_item(indent, tag, text);
        } else if !w.lists.is_empty() {
            // A plain line under a bullet continues it.
            w.out.push(format!(" {}", inline(trimmed)));
        } else {
            w.para.push(trimmed.to_owned());
        }
    }
    w.flush();
    w.out.join("\n")
}

fn trimmed_start(line: &str) -> &str {
    line.trim_start_matches(is_ws)
}

/// Peel off the `TLDR:` line the brief opens with. Without one, the first real
/// sentence stands in, so that the notification still says something.
pub fn split_tldr(md: &str) -> (String, String) {
    let md = md.trim_matches(is_ws);
    let lines: Vec<&str> = md.split('\n').collect();
    for (i, line) in lines.iter().take(4).enumerate() {
        if let Some(tldr) = tldr_text(line) {
            let rest = [&lines[..i], &lines[i + 1..]].concat().join("\n");
            return (tldr.to_owned(), rest.trim_matches(is_ws).to_owned());
        }
    }
    let first = lines
        .iter()
        .map(|l| l.trim_matches(is_ws))
        .find(|l| !l.is_empty() && !l.starts_with('#') && !is_rule(l));
    let tldr = match first {
        Some(l) => clip(&l.replace(['*', '_', '`'], ""), 110).to_owned(),
        None => "Your brief is ready.".into(),
    };
    (tldr, md.to_owned())
}

/// `TLDR: text`, also as `TL;DR` and in bold.
///
/// The colon and the bold marks are optional, but something has to be the text:
/// when nothing else is left, they are.
fn tldr_text(line: &str) -> Option<&str> {
    fn word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
        s.get(..word.len())?.eq_ignore_ascii_case(word).then(|| &s[word.len()..])
    }
    let line = trimmed_start(line);
    let s = word(line.strip_prefix("**").unwrap_or(line), "tl")?;
    let s = word(s.strip_prefix(';').unwrap_or(s), "dr")?;
    let colon = s.strip_prefix(':').unwrap_or(s);
    let bold = colon.strip_prefix("**").unwrap_or(colon);
    let s = [bold, colon, s].into_iter().find(|s| !s.is_empty())?;
    let inner = s.strip_suffix("**").unwrap_or(s).trim_matches(is_ws);
    let text = if inner.is_empty() { s.trim_matches(is_ws) } else { inner };
    (!text.is_empty()).then_some(text)
}
