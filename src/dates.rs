//! Dates as feeds write them, and as the brief prints them.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Utc};

pub type When = DateTime<Utc>;

const DAYS: [&str; 7] =
    ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// `Monday 28 December`
pub fn long_day(d: NaiveDate) -> String {
    format!("{} {:02} {}", weekday(d), d.day(), MONTHS[d.month0() as usize])
}

/// `Monday, 28 December 2026`
pub fn full_day(d: NaiveDate) -> String {
    format!("{}, {:02} {} {:04}", weekday(d), d.day(), MONTHS[d.month0() as usize], d.year())
}

/// `Mon 28 Dec`
pub fn short_day(d: NaiveDate) -> String {
    format!("{} {:02} {}", &weekday(d)[..3], d.day(), &MONTHS[d.month0() as usize][..3])
}

fn weekday(d: NaiveDate) -> &'static str {
    DAYS[d.weekday().num_days_from_monday() as usize]
}

/// The local date and time of a moment.
///
/// The C library is asked rather than chrono on Unix, because Android keeps its
/// time zones in places that only its own library follows from one release to
/// the next.
#[cfg(unix)]
pub fn local(when: When) -> NaiveDateTime {
    unsafe extern "C" {
        fn tzset();
    }
    // SAFETY: `tm` is plain data that localtime_r fills in, and both pointers are
    // to live locals. tzset notices a phone that has changed zone.
    let offset = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tzset();
        let time = when.timestamp() as libc::time_t;
        if libc::localtime_r(&time, &mut tm).is_null() { 0 } else { tm.tm_gmtoff }
    };
    when.naive_utc() + TimeDelta::seconds(offset as i64)
}

#[cfg(not(unix))]
pub fn local(when: When) -> NaiveDateTime {
    when.with_timezone(&chrono::Local).naive_local()
}

pub fn now() -> NaiveDateTime {
    local(Utc::now())
}

pub fn today() -> NaiveDate {
    now().date()
}

pub fn local_day(when: When) -> NaiveDate {
    local(when).date()
}

pub fn local_hhmm(when: When) -> String {
    local(when).format("%H:%M").to_string()
}

pub fn now_hhmm() -> String {
    now().format("%H:%M").to_string()
}

/// Local time to the second, without an offset: what state.json and the page's
/// generation stamp hold.
pub fn now_stamp() -> String {
    now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn iso(when: When) -> String {
    let base = when.format("%Y-%m-%dT%H:%M:%S");
    match when.timestamp_subsec_micros() {
        0 => format!("{base}+00:00"),
        us => format!("{base}.{us:06}+00:00"),
    }
}

/// RFC 2822 or ISO date to UTC, or `None`. A date without a zone is taken as UTC.
pub fn parse_when(s: &str) -> Option<When> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (naive, offset) = parse_rfc2822(s).or_else(|| parse_iso(&s.replace('Z', "+00:00")))?;
    let utc = naive.checked_sub_signed(offset)?;
    (1..=9999).contains(&utc.year()).then(|| utc.and_utc())
}

/// A lenient RFC 2822 reader: optional day name, either order of day and month,
/// RFC 850 dashes, two-digit years, and named US zones.
fn parse_rfc2822(s: &str) -> Option<(NaiveDateTime, TimeDelta)> {
    let mut parts: Vec<&str> = s.split_whitespace().collect();
    let first = *parts.first()?;
    if first.ends_with(',') || DAYS.iter().any(|d| d[..3].eq_ignore_ascii_case(first)) {
        parts.remove(0);
    } else if let Some(i) = first.rfind(',') {
        parts[0] = &first[i + 1..];
    }
    if parts.len() == 3 {
        let dashed: Vec<&str> = parts[0].split('-').collect();
        if dashed.len() == 3 {
            parts.splice(0..1, dashed);
        }
    }
    if parts.len() == 4 {
        let t = parts[3];
        match t.find('+').or_else(|| t.find('-')) {
            Some(i) if i > 0 => {
                parts[3] = &t[..i];
                parts.push(&t[i..]);
            }
            _ => parts.push(""),
        }
    }
    let [mut dd, mut mm, mut yy, mut tm, mut tz, ..] = parts[..] else { return None };
    if dd.is_empty() || mm.is_empty() || yy.is_empty() {
        return None;
    }
    let month = month_number(mm).or_else(|| {
        (dd, mm) = (mm, dd);
        month_number(mm)
    })?;
    dd = dd.strip_suffix(',').unwrap_or(dd);
    if yy.find(':').is_some_and(|i| i > 0) {
        (yy, tm) = (tm, yy);
    }
    yy = yy.strip_suffix(',').unwrap_or(yy);
    if !yy.starts_with(|c: char| c.is_ascii_digit()) {
        if yy.is_empty() {
            return None;
        }
        (yy, tz) = (tz, yy);
    }
    tm = tm.strip_suffix(',').unwrap_or(tm);
    let mut clock: Vec<&str> = tm.split(':').collect();
    if clock.len() == 1 && tm.contains('.') {
        clock = tm.split('.').collect();
    }
    let (h, m, sec) = match clock[..] {
        [h, m] => (h, m, "0"),
        [h, m, s] => (h, m, s),
        _ => return None,
    };
    let mut year: i32 = yy.parse().ok()?;
    if (0..100).contains(&year) {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let date = NaiveDate::from_ymd_opt(year, month, dd.parse().ok()?)?;
    let time = NaiveTime::from_hms_opt(h.parse().ok()?, m.parse().ok()?, sec.parse().ok()?)?;
    let hhmm = zone_hhmm(tz);
    let secs = hhmm.signum() * (hhmm.abs() / 100 * 3600 + hhmm.abs() % 100 * 60);
    if secs.abs() >= 86_400 || year < 1 {
        return None;
    }
    Some((date.and_time(time), TimeDelta::seconds(secs)))
}

fn month_number(s: &str) -> Option<u32> {
    let hit = |m: &&str| m.eq_ignore_ascii_case(s) || m[..3].eq_ignore_ascii_case(s);
    MONTHS.iter().position(hit).map(|i| i as u32 + 1)
}

/// The zone as a signed HHMM number. Unknown names count as UTC.
fn zone_hhmm(tz: &str) -> i64 {
    match tz.to_ascii_uppercase().as_str() {
        "ADT" => -300,
        "AST" | "EDT" => -400,
        "EST" | "CDT" => -500,
        "CST" | "MDT" => -600,
        "MST" | "PDT" => -700,
        "PST" => -800,
        other => other.parse().unwrap_or(0),
    }
}

/// ISO 8601 in its extended or basic form, with an optional time and offset.
fn parse_iso(s: &str) -> Option<(NaiveDateTime, TimeDelta)> {
    let b = s.as_bytes();
    if !s.is_ascii() || b.len() < 7 {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<u32> {
        let t = s.get(from..to)?;
        t.bytes().all(|c| c.is_ascii_digit()).then(|| t.parse().ok())?
    };
    let year = num(0, 4)? as i32;
    let dash = b[4] == b'-';
    let at = 4 + dash as usize;
    let (date, end) = if b.get(at) == Some(&b'W') {
        let week = num(at + 1, at + 3)?;
        let day_at = at + 3 + dash as usize;
        let has_day = b.get(day_at).is_some_and(u8::is_ascii_digit) && (!dash || b[at + 3] == b'-');
        let day = if has_day { num(day_at, day_at + 1)? } else { 1 };
        let day = chrono::Weekday::try_from(day.checked_sub(1)? as u8).ok()?;
        let end = if has_day { day_at + 1 } else { at + 3 };
        (NaiveDate::from_isoywd_opt(year, week, day)?, end)
    } else {
        let month = num(at, at + 2)?;
        let day_at = at + 2 + dash as usize;
        if dash && b.get(at + 2) != Some(&b'-') {
            return None;
        }
        (NaiveDate::from_ymd_opt(year, month, num(day_at, day_at + 2)?)?, day_at + 2)
    };
    if year < 1 {
        return None;
    }
    if end == b.len() {
        return Some((date.and_time(NaiveTime::MIN), TimeDelta::zero()));
    }
    let rest = s.get(end + 1..)?; // any single character may separate them
    let zone_at = rest.find(['+', '-']);
    let (secs, micros) = iso_clock(&rest[..zone_at.unwrap_or(rest.len())])?;
    let time = NaiveTime::from_num_seconds_from_midnight_opt(secs, micros * 1000)?;
    let offset = match zone_at {
        None => TimeDelta::zero(),
        Some(i) => {
            let (secs, micros) = iso_clock(&rest[i + 1..])?;
            let off = TimeDelta::seconds(secs.into()) + TimeDelta::microseconds(micros.into());
            if rest.as_bytes()[i] == b'-' { -off } else { off }
        }
    };
    Some((date.and_time(time), offset))
}

/// `HH[:MM[:SS[.ffffff]]]` or `HH[MM[SS[.ffffff]]]` to (seconds, microseconds).
fn iso_clock(s: &str) -> Option<(u32, u32)> {
    let (clock, fraction) = match s.find(['.', ',']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let colons = clock.as_bytes().get(2) == Some(&b':');
    let fields: Vec<&str> = if colons {
        clock.split(':').collect()
    } else {
        (0..clock.len()).step_by(2).map(|i| clock.get(i..i + 2)).collect::<Option<_>>()?
    };
    if fields.is_empty() || fields.len() > 3 || (fraction.is_some() && fields.len() != 3) {
        return None;
    }
    let mut hms = [0u32; 3];
    for (slot, field) in hms.iter_mut().zip(&fields) {
        if field.len() != 2 || !field.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        *slot = field.parse().ok()?;
    }
    if hms[0] > 23 || hms[1] > 59 || hms[2] > 59 {
        return None;
    }
    let mut micros = 0;
    if let Some(f) = fraction {
        if f.is_empty() || !f.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        micros = format!("{f:0<6}")[..6].parse().ok()?;
    }
    Some((hms[0] * 3600 + hms[1] * 60 + hms[2], micros))
}
