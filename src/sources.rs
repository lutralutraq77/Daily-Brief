//! Keyless data collectors.
//!
//! Every collector returns a [`Section`] with an explicit status: `ok`, `empty`
//! (fetched, and there is genuinely nothing to report) or `failed` (with the
//! reason). "Nothing on" and "the API timed out" must never render the same, or
//! the brief silently shrinks over months and reads like a quiet news day.
//!
//! Dead sources, do not re-add: Reuters RSS (gone), AP RSS (serves HTML), CNN RSS
//! (200, but frozen since 2023), Sound on Sound (410), KVR Audio (HTML homepage).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde_json::{Map, Value, json};

use crate::config::{self, Config, as_int, plain, truthy};
use crate::dates::{When, iso, local_day, parse_when, short_day};
use crate::feed::{ATOM, Item, child, child_text, parse_feed, with_xml};
use crate::net::{Request, fetch, fetch_json, fetch_with};
use crate::platform::write_atomic;
use crate::text::{clean_text, title_fingerprint};
use crate::url::normalise;

const FEED_TYPES: &str = "application/rss+xml, application/xml, text/xml";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Empty,
    Failed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Empty => "empty",
            Status::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub enum Data {
    #[default]
    None,
    Items(Vec<Item>),
    Weather(Box<Weather>),
    Paper(Box<Paper>),
    Featured(Box<Featured>),
    OnThisDay {
        year: String,
        text: String,
    },
    Holiday {
        date: NaiveDate,
        title: String,
        days: i64,
    },
}

#[derive(Debug, Clone)]
pub struct Section {
    pub status: Status,
    pub data: Data,
    pub reason: String,
    pub elapsed_ms: u128,
    /// Set when a carried-over result is shown, saying from when.
    pub stale: String,
}

impl Section {
    pub fn new(status: Status, data: Data, reason: impl Into<String>) -> Section {
        Section { status, data, reason: reason.into(), elapsed_ms: 0, stale: String::new() }
    }
    pub fn ok(data: Data) -> Section {
        Section::new(Status::Ok, data, "")
    }
    pub fn empty(reason: impl Into<String>) -> Section {
        Section::new(Status::Empty, Data::None, reason)
    }
    pub fn failed(reason: impl Into<String>) -> Section {
        Section::new(Status::Failed, Data::None, reason)
    }
    pub fn usable(&self) -> bool {
        self.status == Status::Ok
    }
    pub fn items(&self) -> &[Item] {
        match &self.data {
            Data::Items(items) if self.usable() => items,
            _ => &[],
        }
    }
}

/// Collected sections by key, in the order the footer lists them.
pub type Sections = BTreeMap<String, Section>;

// ---- feeds ----

#[derive(Debug, Clone, PartialEq)]
pub struct Feed {
    pub name: String,
    pub url: String,
    pub section: String,
    pub max_items: usize,
    pub max_age_hours: i64,
    pub enabled: bool,
    pub skip_titles: Vec<String>,
    /// The entry as config.json has it, so that a save keeps its order and any
    /// keys this version does not use.
    saved: Map<String, Value>,
}

pub const DEFAULT_MAX_ITEMS: usize = 2;
pub const DEFAULT_MAX_AGE: i64 = 24;

impl Feed {
    pub fn new(name: &str, url: &str, section: &str, max_items: usize, max_age_hours: i64) -> Feed {
        Feed {
            name: name.into(),
            url: url.into(),
            section: section.into(),
            max_items,
            max_age_hours,
            enabled: true,
            skip_titles: Vec::new(),
            saved: Map::new(),
        }
    }

    /// Accept an object, or the older `["Name", "url", n]` form, and fill defaults.
    pub fn from_json(entry: &Value) -> Option<Feed> {
        let map = match entry {
            Value::Object(o) => o.clone(),
            Value::Array(a) if a.len() >= 2 => {
                let mut m = Map::new();
                m.insert("name".into(), json!(plain(&a[0])));
                m.insert("url".into(), json!(plain(&a[1])));
                m.extend(a.get(2).map(|n| ("max_items".to_owned(), n.clone())));
                m
            }
            _ => return None,
        };
        let get = |key: &str| map.get(key).map(plain).unwrap_or_default();
        let number = |key: &str, default: i64, hi: i64| {
            map.get(key).and_then(as_int).map_or(default, |n| n.clamp(1, hi))
        };
        if get("name").is_empty() || get("url").is_empty() {
            return None;
        }
        let mut feed = Feed::new(
            &get("name"),
            &get("url"),
            "news",
            number("max_items", DEFAULT_MAX_ITEMS as i64, 20) as usize,
            number("max_age_hours", DEFAULT_MAX_AGE, 24 * 90),
        );
        feed.set_section(&get("section"));
        feed.enabled = map.get("enabled").is_none_or(|v| truthy(Some(v)));
        let skip = match map.get("skip_titles") {
            Some(Value::Array(a)) => a.iter().map(plain).collect(),
            Some(v) => vec![plain(v)],
            None => vec![],
        };
        feed.skip_titles =
            skip.iter().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
        let filled = ["section", "max_items", "max_age_hours", "enabled", "skip_titles"];
        feed.saved = filled.map(|key| (key.to_owned(), Value::Null)).into_iter().collect();
        feed.saved.extend(map);
        Some(feed)
    }

    pub fn set_section(&mut self, section: &str) {
        let s = section.trim().to_lowercase();
        self.section = if s.is_empty() { "news".into() } else { s };
    }

    pub fn to_json(&self) -> Value {
        let mut m = self.saved.clone();
        let fields = [
            ("name", json!(self.name)),
            ("url", json!(self.url)),
            ("section", json!(self.section)),
            ("max_items", json!(self.max_items)),
            ("max_age_hours", json!(self.max_age_hours)),
            ("enabled", json!(self.enabled)),
            ("skip_titles", json!(self.skip_titles)),
        ];
        // A default feed says nothing about titles it does not skip.
        let silent = m.is_empty() && self.skip_titles.is_empty();
        let fields = fields.into_iter().filter(|(k, _)| !(silent && *k == "skip_titles"));
        m.extend(fields.map(|(k, v)| (k.to_owned(), v)));
        Value::Object(m)
    }
}

pub fn default_feeds() -> Vec<Feed> {
    let mut nature = Feed::new("Nature", "https://www.nature.com/nature.rss", "nature", 1, 168);
    // Nature's feed mixes research with errata, and a correction is not a paper
    // of the day.
    #[rustfmt::skip]
    let not_papers = [
        "author correction", "publisher correction", "erratum", "retraction",
        "editorial expression of concern", "matters arising",
    ];
    nature.skip_titles = not_papers.map(String::from).to_vec();
    vec![
        Feed::new("Phys.org", "https://phys.org/rss-feed/", "science", 2, 24),
        Feed::new("Guardian Science", "https://www.theguardian.com/science/rss", "science", 1, 24),
        // An analysis desk, not a wire, and it closes over Christmas: 356 hours
        // between posts in 2025-26, and over a week five other times since mid
        // 2024. Three weeks covers that and still catches a feed that has died.
        Feed::new("Carbon Brief", "https://www.carbonbrief.org/feed/", "climate", 2, 504),
        nature,
        Feed::new("Variety", "https://variety.com/feed/", "film", 1, 24),
        Feed::new("Hollywood Reporter", "https://www.hollywoodreporter.com/feed/", "film", 1, 24),
    ]
}

/// Every configured feed. An empty list means every feed was removed; only a
/// missing one means the defaults.
pub fn configured_feeds(cfg: &Config) -> Vec<Feed> {
    let present = |key: &str| cfg.get(key).filter(|v| !v.is_null());
    match present("feeds").or_else(|| present("news_feeds")) {
        None => default_feeds(),
        Some(v) => v.as_array().into_iter().flatten().filter_map(Feed::from_json).collect(),
    }
}

/// Enabled feeds grouped by section, in order of first appearance.
pub fn feed_sections(cfg: &Config) -> Vec<(String, Vec<Feed>)> {
    let mut grouped: Vec<(String, Vec<Feed>)> = Vec::new();
    for feed in configured_feeds(cfg).into_iter().filter(|f| f.enabled) {
        match grouped.iter_mut().find(|(name, _)| *name == feed.section) {
            Some((_, feeds)) => feeds.push(feed),
            None => grouped.push((feed.section.clone(), vec![feed])),
        }
    }
    grouped
}

fn fetch_feed(url: &str, name: &str) -> Result<Vec<Item>, String> {
    let resp = fetch(url, FEED_TYPES).map_err(|e| e.reason)?;
    parse_feed(&resp.body, name)
}

pub struct Probe {
    pub items: Vec<Item>,
    pub newest_age_hours: Option<f64>,
    pub redirected_to: Option<String>,
    pub elapsed_ms: u128,
}

/// Fetch and parse one feed, to validate it before it is saved.
pub fn probe_feed(url: &str, name: &str) -> Result<Probe, String> {
    let started = Instant::now();
    let resp = fetch(url, FEED_TYPES).map_err(|e| e.reason)?;
    let items = parse_feed(&resp.body, name)?;
    if items.is_empty() {
        return Err("parsed, but contains no items".into());
    }
    let newest = items.iter().filter_map(|i| i.when).max();
    Ok(Probe {
        newest_age_hours: newest.map(|w| (Utc::now() - w).num_seconds() as f64 / 3600.0),
        redirected_to: resp.redirected.then_some(resp.url),
        items,
        elapsed_ms: started.elapsed().as_millis(),
    })
}

/// One section's feeds, taking items per source rather than pooled: a recency
/// sort would hand the whole list to whoever publishes most.
///
/// The feeds are fetched at the same time, then merged in their configured order
/// so the result does not depend on which server answered first.
fn feed_group(feeds: &[Feed]) -> Section {
    let fetched: Vec<Result<Vec<Item>, String>> = thread::scope(|s| {
        let jobs: Vec<_> = feeds.iter().map(|f| s.spawn(|| fetch_feed(&f.url, &f.name))).collect();
        jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err("crashed".into()))).collect()
    });
    merge_feeds(feeds, fetched, Utc::now())
}

pub fn merge_feeds(feeds: &[Feed], fetched: Vec<Result<Vec<Item>, String>>, now: When) -> Section {
    let mut picked: Vec<Item> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (f, result) in feeds.iter().zip(fetched) {
        let mut items = match result {
            Ok(items) if items.is_empty() => {
                problems.push(format!("{}: 0 items", f.name));
                continue;
            }
            Ok(items) => items,
            Err(e) => {
                problems.push(format!("{}: {e}", f.name));
                continue;
            }
        };
        items.retain(|it| {
            let title = it.title.to_lowercase();
            !f.skip_titles.iter().any(|s| title.contains(s.as_str()))
        });
        let newest = items.iter().filter_map(|i| i.when).max();
        let cutoff = now - TimeDelta::hours(f.max_age_hours);
        items.retain(|it| it.when.is_none_or(|w| w >= cutoff));
        if items.is_empty() {
            let age = newest.map_or("unknown".into(), |w| format!("{}d", (now - w).num_days()));
            problems.push(format!("{}: stale (newest {age})", f.name));
            continue;
        }
        let mut taken = 0;
        for it in items {
            let fp = title_fingerprint(&it.title);
            if !fp.is_empty() && seen.contains(&fp) {
                continue; // the same story, already taken from another outlet
            }
            seen.push(fp);
            picked.push(it);
            taken += 1;
            if taken >= f.max_items {
                break;
            }
        }
    }
    let reason = problems.join("; ");
    if picked.is_empty() {
        return Section::failed(if reason.is_empty() { "no items".into() } else { reason });
    }
    Section::new(Status::Ok, Data::Items(picked), reason)
}

// ---- weather ----

#[derive(Debug, Clone)]
pub struct Units {
    pub temperature: &'static str,
    pub degree: &'static str,
    pub wind: &'static str,
    pub wind_symbol: &'static str,
    pub precipitation: &'static str,
    pub precipitation_symbol: &'static str,
    pub clock: &'static str,
}

impl Units {
    /// Anything unrecognised falls back to the default for that unit.
    pub fn from_config(cfg: &Config) -> Units {
        let u = config::object(cfg, "units");
        let get = |key: &str| u.get(key).map(plain).unwrap_or_default().to_lowercase();
        let (temperature, degree) = match get("temperature").as_str() {
            "fahrenheit" => ("fahrenheit", "°F"),
            _ => ("celsius", "°C"),
        };
        let (wind, wind_symbol) = match get("wind").as_str() {
            "kmh" => ("kmh", " km/h"),
            "ms" => ("ms", " m/s"),
            "kn" => ("kn", " kn"),
            _ => ("mph", " mph"),
        };
        let (precipitation, precipitation_symbol) = match get("precipitation").as_str() {
            "inch" => ("inch", "in"),
            _ => ("mm", "mm"),
        };
        let clock = if matches!(get("clock").as_str(), "12h" | "12") { "12h" } else { "24h" };
        Units { temperature, degree, wind, wind_symbol, precipitation, precipitation_symbol, clock }
    }
}

#[derive(Debug, Clone)]
pub struct Weather {
    pub for_date: String,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub precip_prob: Option<f64>,
    pub precip: Option<f64>,
    pub wind: Option<f64>,
    pub code: Option<i64>,
    /// The day's dominant condition, which can be worse than right now.
    pub condition: &'static str,
    pub now_temp: Option<f64>,
    pub now_feels: Option<f64>,
    pub now_condition: &'static str,
    pub sunrise: Option<String>,
    pub sunset: Option<String>,
    pub timezone: String,
    pub units: Units,
    /// The same numbers untouched, for the Claude engine: 63 is not 63.0.
    sent: Value,
}

/// A number that may be missing. Zero is a real value: 0 °C, a 0% chance of rain.
pub fn fmt(v: Option<f64>, unit: &str, places: usize) -> String {
    v.map_or("—".into(), |v| format!("{v:.places$}{unit}"))
}

/// Open-Meteo's published meaning for each WMO code.
fn condition(code: Option<i64>) -> Option<&'static str> {
    Some(match code? {
        0 => "Clear sky",
        1 => "Mainly clear",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 => "Fog",
        48 => "Freezing fog",
        51 => "Light drizzle",
        53 => "Drizzle",
        55 => "Heavy drizzle",
        56 => "Light freezing drizzle",
        57 => "Freezing drizzle",
        61 => "Light rain",
        63 => "Rain",
        65 => "Heavy rain",
        66 => "Light freezing rain",
        67 => "Freezing rain",
        71 => "Light snow",
        73 => "Snow",
        75 => "Heavy snow",
        77 => "Snow grains",
        80 => "Light showers",
        81 => "Showers",
        82 => "Violent showers",
        85 => "Light snow showers",
        86 => "Snow showers",
        95 => "Thunderstorm",
        96 => "Thunderstorm with hail",
        99 => "Thunderstorm with heavy hail",
        _ => return None,
    })
}

fn weather(lat: &Value, lon: &Value, today: NaiveDate, u: Units) -> Section {
    // Units are requested, not converted afterwards, so nothing drifts by rounding.
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,\
         precipitation_probability_max,precipitation_sum,sunrise,sunset,wind_speed_10m_max\
         &current=temperature_2m,apparent_temperature,weather_code\
         &timezone=auto&forecast_days=2\
         &temperature_unit={}&wind_speed_unit={}&precipitation_unit={}",
        plain(lat),
        plain(lon),
        u.temperature,
        u.wind,
        u.precipitation
    );
    match fetch_json(&url) {
        Ok(payload) => read_weather(&payload, today, u),
        Err(e) => Section::failed(e.reason),
    }
}

pub fn read_weather(payload: &Value, today: NaiveDate, units: Units) -> Section {
    if truthy(payload.get("error")) {
        let reason = payload.get("reason").map_or("API error".into(), plain);
        return Section::failed(reason);
    }
    let daily = &payload["daily"];
    let days: Vec<&str> =
        daily["time"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if days.is_empty() {
        return Section::failed("no daily data returned");
    }
    // Never assume the first entry is today: the API returns the location's day,
    // and this is the machine's.
    let today = today.to_string();
    let i = days.iter().position(|d| *d == today).unwrap_or(0);
    let col = |name: &str| &daily[name][i];
    let current = &payload["current"];
    let code = col("weather_code").as_i64();
    let sent = json!({
        "high": col("temperature_2m_max"),
        "low": col("temperature_2m_min"),
        "precip_prob": col("precipitation_probability_max"),
        "precip_mm": col("precipitation_sum"),
        "wind_mph": col("wind_speed_10m_max"),
        "code": col("weather_code"),
        "now_temp": current["temperature_2m"],
        "now_feels": current["apparent_temperature"],
    });
    Section::ok(Data::Weather(Box::new(Weather {
        for_date: days[i].to_owned(),
        high: col("temperature_2m_max").as_f64(),
        low: col("temperature_2m_min").as_f64(),
        precip_prob: col("precipitation_probability_max").as_f64(),
        precip: col("precipitation_sum").as_f64(),
        wind: col("wind_speed_10m_max").as_f64(),
        code,
        condition: condition(code).unwrap_or("Unknown"),
        now_temp: current["temperature_2m"].as_f64(),
        now_feels: current["apparent_temperature"].as_f64(),
        now_condition: condition(current["weather_code"].as_i64()).unwrap_or(""),
        sunrise: clock(col("sunrise"), units.clock),
        sunset: clock(col("sunset"), units.clock),
        timezone: payload.get("timezone").map(plain).unwrap_or_default(),
        units,
        sent,
    })))
}

/// `2026-08-13T05:40` to `05:40` or `5:40am`. Already local to the place.
fn clock(iso: &Value, style: &str) -> Option<String> {
    let s = iso.as_str()?;
    let (hh, mm) = (s.get(11..13)?, s.get(14..16)?);
    if style != "12h" {
        return Some(format!("{hh}:{mm}"));
    }
    let h: u32 = hh.parse().ok()?;
    let h12 = if h.is_multiple_of(12) { 12 } else { h % 12 };
    Some(format!("{h12}:{mm}{}", if h < 12 { "am" } else { "pm" }))
}

// ---- tech ----

/// Hacker News through Algolia: one request, scores included.
fn tech(limit: usize, min_points: i64) -> Section {
    match fetch_json("https://hn.algolia.com/api/v1/search?tags=front_page&hitsPerPage=20") {
        Ok(payload) => read_tech(&payload, limit, min_points),
        Err(e) => Section::failed(e.reason),
    }
}

pub fn read_tech(payload: &Value, limit: usize, min_points: i64) -> Section {
    let hits = payload["hits"].as_array().map(Vec::as_slice).unwrap_or_default();
    if hits.is_empty() {
        return Section::failed("no hits returned");
    }
    let items: Vec<Item> = hits
        .iter()
        .filter_map(|h| {
            let title = clean_text(h["title"].as_str().unwrap_or(""), 160);
            let points = h["points"].as_i64().unwrap_or(0);
            if title.is_empty() || points < min_points {
                return None;
            }
            let id = plain(&h["objectID"]);
            let link = match h["url"].as_str().filter(|u| !u.is_empty()) {
                Some(url) => normalise(url),
                None => normalise(&format!("https://news.ycombinator.com/item?id={id}")),
            };
            Some(Item {
                title,
                when: parse_when(h["created_at"].as_str().unwrap_or("")),
                source: format!("HN {points}"),
                key: if id.is_empty() { link.clone() } else { id },
                link,
                summary: String::new(),
            })
        })
        .take((limit * 3).max(1))
        .collect();
    if items.is_empty() {
        return Section::empty(format!("nothing above {min_points} points"));
    }
    Section::ok(Data::Items(items))
}

// ---- paper of the day ----

#[derive(Debug, Clone, PartialEq)]
pub struct Paper {
    pub id: String,
    pub title: String,
    pub r#abstract: String,
    pub authors: Vec<String>,
    pub category: String,
    pub published: Option<When>,
    pub link: String,
    pub read_minutes: i64,
}

impl Paper {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "abstract": self.r#abstract,
            "authors": self.authors,
            "category": self.category,
            "published": self.published.map(iso),
            "link": self.link,
            "read_minutes": self.read_minutes,
        })
    }

    fn from_json(v: &Value) -> Option<Paper> {
        let get = |key: &str| v.get(key).map(plain).unwrap_or_default();
        Some(Paper {
            id: get("id"),
            title: Some(get("title")).filter(|t| !t.is_empty())?,
            r#abstract: get("abstract"),
            authors: v["authors"].as_array()?.iter().map(plain).collect(),
            category: get("category"),
            published: parse_when(&get("published")),
            link: get("link"),
            read_minutes: v["read_minutes"].as_i64().unwrap_or(1),
        })
    }
}

/// Reading time at about 200 words a minute.
fn minutes(text: &str) -> i64 {
    ((text.split_whitespace().count() as f64 / 200.0).round_ties_even() as i64).max(1)
}

/// The newest submission in the configured arXiv categories.
///
/// A rate limit passes but the brief is written once and read all day, so the
/// last good paper is kept and shown, labelled, when arXiv cannot be reached.
fn paper(categories: &[String], cache: &Path) -> Section {
    let query: Vec<String> = categories.iter().map(|c| format!("cat:{c}")).collect();
    let url = format!(
        "https://export.arxiv.org/api/query?search_query={}\
         &sortBy=submittedDate&sortOrder=descending&max_results=5",
        query.join("+OR+")
    );
    let fetched = fetch_with(Request { retries: 1, ..Request::new(&url, "application/atom+xml") })
        .map_err(|e| e.reason)
        .and_then(|r| read_paper(&r.body, categories));
    match fetched {
        Ok(Some(paper)) => {
            let blob = json!({"cached_at": iso(Utc::now()), "data": paper.to_json()});
            // A cache that cannot be written must never break the brief.
            let _ = cache.parent().map(fs::create_dir_all);
            let _ = write_atomic(cache, blob.to_string());
            Section::ok(Data::Paper(Box::new(paper)))
        }
        // A quiet category is not a failure, so it does not fall back to the
        // cache: that would report an old paper as though it were new.
        Ok(None) => Section::empty(format!("no recent submissions in {}", categories.join(", "))),
        Err(e) => match read_paper_cache(cache, Utc::now()) {
            Some((paper, at)) => Section {
                stale: format!("carried over from {}", short_day(local_day(at))),
                ..Section::new(
                    Status::Ok,
                    Data::Paper(Box::new(paper)),
                    format!("arXiv unreachable ({e}); showing the cached paper"),
                )
            },
            None => Section::failed(e),
        },
    }
}

pub fn read_paper(body: &[u8], categories: &[String]) -> Result<Option<Paper>, String> {
    with_xml(body, |root| {
        let e = child(root, ATOM, "entry")?;
        let id = child_text(e, ATOM, "id");
        let id = id.rsplit_once("/abs/").map_or(id.as_str(), |(_, id)| id);
        let base = id.split('v').next().filter(|b| !b.is_empty()).unwrap_or(id);
        let r#abstract = clean_text(&child_text(e, ATOM, "summary"), 460);
        Some(Paper {
            id: base.to_owned(),
            title: clean_text(&child_text(e, ATOM, "title"), 220),
            authors: e
                .children()
                .filter(|c| c.has_tag_name((ATOM, "author")))
                .map(|a| clean_text(&child_text(a, ATOM, "name"), 60))
                .collect(),
            category: match child(e, "http://arxiv.org/schemas/atom", "primary_category") {
                Some(c) => c.attribute("term").unwrap_or("None").to_owned(),
                None => categories.first().cloned().unwrap_or_default(),
            },
            published: parse_when(&child_text(e, ATOM, "published")),
            link: format!("https://arxiv.org/abs/{id}"),
            read_minutes: minutes(&r#abstract),
            r#abstract,
        })
    })
}

/// The cached paper and when it was cached, unless absent, damaged or over a week old.
pub fn read_paper_cache(path: &Path, now: When) -> Option<(Paper, When)> {
    let blob: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let at = parse_when(blob["cached_at"].as_str()?)?;
    let age = now - at;
    // A little negative age is clock skew; a lot means the file cannot be trusted.
    if age > TimeDelta::days(7) || age < TimeDelta::minutes(-5) {
        return None;
    }
    Some((Paper::from_json(&blob["data"])?, at))
}

// ---- news of the day ----

#[derive(Debug, Clone)]
pub struct Featured {
    pub source: String,
    pub title: String,
    pub link: String,
    pub summary: String,
    pub when: Option<When>,
    pub read_minutes: Option<i64>,
}

fn featured(feed: &Config) -> Section {
    let name = feed.get("name").map_or("Featured".into(), plain);
    let url = config::text(feed, "url");
    match fetch_feed(url, &name) {
        Err(e) => Section::failed(e),
        Ok(items) => match items.into_iter().next() {
            None => Section::failed("feed contains no items"),
            Some(it) => Section::ok(Data::Featured(Box::new(Featured {
                source: name,
                read_minutes: (!it.summary.is_empty()).then(|| minutes(&it.summary)),
                title: it.title,
                link: it.link,
                summary: it.summary,
                when: it.when,
            }))),
        },
    }
}

// ---- on this day ----

/// Marks an entry as maths, science or medicine. Strong terms are unambiguous;
/// weak ones also fire on exploration and politics, so they only break ties.
#[rustfmt::skip]
const STRONG: &[&str] = &[
    "physic", "astronom", "telescope", "orbit", "spacecraft", "satellite", "cosmonaut",
    "astronaut", "quantum", "relativ", "particle", "atom", "nuclear", "radioactiv", "electron",
    "neutron", "x-ray", "laser", "supernova", "comet", "asteroid", "eclipse", "nasa", "cern",
    "apollo", "sputnik", "mathematic", "geometr", "algebra", "theorem", "calculus", "equation",
    "topolog", "logarithm", "algorithm", "cryptograph", "computer", "chemist", "molecul",
    "periodic table", "isotope", "dna", "genome", "genetic", "evolution", "biolog", "protein",
    "microscope", "bacteri", "virus", "medic", "vaccin", "surger", "surgeon", "anaesthe",
    "anesthe", "antibiotic", "penicillin", "transplant", "epidemic", "pandemic", "insulin",
    "smallpox", "polio", "physician", "antisepsis", "anatom", "cholera", "tuberculosis",
    "nobel prize", "scientist", "laborator", "periodic law",
];
const WEAK: &[&str] =
    &["discover", "invent", "experiment", "patent", "publish", "theory", "element"];

pub fn science_score(text: &str) -> usize {
    let low = text.to_lowercase();
    let hits = |terms: &[&str]| terms.iter().filter(|t| low.contains(**t)).count();
    2 * hits(STRONG) + hits(WEAK)
}

fn on_this_day(today: NaiveDate) -> Section {
    let day = today.format("%m/%d").to_string();
    let mut last = "unavailable".to_owned();
    let mut pool: Vec<Value> = Vec::new();
    // The curated list often holds no science at all, so the wider one is a second
    // pool before settling for the best general entry.
    for kind in ["selected", "events"] {
        for base in ["api.wikimedia.org/feed/v1/wikipedia/en", "en.wikipedia.org/api/rest_v1/feed"]
        {
            match fetch_json(&format!("https://{base}/onthisday/{kind}/{day}")) {
                Err(e) => last = e.reason,
                Ok(mut payload) => {
                    if let Value::Array(entries) = payload[kind].take()
                        && !entries.is_empty()
                    {
                        pool.extend(entries);
                        break;
                    }
                }
            }
        }
        if pool.iter().any(|e| science_score(e["text"].as_str().unwrap_or("")) > 0) {
            break;
        }
    }
    pick_on_this_day(&pool).unwrap_or_else(|| Section::failed(last))
}

/// The most scientific entry; ties go to the fullest one, then the first.
pub fn pick_on_this_day(pool: &[Value]) -> Option<Section> {
    let mut best: Option<((usize, usize), &Value)> = None;
    for e in pool {
        let text = e["text"].as_str().unwrap_or("");
        let rank = (science_score(text), text.chars().count());
        if best.is_none_or(|(top, _)| rank > top) {
            best = Some((rank, e));
        }
    }
    let ((score, _), e) = best?;
    let data = Data::OnThisDay {
        year: plain(&e["year"]),
        text: clean_text(e["text"].as_str().unwrap_or(""), 260),
    };
    let reason = if score > 0 { "" } else { "nothing scientific listed today" };
    Some(Section::new(Status::Ok, data, reason))
}

// ---- bank holidays ----

fn bank_holiday(today: NaiveDate, division: &str) -> Section {
    match fetch_json("https://www.gov.uk/bank-holidays.json") {
        Ok(payload) => read_bank_holidays(&payload, today, division),
        Err(e) => Section::failed(e.reason),
    }
}

/// Reports nothing unless a holiday is within ten days.
pub fn read_bank_holidays(payload: &Value, today: NaiveDate, division: &str) -> Section {
    const WITHIN: i64 = 10;
    let events = payload[division]["events"].as_array().map(Vec::as_slice).unwrap_or_default();
    if events.is_empty() {
        return Section::failed(format!("no events for division {division}"));
    }
    let dated: Vec<(NaiveDate, &Value)> =
        events.iter().filter_map(|e| Some((e["date"].as_str()?.parse().ok()?, e))).collect();
    // Once the published file lapses this section would go silently blank.
    let horizon = dated.iter().map(|(d, _)| *d).max().unwrap_or(today).max(today);
    if (horizon - today).num_days() < 90 {
        return Section::failed(format!("gov.uk data runs out {horizon} - update source"));
    }
    let next = dated
        .iter()
        .map(|(date, e)| (*date, clean_text(e["title"].as_str().unwrap_or(""), 80)))
        .filter(|(d, _)| (0..=WITHIN).contains(&(*d - today).num_days()))
        .min();
    match next {
        None => Section::empty(format!("none within {WITHIN} days")),
        Some((date, title)) => {
            Section::ok(Data::Holiday { days: (date - today).num_days(), date, title })
        }
    }
}

// ---- driver ----

type Job = Box<dyn FnOnce() -> Section + Send>;

/// Run every enabled collector at once under one absolute deadline.
pub fn collect(cfg: &Config, today: NaiveDate, home: &Path) -> Sections {
    let mut enabled = config::sections(cfg);
    if enabled.is_empty() {
        enabled = ["weather", "news", "tech", "onthisday", "bankholiday"].map(String::from).into();
    }
    let on = |name: &str| enabled.iter().any(|s| s == name);
    let mut jobs: Vec<(String, Job)> = Vec::new();
    let mut out = Sections::new();

    let loc = config::object(cfg, "location");
    if on("weather") {
        match (loc.get("latitude").cloned(), loc.get("longitude").cloned()) {
            (Some(lat), Some(lon)) if !lat.is_null() && !lon.is_null() => {
                let units = Units::from_config(cfg);
                jobs.push(("weather".into(), Box::new(move || weather(&lat, &lon, today, units))));
            }
            _ => {
                let reason = "no location set - run `dailybrief setup <city>`";
                out.insert("weather".into(), Section::failed(reason));
            }
        }
    }
    for (section, feeds) in feed_sections(cfg) {
        if on(&section) {
            jobs.push((format!("feed:{section}"), Box::new(move || feed_group(&feeds))));
        }
    }
    if on("tech") {
        let limit = tech_items(cfg);
        let min_points = config::int(cfg, "tech_min_points", 100);
        jobs.push(("tech".into(), Box::new(move || tech(limit, min_points))));
    }
    if on("paper") {
        let mut categories = config::strings(cfg, "paper_categories");
        if categories.is_empty() {
            categories = vec!["eess.AS".into(), "cs.SD".into()];
        }
        let cache: PathBuf = home.join("cache").join("paper.json");
        jobs.push(("paper".into(), Box::new(move || paper(&categories, &cache))));
    }
    if on("featured") {
        let mut feed = config::object(cfg, "featured_feed");
        if feed.is_empty() {
            feed = config::object(&config::defaults(), "featured_feed");
        }
        jobs.push(("featured".into(), Box::new(move || featured(&feed))));
    }
    if on("onthisday") {
        jobs.push(("onthisday".into(), Box::new(move || on_this_day(today))));
    }
    // An empty division means the location is outside the UK.
    let division = match cfg.get("bank_holiday_division") {
        None => "england-and-wales".to_owned(),
        Some(v) => plain(v),
    };
    if on("bankholiday") && !division.is_empty() {
        jobs.push(("bankholiday".into(), Box::new(move || bank_holiday(today, &division))));
    }

    let deadline = config::int(cfg, "deadline_seconds", 90).max(0) as u64;
    out.extend(run_all(jobs, deadline));
    out
}

pub fn tech_items(cfg: &Config) -> usize {
    config::int(cfg, "tech_items", 2).max(0) as usize
}

/// The threads are never joined, so one stalled server cannot hold the run past
/// its deadline; they end with the process, or when their request times out.
fn run_all(jobs: Vec<(String, Job)>, deadline_s: u64) -> Sections {
    let (tx, rx) = mpsc::channel();
    let keys: Arc<Vec<String>> = Arc::new(jobs.iter().map(|(k, _)| k.clone()).collect());
    for (key, job) in jobs {
        let tx = tx.clone();
        thread::spawn(move || {
            let started = Instant::now();
            // A bug in one collector must not take the brief down with it.
            let mut section = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                .unwrap_or_else(|e| {
                    Section::failed(format!("collector crashed: {}", panic_text(&*e)))
                });
            section.elapsed_ms = started.elapsed().as_millis();
            let _ = tx.send((key, section));
        });
    }
    drop(tx);
    let end = Instant::now() + Duration::from_secs(deadline_s);
    let mut out = Sections::new();
    while let Ok((key, section)) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        out.insert(key, section);
    }
    for key in keys.iter() {
        out.entry(key.clone())
            .or_insert_with(|| Section::failed(format!("exceeded {deadline_s}s deadline")));
    }
    out
}

/// What a panic said.
pub fn panic_text(e: &(dyn std::any::Any + Send)) -> String {
    let text = e.downcast_ref::<String>().map(String::as_str);
    text.or_else(|| e.downcast_ref::<&str>().copied()).unwrap_or("unknown error").to_owned()
}

/// Everything collected, as the JSON the optional Claude engine writes from.
pub fn to_json(secs: &Sections) -> Value {
    let when = |w: &Option<DateTime<Utc>>| w.map(iso);
    let mut out = Map::new();
    for (key, s) in secs {
        let data = match &s.data {
            Data::None => Value::Null,
            Data::Items(items) => items
                .iter()
                .map(|i| {
                    json!({
                        "title": i.title, "link": i.link, "when": when(&i.when),
                        "source": i.source, "key": i.key, "summary": i.summary,
                    })
                })
                .collect(),
            Data::Weather(w) => json!({
                "for_date": w.for_date, "high": w.sent["high"], "low": w.sent["low"],
                "precip_prob": w.sent["precip_prob"], "precip_mm": w.sent["precip_mm"],
                "wind_mph": w.sent["wind_mph"], "code": w.sent["code"],
                "condition": w.condition, "now_temp": w.sent["now_temp"],
                "now_feels": w.sent["now_feels"], "now_condition": w.now_condition,
                "sunrise": w.sunrise, "sunset": w.sunset, "timezone": w.timezone,
                "units": {
                    "temperature": w.units.temperature,
                    "temperature_symbol": w.units.degree,
                    "wind": w.units.wind,
                    "wind_symbol": w.units.wind_symbol,
                    "precipitation": w.units.precipitation,
                    "precipitation_symbol": w.units.precipitation_symbol,
                    "clock": w.units.clock,
                },
            }),
            Data::Paper(p) => p.to_json(),
            Data::Featured(f) => json!({
                "source": f.source, "title": f.title, "link": f.link, "summary": f.summary,
                "when": when(&f.when), "read_minutes": f.read_minutes,
            }),
            Data::OnThisDay { year, text } => {
                let year = year.parse::<i64>().map_or(json!(year), Value::from);
                json!({"year": year, "text": text, "on_topic": s.reason.is_empty()})
            }
            Data::Holiday { date, title, days } => {
                json!({"date": date.to_string(), "title": title, "days": days})
            }
        };
        out.insert(
            key.clone(),
            json!({"status": s.status.as_str(), "reason": s.reason, "data": data}),
        );
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carbon_brief_may_close_for_christmas_but_not_for_good() {
        let feeds: Vec<Feed> =
            default_feeds().into_iter().filter(|f| f.section == "climate").collect();
        let posted: When = "2025-12-18T14:15:27Z".parse().unwrap();
        let story =
            Item { title: "Last of the year".into(), when: Some(posted), ..Item::default() };
        let after = |hours| {
            merge_feeds(&feeds, vec![Ok(vec![story.clone()])], posted + TimeDelta::hours(hours))
        };
        assert_eq!(after(355).items().len(), 1);
        assert_eq!(after(24 * 22).status, Status::Failed);
        assert_eq!(after(24 * 22).reason, "Carbon Brief: stale (newest 22d)");
    }

    #[test]
    fn a_stalled_collector_does_not_hold_the_run() {
        let started = Instant::now();
        let jobs: Vec<(String, Job)> = vec![
            (
                "slow".into(),
                Box::new(|| {
                    thread::sleep(Duration::from_secs(10));
                    Section::empty("")
                }),
            ),
            ("quick".into(), Box::new(|| Section::empty(""))),
            ("broken".into(), Box::new(|| panic!("boom"))),
        ];
        let out = run_all(jobs, 1);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(out["slow"].reason, "exceeded 1s deadline");
        assert_eq!(out["quick"].status, Status::Empty);
        assert_eq!(out["broken"].reason, "collector crashed: boom");
    }
}
