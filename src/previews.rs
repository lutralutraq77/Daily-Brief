//! Short previews of the paper and the climate story, for the notification and
//! the phone app's first screen.

use std::fs;
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};

use crate::config::{Config, read_json};
use crate::dates::iso;
use crate::platform::{App, write_atomic};
use crate::sources::{Data, Section, Sections};
use crate::text::clean_text;
use crate::url;

const CARDS: [(&str, &str, &str); 2] =
    [("paper", "paper", "Paper"), ("climate", "feed:climate", "Climate")];

fn safe_link(link: &str) -> &str {
    let web = |u: url::Split| matches!(u.scheme.as_str(), "http" | "https") && !u.netloc.is_empty();
    if url::split(link).is_some_and(web) { link } else { "" }
}

fn card(section: Option<&Section>) -> Value {
    let filled = |title: &str,
                  summary: &str,
                  link: &str,
                  source: &str,
                  when: Option<_>,
                  note: &str,
                  status: &str| {
        json!({
            "title": clean_text(title, 220),
            "summary": clean_text(summary, 460),
            "url": safe_link(link),
            "source": clean_text(source, 100),
            "published": when.map(iso).unwrap_or_default(),
            "note": clean_text(note, 240),
            "status": status,
        })
    };
    let Some(s) = section else {
        return filled("", "", "", "", None, "This source is not enabled.", "disabled");
    };
    let note = if s.stale.is_empty() { &s.reason } else { &s.stale };
    match &s.data {
        Data::Paper(p) => {
            filled(&p.title, &p.r#abstract, &p.link, "arXiv", p.published, note, "ok")
        }
        // The brief's own order: no ranking is invented here.
        Data::Items(items) if !items.is_empty() => {
            let it = &items[0];
            filled(&it.title, &it.summary, &it.link, &it.source, it.when, note, "ok")
        }
        _ => {
            let why = if s.reason.is_empty() { "No article available." } else { &s.reason };
            filled("", "", "", "", None, why, s.status.as_str())
        }
    }
}

pub fn from_sections(secs: &Sections, date: &str) -> Config {
    let mut out = Config::new();
    out.insert("date".into(), json!(date));
    out.extend(CARDS.map(|(name, key, _)| (name.to_owned(), card(secs.get(key)))));
    out
}

/// Ties the previews to one edition of latest.html.
fn edition(app: &App) -> Option<Value> {
    let modified = fs::metadata(app.latest()).ok()?.modified().ok()?;
    Some(json!(modified.duration_since(UNIX_EPOCH).ok()?.as_nanos() as u64))
}

pub fn save(app: &App, previews: &mut Config) -> std::io::Result<()> {
    previews.insert("html_mtime_ns".into(), edition(app).unwrap_or_default());
    let text = serde_json::to_string(previews).unwrap_or_default();
    write_atomic(&app.briefs().join("latest-preview.json"), text)
}

/// The saved previews, or nothing when they are damaged or of another edition.
pub fn load(app: &App) -> Config {
    let saved = read_json(&app.briefs().join("latest-preview.json")).unwrap_or_default();
    let whole = saved.get("date").is_some_and(Value::is_string)
        && saved.get("html_mtime_ns").is_some_and(|m| Some(m) == edition(app).as_ref())
        && CARDS.iter().all(|(name, ..)| saved.get(*name).is_some_and(Value::is_object));
    if whole { saved } else { Config::new() }
}

pub fn notification(previews: &Config) -> String {
    let lines = CARDS.map(|(name, _, label)| {
        match previews.get(name).and_then(|c| c["title"].as_str()).filter(|t| !t.is_empty()) {
            Some(title) => format!("{label}: {title}"),
            None => format!("{label}: no preview available"),
        }
    });
    lines.join("\n")
}
