//! The parsing and formatting functions must keep answering exactly as version
//! 2.0.0 did. Each line of `golden/functions.jsonl` is `[function, arguments,
//! answer]`, recorded from that version's Python code with awkward, partly
//! random input. One answer has changed on purpose since: the default Carbon
//! Brief feed allows 504 hours, not 168.

use chrono::NaiveDate;
use dailybrief::sources::{self, Section, Sections, Units};
use dailybrief::{config, dates, feed, location, markdown, text, url};
use serde_json::{Value, json};

fn section(s: &Section) -> Value {
    let mut out = sources::to_json(&Sections::from([("x".into(), s.clone())]))["x"].take();
    out["stale"] = json!(s.stale);
    out
}

fn call(name: &str, args: &[Value]) -> Value {
    let s = |i: usize| args[i].as_str().unwrap_or_default();
    let day = |i: usize| s(i).parse::<NaiveDate>().unwrap();
    let map = |i: usize| args[i].as_object().unwrap().clone();
    match name {
        "clean" => json!(text::clean_text(s(0), args[1].as_u64().unwrap() as usize)),
        "unescape" => json!(text::unescape(s(0))),
        "finger" => json!(text::title_fingerprint(s(0))),
        "quoted" => json!(text::quoted(s(0))),
        "when" => json!(dates::parse_when(s(0)).map(dates::iso)),
        "norm" => json!(url::normalise(s(0))),
        "host" => json!(url::host(s(0))),
        "quote" => json!(url::quote(s(0), "/")),
        "md" => json!(markdown::to_html(s(0))),
        "inline" => json!(markdown::inline(s(0))),
        "tldr" => json!(markdown::split_tldr(s(0))),
        "fmt" => json!(sources::fmt(args[0].as_f64(), s(1), args[2].as_u64().unwrap() as usize)),
        "feed" => {
            // One character per byte, so that any encoding fits in the file.
            let body: Vec<u8> = s(0).chars().map(|c| c as u8).collect();
            match feed::parse_feed(&body, "Src") {
                Err(_) => json!("ERR"),
                Ok(items) => items
                    .iter()
                    .map(|i| {
                        json!([i.title, i.link, i.when.map(dates::iso), i.source, i.key, i.summary])
                    })
                    .collect(),
            }
        }
        "weather" => section(&sources::read_weather(&args[0], day(1), Units::from_config(&map(2)))),
        "tech" => {
            let limit = args[1].as_u64().unwrap() as usize;
            section(&sources::read_tech(&args[0], limit, args[2].as_i64().unwrap()))
        }
        "otd" => section(&sources::pick_on_this_day(args[0].as_array().unwrap()).unwrap()),
        "holiday" => section(&sources::read_bank_holidays(&args[0], day(1), s(2))),
        "division" => {
            let field = |name| args[0][name].as_str().unwrap().to_owned();
            json!(location::uk_division(&location::Place {
                country: field("country"),
                country_code: field("country_code"),
                label: field("label"),
                ..Default::default()
            }))
        }
        "abroad" => json!(location::abroad(s(0))),
        "feeds" => {
            let cfg = map(0);
            let feeds: Vec<Value> = sources::configured_feeds(&cfg)
                .iter()
                .map(|f| {
                    let (items, age) = (f.max_items, f.max_age_hours);
                    json!([f.name, f.url, f.section, items, age, f.enabled, f.skip_titles])
                })
                .collect();
            let sizes: Vec<Value> =
                sources::feed_sections(&cfg).iter().map(|(n, f)| json!([n, f.len()])).collect();
            json!([feeds, sizes])
        }
        "adopt" => {
            let mut cfg = map(0);
            config::adopt_new_default_sections(&mut cfg);
            json!(config::sections(&cfg))
        }
        other => panic!("no such function: {other}"),
    }
}

/// Equal, with 2 and 2.0 the same number.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn answers_match_version_2() {
    let mut wrong = 0;
    for line in include_str!("golden/functions.jsonl").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let (name, args) = (case[0].as_str().unwrap(), case[1].as_array().unwrap());
        let got = call(name, args);
        if !same(&got, &case[2]) {
            wrong += 1;
            eprintln!("{name} {}\n  want {}\n  got  {got}", case[1], case[2]);
        }
    }
    assert_eq!(wrong, 0);
}
