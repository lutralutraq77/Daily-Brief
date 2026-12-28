//! RSS 2.0, Atom and RSS 1.0 (RDF) into one shape.

use roxmltree::{Document, Node, ParsingOptions};

use crate::dates::{When, parse_when};
use crate::text::{clean_text, find_codepage, xml_safe};
use crate::url::normalise;

pub const ATOM: &str = "http://www.w3.org/2005/Atom";
const RDF: &str = "http://purl.org/rss/1.0/";
const DC: &str = "http://purl.org/dc/elements/1.1/";
const CONTENT: &str = "http://purl.org/rss/1.0/modules/content/";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    pub title: String,
    pub link: String,
    pub when: Option<When>,
    pub source: String,
    pub key: String,
    /// Description or abstract, cleaned; empty for many feeds.
    pub summary: String,
}

/// A portal page, a retired feed and a CDN error all answer 200 with HTML.
pub fn looks_like_feed(b: &[u8]) -> bool {
    let b = b.trim_ascii_start();
    let head = b[..b.len().min(400)].to_ascii_lowercase();
    let has = |t: &[u8]| head.windows(t.len()).any(|w| w == t);
    has(b"<?xml") || has(b"<rss") || has(b"<feed") || has(b"<rdf:rdf")
}

/// Decode by the XML declaration. UTF-8 unless it names a single-byte encoding.
fn decode(b: Vec<u8>) -> Result<String, String> {
    let declared =
        b.starts_with(b"<?xml").then(|| b.windows(2).position(|w| w == b"?>")).flatten().and_then(
            |end| {
                let decl = std::str::from_utf8(&b[..end]).ok()?;
                let rest = decl[decl.find("encoding")? + 8..].trim_start();
                let rest = rest.strip_prefix('=')?.trim_start();
                let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
                rest[1..].split(quote).next().map(str::to_ascii_lowercase)
            },
        );
    match declared.as_deref() {
        None | Some("utf-8" | "utf8" | "us-ascii" | "ascii") => {
            String::from_utf8(b).map_err(|_| "not well-formed (invalid token)".into())
        }
        Some(name) => {
            let table = find_codepage(name).ok_or("unknown encoding")?;
            let mut out = String::with_capacity(b.len() + b.len() / 8);
            for byte in b {
                match byte {
                    0..=0x7f => out.push(byte as char),
                    _ => match table[byte as usize - 0x80] {
                        0xfffd => return Err("not well-formed (invalid token)".into()),
                        c => out.push(char::from_u32(c.into()).unwrap_or('\u{fffd}')),
                    },
                }
            }
            Ok(out)
        }
    }
}

/// Parse an XML body and hand its root element to `f`.
pub fn with_xml<T>(body: &[u8], f: impl FnOnce(Node) -> T) -> Result<T, String> {
    let text = decode(xml_safe(body))?;
    let options = ParsingOptions { allow_dtd: true, ..Default::default() };
    let doc = Document::parse_with_options(&text, options).map_err(|e| e.to_string())?;
    Ok(f(doc.root_element()))
}

fn is(node: &Node, ns: &str, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node.tag_name().namespace().unwrap_or("") == ns
}

pub fn child<'a, 'i>(node: Node<'a, 'i>, ns: &str, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|c| is(c, ns, name))
}

/// The text before an element's first child element, skipping comments.
pub fn text_of(node: Node) -> String {
    node.children()
        .take_while(|c| !c.is_element())
        .filter(|c| c.is_text())
        .filter_map(|c| c.text())
        .collect()
}

pub fn child_text(node: Node, ns: &str, name: &str) -> String {
    child(node, ns, name).map(text_of).unwrap_or_default()
}

fn first_text(node: Node, paths: &[(&str, &str)]) -> String {
    paths
        .iter()
        .map(|(ns, name)| child_text(node, ns, name))
        .find(|t| !t.trim().is_empty())
        .unwrap_or_default()
}

pub fn parse_feed(body: &[u8], source: &str) -> Result<Vec<Item>, String> {
    if !looks_like_feed(body) {
        return Err("response is not a feed (HTML or portal page?)".into());
    }
    with_xml(body, |root| {
        for (ns, name) in [("", "item"), (ATOM, "entry"), (RDF, "item")] {
            let mut nodes = root.descendants().skip(1).filter(|n| is(n, ns, name)).peekable();
            if nodes.peek().is_some() {
                return nodes.filter_map(|n| parse_item(n, source)).collect();
            }
        }
        Vec::new()
    })
    .map_err(|e| format!("XML parse error: {e}"))
}

fn parse_item(node: Node, source: &str) -> Option<Item> {
    let title =
        clean_text(&first_text(node, &[("", "title"), (ATOM, "title"), (RDF, "title")]), 200);
    let mut link = first_text(node, &[("", "link"), (RDF, "link")]).trim().to_owned();
    if link.is_empty() {
        // Atom puts the address in an attribute, not in text.
        let href = |n: Node| n.attribute("href").unwrap_or("").to_owned();
        let links = || node.children().filter(|c| is(c, ATOM, "link"));
        link = links()
            .find(|n| {
                n.attribute("rel").unwrap_or("alternate") == "alternate" && !href(*n).is_empty()
            })
            .or_else(|| links().next())
            .map(href)
            .unwrap_or_default();
    }
    if title.is_empty() || link.is_empty() {
        return None;
    }
    let dates = [
        ("", "pubDate"),
        ("", "published"),
        (ATOM, "published"),
        (ATOM, "updated"),
        ("", "updated"),
        (DC, "date"),
    ];
    let summaries =
        [("", "description"), (ATOM, "summary"), (RDF, "description"), (CONTENT, "encoded")];
    Some(Item {
        when: parse_when(&first_text(node, &dates)),
        source: source.to_owned(),
        key: item_key(node, &link),
        summary: clean_text(&first_text(node, &summaries), 420),
        link: normalise(&link),
        title,
    })
}

fn item_key(node: Node, link: &str) -> String {
    if let Some(guid) = child(node, "", "guid")
        && guid.attribute("isPermaLink") != Some("false")
    {
        let text = text_of(guid);
        if !text.trim().is_empty() {
            return normalise(text.trim());
        }
    }
    let id = child_text(node, ATOM, "id");
    if id.trim().is_empty() { normalise(link) } else { id.trim().to_owned() }
}
