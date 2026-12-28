//! What the phone app calls. Kotlin owns the screen, the schedule and the
//! notification; everything here answers in JSON.

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};

use crate::commands;
use crate::config::{self, Config, plain, pretty, read_json};
use crate::platform::{App, write_atomic};
use crate::previews;
use crate::sources::panic_text;

fn app(home: &str) -> App {
    App { home: PathBuf::from(home), android: true }
}

/// Create a config.json that takes every default, if there is none. Says whether
/// it did.
pub fn seed_config(home: &str) -> bool {
    let path = app(home).config_path();
    if path.exists() {
        return false;
    }
    let cfg = json!({"location": {"city": "", "country": ""}});
    fs::create_dir_all(home).and_then(|()| write_atomic(&path, format!("{cfg:#}"))).is_ok()
}

/// Set the city, and drop the coordinates that belonged to the old one.
pub fn set_city(home: &str, city: &str) -> String {
    let path = app(home).config_path();
    let mut cfg = read_json(&path).unwrap_or_else(|_| {
        // Damaged: keep it aside and start clean, or no city could ever be set.
        let _ = fs::rename(&path, path.with_extension("json.bad"));
        Config::new()
    });
    let mut loc = config::object(&cfg, "location");
    let city = city.trim();
    let changes = [
        ("city", json!(city)),
        ("country", json!("")),
        ("latitude", Value::Null),
        ("longitude", Value::Null),
        ("label", json!("")),
        ("resolved_from", json!("")),
    ];
    loc.extend(changes.map(|(k, v)| (k.to_owned(), v)));
    cfg.insert("location".into(), Value::Object(loc));
    let saved = fs::create_dir_all(home).and_then(|()| write_atomic(&path, pretty(&cfg)));
    match saved {
        Ok(()) => json!({"ok": true, "city": city}).to_string(),
        Err(e) => json!({"ok": false, "error": e.to_string()}).to_string(),
    }
}

/// `path` if it exists, else nothing.
fn existing(path: &Path) -> String {
    if path.exists() { path.to_string_lossy().into_owned() } else { String::new() }
}

/// What the app needs to decide what to show.
pub fn status(home: &str) -> String {
    let app = app(home);
    let cfg = read_json(&app.config_path());
    let loc = config::object(cfg.as_ref().unwrap_or(&Config::new()), "location");
    let latest = existing(&app.latest());
    let modified = fs::metadata(app.latest()).and_then(|m| m.modified()).ok();
    let generated = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    json!({
        "configured": cfg.is_ok(),
        "city": loc.get("city").map(plain).unwrap_or_default(),
        "has_brief": !latest.is_empty(),
        "latest": latest,
        "generated_at": generated.map_or(0.0, |d| d.as_secs_f64()),
    })
    .to_string()
}

/// Generate today's brief and say what actually happened.
pub fn run_brief(home: &str) -> String {
    // The Refresh button and the daily job share this process and these files.
    static RUNNING: Mutex<()> = Mutex::new(());
    let _guard = match RUNNING.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            // Not a brief, and not a failure either.
            let error = "a brief is already being generated";
            return json!({"ok": false, "busy": true, "error": error}).to_string();
        }
    };
    let app = app(home);
    let failed = |error: String| json!({"ok": false, "error": error}).to_string();
    let report = match catch_unwind(AssertUnwindSafe(|| commands::run(&app, true, false))) {
        Ok(Ok(report)) => report,
        Ok(Err(e)) => return failed(e.to_string()),
        Err(e) => return failed(panic_text(&*e)),
    };
    let ok = report.code == 0 && !report.nothing_fetched;
    let mut out = json!({
        "ok": ok,
        "previews": if ok { previews::load(&app) } else { Config::new() },
        "exit_code": report.code,
        "latest": existing(&app.latest()),
        "sections": report.sections,
    });
    if report.nothing_fetched {
        out["error"] = json!("Nothing could be fetched. Check the connection.");
    } else if report.code != 0 {
        out["error"] = json!(report.error);
    }
    out.to_string()
}
