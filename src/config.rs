//! config.json and state.json.
//!
//! The config stays a JSON value rather than a struct so that keys this version
//! does not know, and the order a person wrote them in, survive a save.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::platform::{App, write_atomic};
use crate::sources::feed_sections;

pub type Config = Map<String, Value>;

pub const DEFAULT_SECTIONS: [&str; 10] = [
    "weather",
    "science",
    "climate",
    "nature",
    "film",
    "tech",
    "paper",
    "featured",
    "onthisday",
    "bankholiday",
];

/// Sections older versions had. An existing config.json may still name them.
const RETIRED_SECTIONS: [&str; 2] = ["calendar", "threexthree"];

pub fn defaults() -> Config {
    let value = json!({
        "engine": "local",
        "location": {
            "city": "", "postcode": "", "country": "", "latitude": null, "longitude": null,
            "label": "", "resolved_from": "",
        },
        "units": {
            "temperature": "celsius", "wind": "mph", "precipitation": "mm", "clock": "24h",
        },
        "sections": DEFAULT_SECTIONS,
        "paper_categories": ["eess.AS", "cs.SD"],
        "featured_feed": {
            "name": "Long Read",
            "url": "https://www.theguardian.com/news/series/the-long-read/rss",
        },
        "feeds": null,
        "section_titles": {},
        "tech_items": 2,
        "tech_min_points": 100,
        "bank_holiday_division": "england-and-wales",
        "deadline_seconds": 90,
        "claude_path": "auto",
        "model": "sonnet",
        "prompt_file": "prompt.md",
        "tools": [],
        "add_dirs": [],
        "timeout_seconds": 900,
        "max_budget_usd": 1.0,
        "extra_args": [],
        "toast": true,
        "auto_open": false,
        "keep_days": 60,
        "browser": "auto",
        "window_size": "1040,1120",
    });
    match value {
        Value::Object(map) => map,
        _ => unreachable!(),
    }
}

/// Read a JSON object, allowing the byte-order mark Notepad and PowerShell add.
pub fn read_json(path: &Path) -> Result<Config, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match serde_json::from_str(text) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(format!("{} must contain a JSON object", file_name(path))),
        Err(e) => Err(e.to_string()),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

pub fn load(app: &App) -> Config {
    let mut cfg = defaults();
    let path = app.config_path();
    if path.exists() {
        let loaded = match read_json(&path) {
            Ok(loaded) => loaded,
            Err(e) => {
                app.log(&format!(
                    "WARN: config.json unreadable ({e}); USING DEFAULTS -- your settings are ignored"
                ));
                return cfg;
            }
        };
        // Merge nested blocks so a partial edit keeps the untouched keys.
        for (key, value) in loaded {
            match (cfg.get_mut(&key), value) {
                (Some(Value::Object(base)), Value::Object(over)) => base.extend(over),
                (_, value) => {
                    cfg.insert(key, value);
                }
            }
        }
        let kept: Vec<String> = sections(&cfg)
            .into_iter()
            .filter(|s| !RETIRED_SECTIONS.contains(&s.as_str()))
            .collect();
        cfg.insert("sections".into(), json!(kept));
    }
    if let Some(added) = adopt_new_default_sections(&mut cfg) {
        app.log(&format!(
            "config.json predates the {added} section(s); rendering them from the defaults"
        ));
    }
    cfg
}

/// Turn on a section this version added, when the config predates it.
///
/// Saving writes the whole merged config, which freezes `sections` as it was that
/// day. A config with no `feeds` of its own has never had a section turned off on
/// purpose, because `sources disable` writes `feeds` out first, so anything
/// missing is stale rather than declined.
pub fn adopt_new_default_sections(cfg: &mut Config) -> Option<String> {
    if !matches!(cfg.get("feeds"), None | Some(Value::Null)) {
        return None;
    }
    let mut have = sections(cfg);
    if have.is_empty() {
        return None;
    }
    let rank = |s: &str| DEFAULT_SECTIONS.iter().position(|d| *d == s);
    let added: Vec<String> = feed_sections(&Config::new())
        .into_iter()
        .map(|(name, _)| name)
        .filter(|s| rank(s).is_some() && !have.contains(s))
        .collect();
    if added.is_empty() {
        return None;
    }
    for name in &added {
        // Where the defaults put it, so Climate lands after Science.
        let at = have.iter().position(|s| rank(s) > rank(name)).unwrap_or(have.len());
        have.insert(at, name.clone());
    }
    cfg.insert("sections".into(), json!(have));
    Some(added.join(", "))
}

/// config.json exists but cannot be read, so it must not be replaced.
#[derive(Debug)]
pub enum ConfigError {
    Unreadable(String),
    Write(io::Error),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ConfigError::Unreadable(e) => write!(
                f,
                "config.json could not be read ({e}). Nothing was changed: \
                 fix it, or move it aside, then try again."
            ),
            ConfigError::Write(e) => write!(f, "config.json could not be saved: {e}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// `load` falls back to defaults; saving those would erase the file.
pub fn require_readable(app: &App) -> Result<(), ConfigError> {
    let path = app.config_path();
    if path.exists() {
        read_json(&path).map_err(ConfigError::Unreadable)?;
    }
    Ok(())
}

pub fn save(app: &App, cfg: &Config) -> Result<(), ConfigError> {
    require_readable(app)?;
    fs::create_dir_all(&app.home).map_err(ConfigError::Write)?;
    write_atomic(&app.config_path(), pretty(cfg)).map_err(ConfigError::Write)
}

pub fn pretty(map: &Config) -> String {
    serde_json::to_string_pretty(map).unwrap_or_default()
}

pub fn read_state(app: &App) -> Config {
    read_json(&app.state_path()).unwrap_or_default()
}

/// Merge into state.json. Best effort: losing it never fails a run.
pub fn save_state(app: &App, changes: Value) {
    let mut state = read_state(app);
    if let Value::Object(changes) = changes {
        state.extend(changes);
    }
    let _ = write_atomic(&app.state_path(), pretty(&state));
}

// ---- reading settings a person may have typed oddly ----

pub fn text<'a>(cfg: &'a Config, key: &str) -> &'a str {
    cfg.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn int(cfg: &Config, key: &str, default: i64) -> i64 {
    cfg.get(key).and_then(as_int).unwrap_or(default)
}

/// A whole number, whether written as 3, 3.0 or "3".
pub fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// The strings in a list setting.
pub fn strings(cfg: &Config, key: &str) -> Vec<String> {
    let list = cfg.get(key).and_then(Value::as_array);
    list.into_iter().flatten().map(plain).filter(|s| !s.is_empty()).collect()
}

/// A scalar as plain text, without the quotes JSON puts round a string.
pub fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

pub fn sections(cfg: &Config) -> Vec<String> {
    strings(cfg, "sections")
}

pub fn object(cfg: &Config, key: &str) -> Config {
    cfg.get(key).and_then(Value::as_object).cloned().unwrap_or_default()
}
