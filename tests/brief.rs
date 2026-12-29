//! One whole brief from recorded replies, compared byte for byte with the page
//! and the Markdown that version 2.0.0 made of them.

// Item times are shown in local time, which only this route can pin.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use dailybrief::platform::App;
use dailybrief::sources::{self, Data, Section, Sections, Units};
use dailybrief::{compose, config, feed, markdown, previews};
use serde_json::Value;

fn golden(name: &str) -> String {
    fs::read_to_string(Path::new("tests/golden/brief").join(name)).unwrap()
}

fn reply(name: &str) -> Value {
    serde_json::from_str(&golden(name)).unwrap()
}

/// Blank out the time of writing: the text from after `before` up to `until`.
fn mask(html: &mut String, before: &str, until: &str) {
    let start = html.find(before).unwrap() + before.len();
    let end = start + html[start..].find(until).unwrap();
    html.replace_range(start..end, "NOW");
}

/// What a feed's site answered. Those not listed refused.
fn fetched(f: &sources::Feed) -> Result<Vec<feed::Item>, String> {
    let file = match &*f.name {
        "Phys.org" => "phys.org.xml",
        "Carbon Brief" => "carbonbrief.xml",
        "Nature" => "nature.xml",
        "Variety" => "variety.xml",
        _ => return Err("HTTP 403".into()),
    };
    Ok(feed::parse_feed(golden(file).as_bytes(), &f.name).unwrap())
}

#[test]
fn page_and_markdown_match_version_2() {
    // SAFETY: this is the only test in the program, and nothing has read it yet.
    unsafe { std::env::set_var("TZ", "UTC") };
    let now: DateTime<Utc> = "2026-08-13T09:00:00Z".parse().unwrap();
    let today = now.date_naive();
    let app = App { home: PathBuf::from("nowhere"), android: false };
    let mut cfg = config::defaults();
    cfg["location"]["label"] = "Edinburgh, Scotland, United Kingdom".into();

    let mut secs = Sections::new();
    let units = Units::from_config(&config::object(&cfg, "units"));
    secs.insert("weather".into(), sources::read_weather(&reply("weather.json"), today, units));
    for (name, feeds) in sources::feed_sections(&cfg) {
        let replies = feeds.iter().map(fetched).collect();
        secs.insert(format!("feed:{name}"), sources::merge_feeds(&feeds, replies, now));
    }
    secs.insert("tech".into(), sources::read_tech(&reply("tech.json"), 2, 100));
    let paper = sources::read_paper(golden("paper.xml").as_bytes(), &[]).unwrap().unwrap();
    secs.insert("paper".into(), Section::ok(Data::Paper(Box::new(paper))));
    secs.insert("featured".into(), Section::failed("HTTP 403"));
    let pool = reply("onthisday.json")["selected"].as_array().unwrap().clone();
    secs.insert("onthisday".into(), sources::pick_on_this_day(&pool).unwrap());
    let holidays = sources::read_bank_holidays(&reply("holidays.json"), today, "england-and-wales");
    secs.insert("bankholiday".into(), holidays);

    let notices = ["System clock is 45 min off <network> time".to_owned()];
    let md = compose::markdown(&cfg, today, &secs, &notices);
    assert_eq!(md, golden("expected.md"));

    let (tldr, _) = markdown::split_tldr(&md);
    let mut html = compose::html(&app, &cfg, today, &secs, &notices, 1.234, &tldr);
    mask(&mut html, r#"name="generated" content=""#, "\"");
    mask(&mut html, "<p>Edinburgh · ", "</p>");
    if html != golden("expected.html") {
        let want = golden("expected.html");
        let (got, want) = html.lines().zip(want.lines()).find(|(a, b)| a != b).unwrap_or_default();
        panic!("the page differs, first here:\n got  {got}\n want {want}");
    }

    let cards = previews::from_sections(&secs, "2026-08-13");
    assert_eq!(cards["paper"]["title"], "Neural Audio Codecs & You");
    assert_eq!(cards["climate"]["title"], "Analysis: Emissions fell");
}
