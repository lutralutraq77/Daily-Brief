//! Turning collected sections into the brief, as Markdown and as the page.
//!
//! Terse on purpose: one screen, in a fixed order, so the eye learns where to
//! look. A section that failed says so; it must never look like a quiet one.

use chrono::NaiveDate;

use crate::config::{self, Config};
use crate::dates::{local_day, local_hhmm, long_day, now_hhmm, short_day};
use crate::feed::Item;
use crate::page;
use crate::platform::App;
use crate::sources::{Data, Section, Sections, Status, Units, feed_sections, fmt, tech_items};
use crate::text::{clip, esc};
use crate::url;

/// The heading over a feed section.
fn section_title(cfg: &Config, section: &str) -> String {
    let custom = config::object(cfg, "section_titles");
    if let Some(title) = custom.get(section) {
        return config::plain(title);
    }
    match section {
        "news" => "Headlines".into(),
        "audio" => "Audio & DSP".into(),
        "film" => "Film & series".into(),
        other => {
            let mut out = String::new();
            for c in other.replace('-', " ").chars() {
                match out.chars().next_back().is_some_and(char::is_alphabetic) {
                    true => out.extend(c.to_lowercase()),
                    false => out.extend(c.to_uppercase()),
                }
            }
            out
        }
    }
}

/// Accent colours. Two sections may share one, but not two that sit together.
fn section_dot(section: &str) -> &'static str {
    match section {
        "climate" | "audio" => "teal",
        "nature" | "sport" => "orange",
        "film" | "local" => "pink",
        "tech" => "indigo",
        _ => "tint",
    }
}

fn day_phrase(days: i64) -> String {
    match days {
        0 => "today".into(),
        1 => "tomorrow".into(),
        n => format!("in {n} days"),
    }
}

/// When a story came out: the time, or the day once it is over a week old, so
/// that a source on its holidays cannot pass for this morning's.
fn story_time(it: &Item, today: NaiveDate) -> String {
    let Some(when) = it.when else { return String::new() };
    let day = local_day(when);
    if (today - day).num_days() > 7 { short_day(day) } else { local_hhmm(when) }
}

/// How many sources worked, of how many, and what was wrong with the rest.
fn tally(secs: &Sections) -> (usize, usize, Vec<(&str, &str)>) {
    let broken: Vec<_> = secs
        .iter()
        .filter(|(_, s)| s.status == Status::Failed)
        .map(|(k, s)| (k.as_str(), clip(&s.reason, 40)))
        .collect();
    (secs.len() - broken.len(), secs.len(), broken)
}

fn top_tech<'a>(cfg: &Config, sec: &'a Section) -> &'a [Item] {
    let items = sec.items();
    &items[..items.len().min(tech_items(cfg))]
}

// ---- Markdown ----

/// `]` and `)` in a headline would end the link early.
fn md_link(text: &str, url: &str) -> String {
    let text = text.replace('[', "(").replace(']', ")");
    if url.is_empty() {
        return text;
    }
    format!("[{text}]({})", url.replace('(', "%28").replace(')', "%29"))
}

/// One line for the notification and the top of the page.
fn tldr(cfg: &Config, secs: &Sections) -> String {
    let mut bits = Vec::new();
    if let Some(Data::Weather(w)) = secs.get("weather").map(|s| &s.data) {
        let (high, low) = (fmt(w.high, "°", 0), fmt(w.low, w.units.degree, 0));
        bits.push(format!("{}, {high}/{low}", w.condition));
        if w.precip_prob.is_some_and(|p| p >= 30.0) {
            bits.push(format!("rain {}", fmt(w.precip_prob, "%", 0)));
        }
    }
    let news: usize =
        secs.iter().filter(|(k, _)| k.starts_with("feed:")).map(|(_, s)| s.items().len()).sum();
    let reads = news + secs.get("tech").map_or(0, |s| top_tech(cfg, s).len());
    if reads > 0 {
        bits.push(format!("{reads} things to read"));
    }
    if bits.is_empty() {
        return "Data sources were unavailable this morning.".into();
    }
    clip(&bits.join(", "), 110).to_owned()
}

pub fn markdown(cfg: &Config, today: NaiveDate, secs: &Sections, notices: &[String]) -> String {
    let mut out = vec![format!("TLDR: {}", tldr(cfg, secs)), String::new()];
    if !notices.is_empty() {
        out.extend(notices.iter().map(|n| format!("> **{n}**")));
        out.push(String::new());
    }

    out.push("## Today".into());
    match secs.get("weather") {
        None => {}
        Some(Section { data: Data::Weather(w), .. }) => {
            let u = &w.units;
            let (high, low) = (fmt(w.high, u.degree, 0), fmt(w.low, u.degree, 0));
            let mut line = format!("{}, **{high} / {low}**", w.condition);
            if w.precip_prob.is_some() {
                line += &format!(", rain {}", fmt(w.precip_prob, "%", 0));
            }
            if w.precip.is_some_and(|p| p != 0.0) {
                line += &format!(" ({})", fmt(w.precip, u.precipitation_symbol, 1));
            }
            if w.wind.is_some() {
                line += &format!(", wind {}", fmt(w.wind, u.wind_symbol, 0));
            }
            out.push(line);
            // The day's code is its worst condition, so it can say "Overcast"
            // while the sky is clear. Without both it reads as wrong.
            let mut now = Vec::new();
            if w.now_temp.is_some() {
                let sky = if !w.now_condition.is_empty() && w.now_condition != w.condition {
                    format!(" ({})", w.now_condition)
                } else {
                    String::new()
                };
                now.push(format!("Now **{}**{sky}", fmt(w.now_temp, u.degree, 0)));
            }
            if let (Some(rise), Some(set)) = (&w.sunrise, &w.sunset) {
                now.push(format!("sun {rise}–{set}"));
            }
            if !now.is_empty() {
                out.push(now.join(" · ") + ".");
            }
        }
        Some(s) => out.push(format!("*Weather unavailable — {}*", s.reason)),
    }
    match secs.get("bankholiday") {
        Some(Section { data: Data::Holiday { date, title, days }, .. }) => {
            let (when, day) = (day_phrase(*days), short_day(*date));
            out.push(format!("**{title}** bank holiday {when} ({day})."));
        }
        Some(s) if s.status == Status::Failed => {
            out.push(format!("*Bank holidays unavailable — {}*", s.reason));
        }
        _ => {}
    }
    out.push(String::new());

    for (section, _) in feed_sections(cfg) {
        let Some(sec) = secs.get(&format!("feed:{section}")) else { continue };
        out.push(format!("## {}", section_title(cfg, &section)));
        if sec.usable() {
            for it in sec.items() {
                let mut source = format!("**{}** {}", it.source, story_time(it, today));
                source.truncate(source.trim_end().len());
                out.push(format!("- {source} — {}", md_link(&it.title, &it.link)));
            }
            if !sec.reason.is_empty() {
                out.push(format!("- *partial: {}*", sec.reason));
            }
        } else {
            out.push(format!("*Unavailable — {}*", sec.reason));
        }
        out.push(String::new());
    }

    if let Some(sec) = secs.get("tech") {
        out.push("## Tech".into());
        match sec.status {
            Status::Ok => out.extend(
                top_tech(cfg, sec)
                    .iter()
                    .map(|it| format!("- **{}** — {}", it.source, md_link(&it.title, &it.link))),
            ),
            Status::Empty => {
                out.push(format!("*Nothing above the score threshold ({}).*", sec.reason));
            }
            Status::Failed => out.push(format!("*Tech unavailable — {}*", sec.reason)),
        }
        out.push(String::new());
    }

    if let Some(sec) = secs.get("onthisday") {
        out.push("## On this day".into());
        out.push(match &sec.data {
            Data::OnThisDay { year, text } => format!("**{year}** — {text}"),
            _ => format!("*Unavailable — {}*", sec.reason),
        });
        out.push(String::new());
    }

    // This line is what makes a slowly dying source visible.
    let (ok, total, broken) = tally(secs);
    out.push("---".into());
    out.push(if broken.is_empty() {
        format!("Sources {ok}/{total} OK")
    } else {
        let broken: Vec<_> = broken.iter().map(|(k, why)| format!("{k} ({why})")).collect();
        format!("Sources {ok}/{total} — failed: {}", broken.join(", "))
    });
    out.join("\n").trim().to_owned()
}

// ---- the page ----

/// An inset group: an optional heading with an accent dot, then its parts.
fn group(title: &str, dot: &str, parts: &[&str]) -> String {
    let mut out = String::from("<section>");
    if !title.is_empty() {
        out += "<h2>";
        if !dot.is_empty() {
            out += &format!(r#"<span class="dot dot-{dot}"></span>"#);
        }
        out += &esc(title);
        out += "</h2>";
    }
    out.extend(parts.iter().copied());
    out + "</section>"
}

/// The explanatory line under a card.
fn note(html: &str) -> String {
    format!(r#"<p class="note">{html}</p>"#)
}

/// A section with nothing in it still gets its card, and says why.
fn blank(text: &str) -> String {
    format!(r#"<div class="list"><div class="row empty">{}</div></div>"#, esc(text))
}

fn unavailable(reason: &str) -> String {
    blank(&format!("Unavailable — {reason}"))
}

fn join_present(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    parts.join(" · ")
}

/// A list of stories, each with a line of detail under its title.
fn stories(items: &[Item], detail: impl Fn(&Item) -> String) -> String {
    let mut out = String::from(r#"<div class="list">"#);
    for it in items {
        out += &format!(
            r#"<a class="row story" href="{}" rel="noopener noreferrer"><span class="body"><span class="t">{}</span>"#,
            esc(&it.link),
            esc(&it.title)
        );
        let detail = detail(it);
        if !detail.is_empty() {
            out += &format!(r#"<span class="m">{}</span>"#, esc(&detail));
        }
        out += r#"</span><span class="chev">›</span></a>"#;
    }
    out + "</div>"
}

fn card_top(kicker: &str, link: &str, title: &str) -> String {
    format!(
        r#"<div class="card"><p class="kicker">{}</p><a class="card-title" href="{}" rel="noopener noreferrer">{}</a>"#,
        esc(kicker),
        esc(link),
        esc(title)
    )
}

pub fn html(
    app: &App,
    cfg: &Config,
    today: NaiveDate,
    secs: &Sections,
    notices: &[String],
    elapsed_s: f64,
    tldr: &str,
) -> String {
    let mut body: Vec<String> = Vec::new();
    if !tldr.is_empty() {
        body.push(group("", "", &[&format!(r#"<p class="lede">{}</p>"#, esc(tldr))]));
    }
    for text in notices {
        let text = esc(text);
        let html =
            format!(r#"<div class="notice"><span class="dot"></span><span>{text}</span></div>"#);
        body.push(group("", "", &[&html]));
    }

    let holiday = match secs.get("bankholiday").map(|s| &s.data) {
        Some(Data::Holiday { date, title, days }) => note(&format!(
            "<strong>{}</strong> bank holiday {} ({}).",
            esc(title),
            day_phrase(*days),
            short_day(*date)
        )),
        _ => String::new(),
    };
    match secs.get("weather") {
        Some(Section { data: Data::Weather(w), .. }) => {
            body.push(group("", "", &[&weather_card(w), &holiday]));
        }
        Some(s) => body.push(group("Weather", "", &[&unavailable(&s.reason), &holiday])),
        None if !holiday.is_empty() => body.push(group("", "", &[&holiday])),
        None => {}
    }

    for (section, _) in feed_sections(cfg) {
        let Some(sec) = secs.get(&format!("feed:{section}")) else { continue };
        let (main, partial) = if sec.usable() {
            let list =
                stories(sec.items(), |it| join_present(&[&it.source, &story_time(it, today)]));
            let partial = match sec.reason.as_str() {
                "" => String::new(),
                why => note(&format!("partial: {}", esc(why))),
            };
            (list, partial)
        } else {
            (unavailable(&sec.reason), String::new())
        };
        body.push(group(&section_title(cfg, &section), section_dot(&section), &[&main, &partial]));
    }

    if let Some(sec) = secs.get("tech") {
        let main = match sec.status {
            Status::Ok => stories(top_tech(cfg, sec), |it| {
                let points = it.source.replace("HN ", "");
                join_present(&[&url::host(&it.link), &format!("{} points", points.trim())])
            }),
            Status::Empty => blank(&format!("Nothing above the score threshold ({}).", sec.reason)),
            Status::Failed => unavailable(&sec.reason),
        };
        body.push(group("Tech", section_dot("tech"), &[&main]));
    }

    if let Some(sec) = secs.get("paper") {
        let main = match (&sec.data, sec.status) {
            (Data::Paper(p), _) => {
                let mut authors = p.authors[..p.authors.len().min(3)].join(", ");
                if p.authors.len() > 3 {
                    authors += " et al.";
                }
                let mut byline = esc(&authors);
                if let Some(when) = p.published {
                    byline += &format!(" · submitted {}", short_day(local_day(when)));
                }
                // A cached paper is worth reading, but must not pass for today's.
                let mut kicker =
                    format!("arXiv {} · {} · ~{} min abstract", p.id, p.category, p.read_minutes);
                if !sec.stale.is_empty() {
                    kicker += &format!(" · {}", sec.stale);
                }
                format!(
                    r#"{}<p class="card-body">Abstract — {}</p><div class="actions"><a class="pill" href="{}" rel="noopener noreferrer">Read</a><span class="byline">{byline}</span></div></div>"#,
                    card_top(&kicker, &p.link, &p.title),
                    esc(&p.r#abstract),
                    esc(&p.link)
                )
            }
            (_, Status::Empty) => blank(&sec.reason),
            _ => unavailable(&sec.reason),
        };
        body.push(group("Paper of the day", "", &[&main]));
    }

    if let Some(sec) = secs.get("featured") {
        let main = match &sec.data {
            Data::Featured(f) => {
                let when = f.when.map(|w| short_day(local_day(w))).unwrap_or_default();
                let read = f.read_minutes.map(|m| format!("~{m} min")).unwrap_or_default();
                let mut html =
                    card_top(&join_present(&[&f.source, &when, &read]), &f.link, &f.title);
                if !f.summary.is_empty() {
                    html += &format!(r#"<p class="card-body">{}</p>"#, esc(&f.summary));
                }
                html + "</div>"
            }
            _ => unavailable(&sec.reason),
        };
        body.push(group("News of the day", "", &[&main]));
    }

    if let Some(sec) = secs.get("onthisday") {
        let main = match &sec.data {
            Data::OnThisDay { year, text } => format!(
                r#"<div class="otd"><p><span class="yr">{}</span> — {}</p></div>"#,
                esc(year),
                esc(text)
            ),
            _ => unavailable(&sec.reason),
        };
        body.push(group("On this day", "", &[&main]));
    }

    let (ok, total, broken) = tally(secs);
    let mut status = format!("{ok} of {total} sources OK");
    if !broken.is_empty() {
        let broken: Vec<_> =
            broken.iter().map(|(k, why)| format!("{} ({why})", k.replace("feed:", ""))).collect();
        status += &format!(" — failed: {}", broken.join(", "));
    }
    if elapsed_s > 0.0 {
        status += &format!(" · built in {elapsed_s:.1}s");
    }
    status += " · no credentials";
    let bad = if broken.is_empty() { "" } else { " bad" };
    let status = format!(r#"<p class="status{bad}">{}</p>"#, esc(&status));
    body.push(group("", "", &[&status]));

    let loc = config::object(cfg, "location");
    let place = match config::text(&loc, "label").split(',').next() {
        Some(p) if !p.is_empty() => p,
        _ => "Location not set",
    };
    let subtitle = format!("<p>{} · {}</p>", esc(place), now_hhmm());
    page::render(app, &long_day(today), &subtitle, &body.join("\n"))
}

fn weather_card(w: &crate::sources::Weather) -> String {
    let u: &Units = &w.units;
    let now = fmt(w.now_temp.or(w.high), "", 0);
    let mut summary = format!("H:{} L:{}", fmt(w.high, "°", 0), fmt(w.low, "°", 0));
    if !w.now_condition.is_empty() && w.now_condition != w.condition {
        summary += &format!("<br>Currently {}", w.now_condition.to_lowercase());
    }
    let cell = |name: &str, value: &str| {
        format!(
            r#"<div class="wx-stat"><span class="k">{name}</span><span class="v">{value}</span></div>"#
        )
    };
    let mut cells = cell("Rain", &fmt(w.precip_prob, "%", 0));
    cells += &cell("Wind", &fmt(w.wind, u.wind_symbol, 0));
    // Only the pair may wrap: on a narrow phone a 12-hour time would otherwise
    // be split in its middle.
    if let (Some(rise), Some(set)) = (&w.sunrise, &w.sunset) {
        let (rise, set) = (esc(rise), esc(set));
        let sun = format!(r#"<span class="nb">{rise}</span>–<wbr><span class="nb">{set}</span>"#);
        cells += &cell("Sun", &sun);
    }
    format!(
        r#"<div class="card wx"><div class="wx-top"><div><p class="wx-cond">{}</p><div class="wx-now"><span class="n">{now}</span><span class="u">{}</span></div></div><p class="wx-hl">{summary}</p></div><div class="wx-stats">{cells}</div></div>"#,
        w.condition, u.degree
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_story_over_a_week_old_shows_its_day() {
        let story = |when: &str| Item { when: when.parse().ok(), ..Item::default() };
        let today: NaiveDate = "2026-12-29".parse().unwrap();
        assert_eq!(story_time(&story("2026-12-18T12:10:52Z"), today), "Fri 18 Dec");
        assert!(story_time(&story("2026-12-23T12:10:52Z"), today).contains(':'));
        assert_eq!(story_time(&Item::default(), today), "");
    }
}
