//! Turning a city or postcode into coordinates and a bank-holiday calendar.

use serde_json::{Value, json};

use crate::config::{self, Config, plain};
use crate::net::fetch_json;
use crate::platform::App;
use crate::text::quoted;
use crate::url::quote;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Place {
    pub latitude: f64,
    pub longitude: f64,
    pub label: String,
    pub country: String,
    pub country_code: String,
    pub population: i64,
    pub postcode: String,
}

/// Four decimal places: about eleven metres.
fn round4(v: &Value) -> Option<f64> {
    format!("{:.4}", v.as_f64()?).parse().ok()
}

fn joined(parts: &[&Value]) -> String {
    let parts: Vec<String> = parts.iter().map(|v| plain(v)).filter(|s| !s.is_empty()).collect();
    parts.join(", ")
}

fn place(r: &Value) -> Option<Place> {
    Some(Place {
        latitude: round4(&r["latitude"])?,
        longitude: round4(&r["longitude"])?,
        label: joined(&[&r["name"], &r["admin1"], &r["country"]]),
        country: plain(&r["country"]),
        country_code: plain(&r["country_code"]),
        population: r["population"].as_i64().unwrap_or(0),
        postcode: String::new(),
    })
}

/// A UK postcode through postcodes.io. Street-level, and it states the country,
/// which picks the right bank-holiday calendar.
pub fn postcode_lookup(postcode: &str) -> Result<Place, String> {
    let pc = quote(&postcode.trim().to_uppercase(), "/");
    let payload = fetch_json(&format!("https://api.postcodes.io/postcodes/{pc}")).map_err(|e| {
        match e.status {
            Some(404) => format!("{} is not a valid UK postcode", quoted(postcode)),
            _ => e.reason,
        }
    })?;
    let r = &payload["result"];
    // The envelope carries its own status, which can disagree with the HTTP one.
    let found = (payload["status"] == 200)
        .then(|| Some((round4(&r["latitude"])?, round4(&r["longitude"])?)));
    let Some((latitude, longitude)) = found.flatten() else {
        return Err(format!("{} not found", quoted(postcode)));
    };
    Ok(Place {
        latitude,
        longitude,
        label: joined(&[&r["admin_district"], &r["country"]]),
        country: plain(&r["country"]),
        country_code: "GB".into(),
        population: 0,
        postcode: r["postcode"].as_str().unwrap_or(postcode).to_owned(),
    })
}

/// A city name to every match, largest first. The best guess is genuinely
/// ambiguous: plain "Newcastle" is in Australia on population alone.
pub fn geocode(city: &str, country_code: &str) -> Result<Vec<Place>, String> {
    let mut url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=10&language=en&format=json",
        quote(city, "/")
    );
    let code = country_code.to_uppercase();
    if !code.is_empty() {
        url += &format!("&countryCode={}", quote(&code, "/"));
    }
    let payload = fetch_json(&url).map_err(|e| e.reason)?;
    // No match is a 200 with no `results` key at all.
    let mut places: Vec<Place> =
        payload["results"].as_array().into_iter().flatten().filter_map(place).collect();
    if places.is_empty() {
        let hint = if code.is_empty() { String::new() } else { format!(" in country {code}") };
        return Err(format!("no place matched {}{hint}", quoted(city)));
    }
    places.sort_by_key(|p| std::cmp::Reverse(p.population));
    Ok(places)
}

/// What stored coordinates were derived from.
pub fn fingerprint(loc: &Config) -> String {
    ["postcode", "city", "country"]
        .map(|k| loc.get(k).map(plain).unwrap_or_default().trim().to_lowercase())
        .join("|")
}

pub fn has_coords(loc: &Config) -> bool {
    ["latitude", "longitude"].iter().all(|k| loc.get(*k).is_some_and(|v| !v.is_null()))
}

/// True when the settings were edited after the coordinates were cached.
pub fn is_stale(loc: &Config) -> bool {
    has_coords(loc)
        && !(config::text(loc, "city").is_empty() && config::text(loc, "postcode").is_empty())
        && config::text(loc, "resolved_from") != fingerprint(loc)
}

pub fn store(loc: &mut Config, place: &Place) {
    loc.insert("latitude".into(), json!(place.latitude));
    loc.insert("longitude".into(), json!(place.longitude));
    loc.insert("label".into(), json!(place.label));
    loc.insert("resolved_from".into(), json!(fingerprint(loc)));
}

/// Re-resolve the location when its settings changed, and return a problem worth
/// telling the user. Explicit coordinates win over a postcode, then a city.
pub fn resolve(app: &App, cfg: &mut Config) -> Option<String> {
    let mut loc = config::object(cfg, "location");
    let postcode = config::text(&loc, "postcode").to_owned();
    let city = config::text(&loc, "city").to_owned();
    let had_coords = has_coords(&loc);

    // Typed in by hand, with nothing to derive them from: trust them.
    if had_coords && postcode.is_empty() && city.is_empty() {
        return None;
    }
    if had_coords && !is_stale(&loc) {
        // Older versions kept the UK holiday calendar for places abroad.
        if abroad(config::text(&loc, "label")) {
            cfg.insert("bank_holiday_division".into(), json!(""));
        }
        return None;
    }
    let (found, source) = if !postcode.is_empty() {
        (postcode_lookup(&postcode), format!("postcode {postcode}"))
    } else if !city.is_empty() {
        let found = geocode(&city, config::text(&loc, "country")).map(|mut c| c.remove(0));
        (found, format!("city {city}"))
    } else {
        return Some("no location set — run `dailybrief setup \"Your City\"`".into());
    };
    let place = match found {
        Ok(place) => place,
        // Keep working with the old coordinates, but say so out loud.
        Err(e) if had_coords => {
            return Some(format!(
                "could not re-resolve {source} ({e}); using previous coordinates"
            ));
        }
        Err(e) => return Some(format!("could not resolve {source}: {e}")),
    };
    store(&mut loc, &place);
    app.log(&format!(
        "location re-resolved from {source} -> {} ({}, {})",
        place.label, place.latitude, place.longitude
    ));
    cfg.insert("bank_holiday_division".into(), json!(uk_division(&place)));
    cfg.insert("location".into(), Value::Object(loc));
    if let Err(e) = config::save(app, cfg) {
        app.log(&format!("WARN: could not cache resolved location ({e})"));
    }
    None
}

const UK: [&str; 5] = ["United Kingdom", "England", "Scotland", "Wales", "Northern Ireland"];

/// The bank-holiday calendar for a place, or "" outside the UK. Names are matched
/// whole: "New South Wales" is not Wales.
pub fn uk_division(place: &Place) -> &'static str {
    if !matches!(place.country_code.as_str(), "" | "GB") {
        return "";
    }
    let in_label = |name: &str| place.label.split(',').any(|p| p.trim() == name);
    let is = |name: &str| place.country == name || in_label(name);
    if is("Northern Ireland") {
        "northern-ireland"
    } else if is("Scotland") {
        "scotland"
    } else if place.country_code == "GB" || UK.iter().any(|n| is(n)) {
        "england-and-wales"
    } else {
        ""
    }
}

/// True for a resolved label ("City, Region, Country") that is not in the UK.
pub fn abroad(label: &str) -> bool {
    !label.is_empty() && !UK.contains(&label.rsplit(',').next().unwrap_or("").trim())
}
