//! What each subcommand does.

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use chrono::{NaiveDate, TimeDelta};
use serde_json::{Value, json};

use crate::claude;
use crate::compose;
use crate::config::{self, Config, plain, truthy};
use crate::dates::{long_day, now_hhmm, now_stamp, today};
use crate::icon;
use crate::location::{self, Place};
use crate::markdown::{split_tldr, to_html};
use crate::net;
use crate::page::render_prose;
use crate::platform::{self, App, write_atomic};
use crate::previews;
use crate::process::quiet;
use crate::say;
use crate::sources::{self, Feed, Section, Sections, Status, Units, feed_sections};
use crate::text::{clip, quoted};
use crate::url;

/// The process exit code, or a reason that nothing could be done.
pub type Outcome = Result<i32, Box<dyn Error>>;

const PREVIEW_HINT: &str = "dailybrief run --force --open";

// ---- run ----

/// How a run went, for callers that show it themselves.
#[derive(Default)]
pub struct Report {
    pub code: i32,
    pub error: String,
    /// `weather=ok, tech=failed, …`
    pub sections: String,
    /// A page was written, but every source failed.
    pub nothing_fetched: bool,
}

struct Brief {
    markdown: String,
    secs: Sections,
    notices: Vec<String>,
    elapsed_s: f64,
    /// Set when Claude wrote it.
    claude: Option<claude::Written>,
}

/// Fetch everything, plus any warning that deserves a banner.
fn collect(app: &App, cfg: &mut Config, today: NaiveDate) -> (Sections, Vec<String>) {
    let mut notices = Vec::new();
    net::reset_clock_check();
    // A captive portal answers everything with a 200 login page, so without this
    // check the brief looks quiet rather than broken.
    if let Err(why) = net::online() {
        notices.push(format!("OFFLINE — {why}. Nothing fetched today."));
        let down = |name| (name, Section::failed(why.clone()));
        return (config::sections(cfg).into_iter().map(down).collect(), notices);
    }
    // Only once online: an edited city must take effect on this run.
    notices.extend(location::resolve(app, cfg));
    let secs = sources::collect(cfg, today, &app.home);
    if let Some(skew) = net::clock_skew_minutes().filter(|m| *m > 10.0) {
        notices.push(format!(
            "System clock is {skew:.0} min off server time — date-based sections may be wrong."
        ));
    }
    (secs, notices)
}

/// Collect, then write with whichever engine is available. A missing credential
/// costs the prose and nothing else.
fn generate(app: &App, cfg: &mut Config, today: NaiveDate) -> Brief {
    let started = Instant::now();
    let (secs, mut notices) = collect(app, cfg, today);

    let mut engine = engine(cfg);
    let mut credential = None;
    if engine == "auto" {
        credential = claude::credential(app, cfg);
        engine = if credential.is_some() { "claude".into() } else { "local".into() };
        let how = credential.as_ref().map_or("none", |c| &c.how);
        app.log(&format!("engine=auto resolved to {engine} (credential: {how})"));
    }
    let mut written = None;
    if engine == "claude" {
        match claude::write(app, cfg, &secs, &notices, today, credential) {
            Ok(w) => written = Some(w),
            Err(e) => {
                app.log(&format!("WARN: Claude synthesis failed ({e}); rendering locally instead"));
                let first = clip(e.lines().next().unwrap_or(""), 120);
                notices.push(format!("Claude synthesis failed ({first}) — rendered locally."));
            }
        }
    }
    let markdown = match &written {
        Some(w) => w.markdown.clone(),
        None => compose::markdown(cfg, &secs, &notices),
    };
    let elapsed_s = (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    Brief { markdown, secs, notices, elapsed_s, claude: written }
}

fn engine(cfg: &Config) -> String {
    config::text(cfg, "engine").to_lowercase()
}

/// Present while the day's brief is a failure page, or fetched nothing.
fn retry_marker(app: &App, day: NaiveDate) -> PathBuf {
    app.briefs().join(format!("{day}.retry"))
}

pub fn run(app: &App, force: bool, open: bool) -> Result<Report, Box<dyn Error>> {
    let mut cfg = config::load(app);
    fs::create_dir_all(app.briefs())?;
    #[cfg(windows)]
    crate::windows::register_links_if_missing(app);

    // One look at the calendar for the whole run: Claude can take minutes, and a
    // run that crosses midnight must not file one day's data under the next.
    let today = today();
    let page_path = app.briefs().join(format!("{today}.html"));
    let marker = retry_marker(app, today);
    if page_path.exists() && !force && !marker.exists() {
        app.log(&format!("Brief for {today} already exists; skipping (use --force to regenerate)"));
        if open {
            open_brief(app, &cfg, Some(&page_path))?;
        }
        return Ok(Report::default());
    }

    let engine = config::text(&cfg, "engine");
    app.log(&format!("--- generating brief for {today} (engine={engine}) ---"));
    let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let brief = generate(app, &mut cfg, today);
        let page = render(app, &cfg, today, &brief);
        (brief, page)
    }));
    let (brief, page) = match made {
        Ok(made) => made,
        Err(e) => return failed_run(app, &cfg, today, &sources::panic_text(&*e)),
    };
    let statuses = brief.secs.iter().map(|(k, s)| format!("{k}={}", s.status.as_str()));
    let sections = statuses.collect::<Vec<_>>().join(", ");
    app.log(&format!("sections: {sections}"));

    write_atomic(&app.briefs().join(format!("{today}.md")), &brief.markdown)?;
    write_atomic(&page_path, &page)?;
    // Offline, or every source down: keep the page, but let the next unforced run
    // try again instead of skipping the day.
    let nothing_fetched =
        !brief.secs.is_empty() && brief.secs.values().all(|s| s.status == Status::Failed);
    if nothing_fetched {
        fs::write(&marker, "")?;
    } else {
        remove(&marker)?;
    }
    // Atomic, because the page's Refresh button reloads this file on a timer.
    write_atomic(&app.latest(), &page)?;
    let mut cards = previews::from_sections(&brief.secs, &today.to_string());
    previews::save(app, &mut cards)?;
    prune_old(app, config::int(&cfg, "keep_days", 60), today);

    let statuses: Config =
        brief.secs.iter().map(|(k, s)| (k.clone(), json!(s.status.as_str()))).collect();
    let state = json!({
        "last_run": now_stamp(),
        "last_status": "ok",
        "last_brief": page_path.to_string_lossy(),
        "last_cost": brief.claude.as_ref().and_then(|c| c.cost_usd),
        "last_engine": if brief.claude.is_some() { "claude" } else { "local" },
        "last_sections": statuses,
        "last_error": "", // cleared, or an old error outlives its cause
    });
    config::save_state(app, state);
    let chars = brief.markdown.chars().count();
    app.log(&format!("Brief written to {} ({chars} chars)", page_path.display()));

    if truthy(cfg.get("toast")) {
        let body = previews::notification(&cards);
        let attribution = "Paper + climate · Click to read";
        platform::notify(app, "Your daily brief is ready", &body, attribution);
    }
    if open || truthy(cfg.get("auto_open")) {
        open_brief(app, &cfg, Some(&page_path))?;
    }
    Ok(Report { code: 0, error: String::new(), sections, nothing_fetched })
}

fn render(app: &App, cfg: &Config, today: NaiveDate, brief: &Brief) -> String {
    let (tldr, body) = split_tldr(&brief.markdown);
    let Some(claude) = &brief.claude else {
        let Brief { secs, notices, elapsed_s, .. } = brief;
        return compose::html(app, cfg, today, secs, notices, *elapsed_s, &tldr);
    };
    let model = cfg.get("model").map(plain).unwrap_or_default();
    let cost = claude.cost_usd.map(|c| format!("${c:.3}")).unwrap_or_default();
    let status = [now_hhmm(), format!("claude/{model}"), cost, today.to_string()];
    render_prose(app, &long_day(today), &tldr, &to_html(&body), &status.each_ref().map(|s| &**s))
}

/// Say what went wrong on the page itself, and leave the day open for a retry.
fn failed_run(
    app: &App,
    cfg: &Config,
    today: NaiveDate,
    error: &str,
) -> Result<Report, Box<dyn Error>> {
    app.log(&format!("ERROR: {error}"));
    let detail = to_html(&format!("```\n{error}\n```"));
    let page = render_prose(
        app,
        &long_day(today),
        "The brief could not be generated.",
        &format!(
            "<div class=\"error\"><h3>What went wrong</h3>{detail}</div>\
             <p>Full log: <code>logs/dailybrief.log</code></p>"
        ),
        &["Failed", &now_hhmm(), "Daily Brief - failed run"],
    );
    write_atomic(&app.briefs().join(format!("{today}.html")), &page)?;
    fs::write(retry_marker(app, today), "")?;
    write_atomic(&app.latest(), &page)?;
    let error = clip(error, 500);
    config::save_state(
        app,
        json!({"last_run": now_stamp(), "last_status": "error", "last_error": error}),
    );
    if truthy(cfg.get("toast")) {
        let first = clip(error.lines().next().unwrap_or(""), 180);
        platform::notify(app, "Daily Brief failed", first, "Click to see details");
    }
    Ok(Report { code: 1, error: error.to_owned(), ..Report::default() })
}

/// Delete a file that may not be there.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Files in briefs/ named for a day, oldest first, optionally of one extension.
fn dated(app: &App, extension: Option<&str>) -> Vec<(NaiveDate, PathBuf)> {
    let entries = fs::read_dir(app.briefs()).into_iter().flatten().flatten();
    let mut found: Vec<_> = entries
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?;
            let (stem, ext) = name.split_once('.')?;
            let day = stem.parse().ok().filter(|_| stem.len() == 10)?;
            extension.is_none_or(|want| want == ext).then_some((day, path))
        })
        .collect();
    found.sort();
    found
}

fn prune_old(app: &App, keep_days: i64, today: NaiveDate) {
    let Some(cutoff) = TimeDelta::try_days(keep_days).and_then(|d| today.checked_sub_signed(d))
    else {
        return;
    };
    if keep_days > 0 {
        for (_, path) in dated(app, None).into_iter().take_while(|(day, _)| *day < cutoff) {
            let _ = fs::remove_file(path);
        }
    }
}

// ---- open ----

/// A Chromium browser that can show the brief as a window of its own.
fn find_browser(cfg: &Config) -> Option<PathBuf> {
    let configured = config::text(cfg, "browser");
    if configured == "default" {
        return None;
    }
    if !matches!(configured, "" | "auto") && Path::new(configured).exists() {
        return Some(configured.into());
    }
    if !cfg!(windows) {
        return None;
    }
    let dir = |var: &str, usual: &str| {
        PathBuf::from(std::env::var_os(var).unwrap_or_else(|| usual.into()))
    };
    let pf = dir("ProgramFiles", r"C:\Program Files");
    let pf86 = dir("ProgramFiles(x86)", r"C:\Program Files (x86)");
    let local = dir("LOCALAPPDATA", "");
    let (edge, chrome) =
        ("Microsoft/Edge/Application/msedge.exe", "Google/Chrome/Application/chrome.exe");
    [pf86.join(edge), pf.join(edge), pf.join(chrome), pf86.join(chrome), local.join(chrome)]
        .into_iter()
        .find(|p| p.exists())
}

pub fn open_brief(app: &App, cfg: &Config, path: Option<&Path>) -> io::Result<()> {
    let latest = app.latest();
    let mut target = path.unwrap_or(&latest);
    if !target.exists() {
        target = &latest;
        fs::create_dir_all(app.briefs())?;
        let html = "<p>Run <code>dailybrief run</code> to generate one now, \
                    or wait for the scheduled task to fire.</p>";
        let lede = "Nothing has been generated on this machine so far.";
        let page = render_prose(app, "No brief yet", lede, html, &["Daily Brief"]);
        write_atomic(target, page)?;
    }
    let target = std::path::absolute(target)?;
    if let Some(browser) = find_browser(cfg) {
        let path = target.to_string_lossy().replace('\\', "/");
        let url = format!("file:///{}", url::quote(path.trim_start_matches('/'), "/:"));
        let size = config::text(cfg, "window_size");
        let mut cmd = Command::new(browser);
        match quiet(cmd.args([format!("--app={url}"), format!("--window-size={size}")])).spawn() {
            Ok(_) => return Ok(()),
            Err(e) => app.log(&format!(
                "WARN: app-window launch failed ({e}); falling back to default handler"
            )),
        }
    }
    platform::open_path(app, &target);
    Ok(())
}

pub fn open(app: &App) -> Outcome {
    open_brief(app, &config::load(app), None)?;
    Ok(0)
}

/// `dailybrief:<verb>` links: notification clicks and the page's Refresh button.
///
/// A refresh rewrites latest.html and opens nothing: the page that asked for it
/// reloads itself.
pub fn protocol(app: &App, link: &str) -> Outcome {
    let verb = link.split_once(':').map_or(link, |(_, verb)| verb).trim().to_lowercase();
    match verb.trim_end_matches('/') {
        "refresh" => return Ok(run(app, true, false)?.code),
        "" | "open" => {}
        other => {
            app.log(&format!("WARN: unknown protocol verb {}; opening instead", quoted(other)));
        }
    }
    open(app)
}

pub fn render_last(app: &App, open: bool) -> Outcome {
    let Some((day, src)) = dated(app, Some("md")).pop() else {
        say!("No saved markdown to re-render.");
        return Ok(1);
    };
    let (tldr, body) = split_tldr(&fs::read_to_string(&src)?);
    let status = ["Re-rendered", &now_hhmm(), &day.to_string()];
    let page = render_prose(app, &long_day(day), &tldr, &to_html(&body), &status);
    let out = src.with_extension("html");
    write_atomic(&out, &page)?;
    write_atomic(&app.latest(), &page)?;
    say!("Re-rendered {day}.md -> {}", out.display());
    if open {
        open_brief(app, &config::load(app), Some(&out))?;
    }
    Ok(0)
}

pub fn toast_test(app: &App) -> Outcome {
    let body = "Toast plumbing works. Click to open the viewer.";
    let shown = platform::notify(app, "Daily Brief", body, "Test notification");
    Ok(i32::from(!shown))
}

pub fn write_icons(app: &App) -> Outcome {
    fs::create_dir_all(&app.home)?;
    fs::write(app.icon_png(), icon::png(64))?;
    fs::write(app.icon_ico(), icon::ico())?;
    say!("Wrote {}\nWrote {}", app.icon_png().display(), app.icon_ico().display());
    Ok(0)
}

// ---- setup ----

#[derive(Default)]
pub struct Setup<'a> {
    pub city: &'a str,
    pub postcode: &'a str,
    pub country: &'a str,
    pub pick: Option<i64>,
    /// Settings for `units`, by name.
    pub units: [(&'static str, Option<&'a str>); 3],
}

/// Resolve a place to coordinates and store it.
pub fn setup(app: &App, args: &Setup) -> Outcome {
    config::require_readable(app)?;
    let mut cfg = config::load(app);
    let mut loc = config::object(&cfg, "location");

    let chosen: Place;
    if !args.postcode.is_empty() {
        chosen = match location::postcode_lookup(args.postcode) {
            Ok(place) => place,
            Err(e) => {
                say!("Could not resolve postcode {}: {e}", quoted(args.postcode));
                return Ok(1);
            }
        };
        loc.insert("postcode".into(), json!(chosen.postcode));
        loc.insert("city".into(), json!(""));
        loc.insert("country".into(), json!("GB"));
    } else if args.city.is_empty() {
        say!("Give a city, or --postcode for a UK postcode.");
        return Ok(1);
    } else {
        let mut found = match location::geocode(args.city, args.country) {
            Ok(found) => found,
            Err(e) => {
                say!("Could not resolve {}: {e}", quoted(args.city));
                say!("Try a fuller name (e.g. 'Newcastle upon Tyne') or add --country GB.");
                return Ok(1);
            }
        };
        let pick = args.pick.unwrap_or(0);
        let Some(at) = usize::try_from(pick).ok().filter(|n| *n < found.len()) else {
            say!("--pick must be 0..{}", found.len() - 1);
            return Ok(1);
        };
        if found.len() > 1 {
            say!("{} places matched {}:", found.len(), quoted(args.city));
            for (n, place) in found.iter().enumerate() {
                let mark = if n == at { "->" } else { "  " };
                let pop = thousands(place.population);
                say!(" {mark} [{n}] {}  (pop {pop})", place.label);
            }
            say!("\nRe-run with --pick N to choose a different one, or --country GB to filter.\n");
        }
        chosen = found.swap_remove(at);
        loc.insert("city".into(), json!(args.city));
        loc.insert("postcode".into(), json!(""));
        loc.insert("country".into(), json!(args.country));
    }

    let was_abroad = location::abroad(config::text(&loc, "label"));
    location::store(&mut loc, &chosen);
    cfg.insert("location".into(), Value::Object(loc));

    let division = location::uk_division(&chosen);
    cfg.insert("bank_holiday_division".into(), json!(division));
    let mut sections = config::sections(&cfg);
    if division.is_empty() {
        say!("Non-UK location: UK bank holidays will not be shown.");
    } else if was_abroad && !sections.iter().any(|s| s == "bankholiday") {
        // Older versions removed the section for a place abroad.
        sections.push("bankholiday".into());
        cfg.insert("sections".into(), json!(sections));
    }
    let mut units = config::object(&cfg, "units");
    for (key, value) in args.units {
        units.extend(value.map(|v| (key.to_owned(), json!(v))));
    }
    let shown = ["temperature", "wind", "clock"].map(|k| config::text(&units, k).to_owned());
    cfg.insert("units".into(), Value::Object(units));

    config::save(app, &cfg)?;
    let Place { label, latitude, longitude, .. } = &chosen;
    say!("Location  : {label} ({latitude:?}, {longitude:?})");
    say!("Holidays  : {}", if division.is_empty() { "off" } else { division });
    say!("Units     : {}", shown.join(", "));
    say!("\nSaved to {}. Generate a brief now:\n  {PREVIEW_HINT}", app.config_path().display());
    Ok(0)
}

/// `1234567` as `1,234,567`, or "unknown" for none.
fn thousands(n: i64) -> String {
    if n <= 0 {
        return "unknown".into();
    }
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// ---- sources ----

#[derive(Default)]
pub struct FeedArgs<'a> {
    pub name: &'a str,
    pub url: Option<&'a str>,
    pub section: Option<&'a str>,
    pub max_items: Option<i64>,
    pub max_age: Option<i64>,
    pub force: bool,
}

/// List, test, add, edit, enable, disable or remove feeds.
pub fn sources(app: &App, action: &str, mut args: FeedArgs) -> Outcome {
    // `sources test https://…` reads naturally, so an address in the name's
    // place is taken as the address.
    if args.url.is_none() && ["http://", "https://"].iter().any(|s| args.name.starts_with(s)) {
        args.url = Some(std::mem::take(&mut args.name));
    }
    let mut cfg = config::load(app);
    let mut feeds = sources::configured_feeds(&cfg);
    match action {
        "list" => return Ok(list_feeds(&cfg, &feeds)),
        "test" => return Ok(test_feeds(feeds, &args)),
        _ => {}
    }

    config::require_readable(app)?;
    let name = args.name;
    let at = feeds.iter().position(|f| f.name.to_lowercase() == name.to_lowercase());
    if action == "add" {
        if at.is_some() && !args.force {
            say!("A feed named {} already exists. Use `sources edit`, or --force.", quoted(name));
            return Ok(1);
        }
        let entry = Feed::from_json(&json!({
            "name": name,
            "url": args.url,
            "section": args.section,
            "max_items": args.max_items,
            "max_age_hours": args.max_age,
        }));
        let Some(entry) = entry else {
            say!("Need both a name and a url.");
            return Ok(1);
        };
        if !check_new_feed(&entry, args.force) {
            return Ok(1);
        }
        match at {
            Some(i) => feeds[i] = entry,
            None => feeds.push(entry),
        }
    } else {
        let Some(i) = at else {
            say!("No feed named {}. Try `sources list`.", quoted(name));
            return Ok(1);
        };
        match action {
            "edit" => {
                let mut entry = feeds[i].to_json();
                let changes = [
                    ("url", args.url.map(Value::from)),
                    ("section", args.section.map(Value::from)),
                    ("max_items", args.max_items.map(Value::from)),
                    ("max_age_hours", args.max_age.map(Value::from)),
                ];
                for (key, value) in changes {
                    if let Some(value) = value {
                        entry[key] = value;
                    }
                }
                let Some(entry) = Feed::from_json(&entry) else {
                    say!("Need both a name and a url.");
                    return Ok(1);
                };
                feeds[i] = entry;
                say!("Updated {name}.");
            }
            "remove" => {
                let gone = feeds.remove(i);
                say!("Removed {} ({}).", gone.name, gone.url);
            }
            _ => {
                feeds[i].enabled = action == "enable";
                say!("{name} {action}d.");
            }
        }
    }
    save_feeds(app, &mut cfg, &feeds)?;
    Ok(0)
}

/// Store the feeds, and keep `sections` in step: a section only renders when it
/// is listed there, which should not be a second thing to remember.
fn save_feeds(app: &App, cfg: &mut Config, feeds: &[Feed]) -> Result<(), config::ConfigError> {
    cfg.insert("feeds".into(), feeds.iter().map(Feed::to_json).collect());
    // Older keys, now part of `feeds`.
    cfg.shift_remove("news_feeds");
    cfg.shift_remove("news_per_source");

    let mut sections = config::sections(cfg);
    let live: Vec<String> = feed_sections(cfg).into_iter().map(|(name, _)| name).collect();
    for s in &live {
        if !sections.contains(s) {
            sections.push(s.clone());
            say!("Enabled the '{s}' section.");
        }
    }
    sections.retain(|s| {
        let dead = !live.contains(s) && feeds.iter().any(|f| f.section == *s);
        if dead {
            say!("Disabled the '{s}' section (no enabled feeds left in it).");
        }
        !dead
    });
    cfg.insert("sections".into(), json!(sections));
    config::save(app, cfg)?;
    say!("\nSaved. {} feed(s) configured. Preview with:\n  {PREVIEW_HINT}", feeds.len());
    Ok(())
}

fn or_none(names: Vec<String>) -> String {
    if names.is_empty() { "none".into() } else { names.join(", ") }
}

fn list_feeds(cfg: &Config, feeds: &[Feed]) -> i32 {
    if feeds.is_empty() {
        say!("No feeds configured.");
        return 0;
    }
    let width = feeds.iter().map(|f| f.name.chars().count()).max().unwrap_or(0);
    say!("   {:width$}  {:<10} {:>3} {:>7}  URL", "NAME", "SECTION", "MAX", "MAXAGE");
    for f in feeds {
        let mark = if f.enabled { "  " } else { "off" };
        let age = format!("{}h", f.max_age_hours);
        say!("{mark} {:width$}  {:<10} {:>3} {age:>7}  {}", f.name, f.section, f.max_items, f.url);
    }
    let on = config::sections(cfg);
    let builtins = ["weather", "tech", "paper", "featured", "onthisday", "bankholiday"];
    let builtins = builtins.map(String::from).into_iter().filter(|s| on.contains(s)).collect();
    say!("\nBuilt-in sections on: {}", or_none(builtins));
    let live = feed_sections(cfg).into_iter().map(|(name, _)| name).collect();
    say!("Enabled feed sections: {}", or_none(live));
    0
}

fn print_titles(items: &[crate::feed::Item]) {
    for it in &items[..items.len().min(3)] {
        say!("         - {}", clip(&it.title, 88));
    }
}

fn test_feeds(mut feeds: Vec<Feed>, args: &FeedArgs) -> i32 {
    if let Some(url) = args.url.filter(|u| !u.is_empty()) {
        let (items, age) = (sources::DEFAULT_MAX_ITEMS, sources::DEFAULT_MAX_AGE);
        feeds = vec![Feed::new("(url)", url, "news", items, age)];
    } else if !args.name.is_empty() {
        feeds.retain(|f| f.name.to_lowercase() == args.name.to_lowercase());
    }
    if feeds.is_empty() {
        say!("No feed named {}. Try `sources list`.", quoted(args.name));
        return 1;
    }
    let mut code = 0;
    for f in feeds {
        match sources::probe_feed(&f.url, &f.name) {
            Ok(probe) => {
                let old = probe.newest_age_hours;
                let age = old.map_or("unknown age".into(), |h| format!("newest {h:.1}h old"));
                let stale = old.is_some_and(|h| h > f.max_age_hours as f64);
                let warn = if stale { "  <-- STALE" } else { "" };
                let (n, ms) = (probe.items.len(), probe.elapsed_ms);
                say!("  OK   {}: {n} items, {age}, {ms}ms{warn}", f.name);
                if let Some(to) = &probe.redirected_to {
                    say!("       redirected to {to}");
                }
                print_titles(&probe.items);
            }
            Err(e) => {
                say!("  FAIL {}: {e}", f.name);
                code = 1;
            }
        }
    }
    code
}

/// Fetch and parse a feed before it is saved. A dead one often still answers 200.
fn check_new_feed(feed: &Feed, force: bool) -> bool {
    say!("Checking {} ...", feed.url);
    match sources::probe_feed(&feed.url, &feed.name) {
        Ok(probe) => {
            let age = probe.newest_age_hours.map(|h| format!(", newest {h:.1}h old"));
            say!("  OK   {} items{}", probe.items.len(), age.unwrap_or_default());
            print_titles(&probe.items);
            if let Some(to) = &probe.redirected_to {
                say!("  NOTE redirected to {to} — saving the original");
            }
            true
        }
        Err(e) => {
            say!("  FAIL {e}");
            if force {
                say!("  --force given: adding despite the failure.");
            } else {
                say!("\nNot saved. Re-run with --force to add it anyway.");
            }
            force
        }
    }
}

// ---- check and status ----

pub fn check(app: &App) -> Outcome {
    let mut cfg = config::load(app);
    say!("Checking connectivity and every configured source...\n");
    let (secs, notices) = collect(app, &mut cfg, today());
    for note in notices {
        say!("  !! {note}");
    }
    let width = secs.keys().map(String::len).max().unwrap_or(10);
    for (key, s) in &secs {
        let flag = match s.status {
            Status::Ok => "OK   ",
            Status::Empty => "EMPTY",
            Status::Failed => "FAIL ",
        };
        let n = match s.items().len() {
            0 => String::new(),
            n => n.to_string(),
        };
        say!("  {flag} {key:<width$}  {:>5}ms  {n:>3}  {}", s.elapsed_ms, clip(&s.reason, 60));
    }
    let bad = secs.values().filter(|s| s.status == Status::Failed).count();
    say!("\n{}/{} sources usable.", secs.len() - bad, secs.len());
    Ok(i32::from(bad > 0))
}

pub fn status(app: &App) -> Outcome {
    let cfg = config::load(app);
    let state = config::read_state(app);
    let engine = engine(&cfg);
    let mut effective = engine.as_str();
    let mut credential = "not needed (local engine needs none)".to_owned();
    if engine != "local" {
        let have = claude::credential(app, &cfg);
        if engine == "auto" {
            effective = if have.is_some() { "claude" } else { "local" };
        }
        credential = have.map_or("none".into(), |c| c.how);
    }

    let or = |value: &str, other: &str| {
        if value.is_empty() { other.to_owned() } else { value.to_owned() }
    };
    let show = |cfg: &Config, key: &str| cfg.get(key).map(plain).unwrap_or_default();
    let loc = config::object(&cfg, "location");
    let coords = if location::has_coords(&loc) {
        format!("{}, {}", show(&loc, "latitude"), show(&loc, "longitude"))
    } else {
        "unresolved".into()
    };
    let changed =
        if location::is_stale(&loc) { "   (CHANGED — re-resolves next run)" } else { "" };
    let place = or(&show(&loc, "postcode"), &or(&show(&loc, "city"), "fixed coordinates"));
    let label = or(&show(&loc, "label"), "NOT SET -- run `dailybrief setup <city>`");
    let u = Units::from_config(&cfg);

    say!("Program dir : {}", app.home.display());
    match engine.as_str() {
        "auto" => say!("engine      : auto -> {effective}"),
        _ => say!("engine      : {engine}"),
    }
    say!("credential  : {credential}");
    say!("location    : {label}");
    say!("  from      : {place} -> {coords}{changed}");
    say!("units       : {}, {}, {}, {}", u.temperature, u.wind, u.precipitation, u.clock);
    say!("holidays    : {}", or(&show(&cfg, "bank_holiday_division"), "off"));
    say!("sections    : {}", config::sections(&cfg).join(", "));
    if effective == "claude" {
        say!("model       : {}", show(&cfg, "model"));
        say!("prompt      : {}", app.home.join(config::text(&cfg, "prompt_file")).display());
    }
    let browser = find_browser(&cfg).map(|b| b.display().to_string());
    say!("browser     : {}", browser.as_deref().unwrap_or("system default"));
    let (when, how) = (show(&state, "last_run"), show(&state, "last_status"));
    say!("last run    : {} ({})", or(&when, "never"), or(&how, "-"));
    let error = show(&state, "last_error");
    if !error.is_empty() {
        say!("last error  : {error}");
    }
    let briefs = dated(app, Some("html"));
    let newest = briefs.last().map(|(day, _)| format!(" (newest {day})")).unwrap_or_default();
    say!("briefs kept : {}{newest}", briefs.len());
    Ok(0)
}
