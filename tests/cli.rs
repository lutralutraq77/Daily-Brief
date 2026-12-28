//! The program itself, run without a network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use dailybrief::android;
use serde_json::{Value, json};

/// A data folder of its own for each test, removed afterwards.
struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Home {
        let dir = std::env::temp_dir().join(format!("dailybrief-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Home(dir)
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        // Nothing listens on port 9, so every request is refused at once.
        let proxy = "http://127.0.0.1:9";
        let Output { status, stdout, stderr } = Command::new(env!("CARGO_BIN_EXE_dailybrief"))
            .args(args)
            .env("DAILYBRIEF_HOME", &self.0)
            .envs([("http_proxy", proxy), ("https_proxy", proxy), ("no_proxy", "")])
            .env_remove("ANTHROPIC_API_KEY")
            .output()
            .unwrap();
        let text = String::from_utf8([stdout, stderr].concat()).unwrap();
        (status.code().unwrap(), text)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).unwrap();
    }

    fn read(&self, name: impl AsRef<Path>) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }

    fn config(&self) -> Value {
        serde_json::from_str(&self.read("config.json")).unwrap()
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn an_offline_run_leaves_an_honest_page_and_tries_again() {
    let home = Home::new("offline");
    home.write("config.json", r#"{"toast": false}"#);
    let (code, out) = home.run(&["run"]);
    assert_eq!(code, 0, "{out}");
    let page = home.read("briefs/latest.html");
    assert!(page.contains("OFFLINE"), "{out}");
    assert!(page.contains("0 of 10 sources OK"));
    assert_eq!(home.read("state.json").matches("\"failed\"").count(), 10);
    // Nothing was fetched, so the day is not done.
    let (_, again) = home.run(&["run"]);
    assert!(again.contains("generating brief"), "{again}");
}

#[test]
fn a_finished_day_is_skipped() {
    let home = Home::new("skip");
    home.write("config.json", r#"{"toast": false}"#);
    home.run(&["run"]);
    for entry in fs::read_dir(home.0.join("briefs")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "retry") {
            fs::remove_file(path).unwrap();
        }
    }
    let (code, out) = home.run(&["run"]);
    assert_eq!(code, 0);
    assert!(out.contains("already exists; skipping"), "{out}");
}

#[test]
fn a_damaged_config_is_never_overwritten() {
    let home = Home::new("damaged");
    let damaged = "{\"location\": ";
    home.write("config.json", damaged);
    for args in [&["setup", "Leeds"][..], &["sources", "disable", "Nature"]] {
        let (code, out) = home.run(args);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("Nothing was changed"), "{out}");
    }
    assert_eq!(home.read("config.json"), damaged);
    let (_, out) = home.run(&["status"]);
    assert!(out.contains("USING DEFAULTS"), "{out}");
}

#[test]
fn a_config_saved_by_notepad_is_read() {
    let home = Home::new("bom");
    home.write("config.json", "\u{feff}{\"location\": {\"city\": \"Edinburgh\"}, \"mine\": [1]}");
    let (_, out) = home.run(&["status"]);
    assert!(out.contains("Edinburgh"), "{out}");
    // Changing one thing keeps the rest, unknown keys included.
    let (code, out) = home.run(&["sources", "disable", "nature"]);
    assert_eq!(code, 0, "{out}");
    let cfg = home.config();
    assert_eq!(cfg["mine"], json!([1]));
    assert_eq!(cfg["location"]["city"], "Edinburgh");
    let feeds = cfg["feeds"].as_array().unwrap();
    let nature = feeds.iter().find(|f| f["name"] == "Nature").unwrap();
    assert_eq!(nature["enabled"], false);
}

#[test]
fn mistakes_are_explained() {
    let home = Home::new("usage");
    for (args, says) in [
        (&["frobnicate"][..], "invalid command 'frobnicate'"),
        (&["setup", "--wind", "bad"], "choose from mph, kmh, ms, kn"),
        (&["run", "--fast"], "unrecognized arguments: --fast"),
        (&["sources", "edit", "nobody"], "nobody"),
    ] {
        let (code, out) = home.run(args);
        assert_ne!(code, 0, "{args:?}");
        assert!(out.contains(says), "{args:?}: {out}");
    }
}

#[test]
fn the_phone_app_gets_json() {
    let home = Home::new("android");
    let status = || serde_json::from_str::<Value>(&android::status(home.path())).unwrap();
    assert_eq!(status()["configured"], false);
    assert!(android::seed_config(home.path()));
    assert!(!android::seed_config(home.path()), "seeding twice must change nothing");
    assert_eq!(status()["configured"], true);
    assert_eq!(status()["has_brief"], false);

    // A new city must not keep the old one's coordinates.
    home.write("config.json", r#"{"location": {"city": "Leeds", "latitude": 53.8}, "mine": 1}"#);
    android::set_city(home.path(), " Cardiff ");
    let cfg = home.config();
    assert_eq!(cfg["location"]["city"], "Cardiff");
    assert_eq!(cfg["location"]["latitude"], Value::Null);
    assert_eq!(cfg["mine"], 1);

    // A damaged file is set aside, or no city could ever be saved again.
    home.write("config.json", "{oops");
    android::set_city(home.path(), "Cardiff");
    assert_eq!(status()["city"], "Cardiff");
    assert_eq!(home.read("config.json.bad"), "{oops");
}
