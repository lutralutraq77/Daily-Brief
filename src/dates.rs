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

/// ISO 8601 in every form Python's `datetime.fromisoformat` reads: extended or
/// basic, by date or by week, with an optional time and offset.
fn parse_iso(s: &str) -> Option<(NaiveDateTime, TimeDelta)> {
    if s.chars().count() < 7 {
        return None;
    }
    let split = iso_date_len(s.as_bytes())?;
    let date = iso_date(s.as_bytes().get(..split)?)?;
    let midnight = date.and_time(NaiveTime::MIN);
    let mut rest = s.get(split..)?.chars();
    if rest.as_str().is_empty() {
        return Some((midnight, TimeDelta::zero()));
    }
    rest.next(); // any single character may separate them
    let rest = rest.as_str().as_bytes();
    let zone_at = rest.iter().position(|c| matches!(c, b'+' | b'-'));
    let ([h, m, sec, micros], clean) = iso_clock(&rest[..zone_at.unwrap_or(rest.len())])?;
    let time = NaiveTime::from_hms_micro_opt(h, m, sec, micros)?;
    let Some(zone_at) = zone_at else {
        return clean.then(|| (date.and_time(time), TimeDelta::zero()));
    };
    let ([h, m, sec, micros], true) = iso_clock(&rest[zone_at + 1..])? else { return None };
    let secs = h * 3600 + m * 60 + sec;
    // Python takes any offset under a second as none.
    let micros = if secs == 0 { 0 } else { micros };
    let offset = TimeDelta::seconds(secs.into()) + TimeDelta::microseconds(micros.into());
    let offset = if rest[zone_at] == b'-' { -offset } else { offset };
    (offset.abs() < TimeDelta::days(1)).then(|| (date.and_time(time), offset))
}

/// `n` digits starting at `at`.
fn digits(b: &[u8], at: usize, n: usize) -> Option<u32> {
    let mut run = b.get(at..at + n)?.iter();
    run.try_fold(0, |v, c| c.is_ascii_digit().then(|| v * 10 + u32::from(c - b'0')))
}

/// Where the date stops. A week date may or may not name its day, so what follows
/// decides.
fn iso_date_len(b: &[u8]) -> Option<usize> {
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    Some(match (b[4], b[5]) {
        _ if b.len() == 7 => 7,
        (b'-', b'W') => match b.get(8) {
            Some(b'-') if b.len() == 9 => return None,
            Some(b'-') if !digit(10) => 10,
            _ => 8,
        },
        (b'-', _) => 10,
        (b'W', _) => match (7..).find(|i| !digit(*i))? {
            end if end < 9 => end,
            end => 7 + end % 2,
        },
        _ => 8,
    })
}

fn iso_date(b: &[u8]) -> Option<NaiveDate> {
    let year = digits(b, 0, 4)? as i32;
    let dash = usize::from(b[4] == b'-');
    let at = 4 + dash;
    let dash_at = |i: usize| dash == 0 || b.get(i) == Some(&b'-');
    let date = if b.get(at) == Some(&b'W') {
        let week = digits(b, at + 1, 2)?;
        let day = match b.len() > at + 3 {
            true if !dash_at(at + 3) => return None,
            true => digits(b, at + 3 + dash, 1)?,
            false => 1,
        };
        let day = chrono::Weekday::try_from(day.checked_sub(1)? as u8).ok()?;
        NaiveDate::from_isoywd_opt(year, week, day)?
    } else {
        let month = digits(b, at, 2)?;
        if !dash_at(at + 2) {
            return None;
        }
        NaiveDate::from_ymd_opt(year, month, digits(b, at + 2 + dash, 2)?)?
    };
    (year > 0 && date.year() <= 9999).then_some(date)
}

/// `HH[:MM[:SS]]` or `HH[MM[SS]]`, with an optional fraction of a second, to hours,
/// minutes, seconds and microseconds, and whether nothing else followed.
fn iso_clock(b: &[u8]) -> Option<([u32; 4], bool)> {
    let mut out = [0; 4];
    let mut at = 0;
    let mut colons = false;
    for i in 0..3 {
        out[i] = digits(b, at, 2)?;
        at += 2;
        let Some(&c) = b.get(at) else { return Some((out, true)) };
        if i == 0 {
            colons = c == b':';
        }
        if at + 1 == b.len() {
            return Some((out, false));
        }
        match c {
            b':' if colons && i < 2 => at += 1,
            b'.' | b',' => {
                at += 1;
                break;
            }
            _ if colons => return None,
            _ => {}
        }
    }
    let n = (b.len() - at).min(6);
    out[3] = digits(b, at, n)? * 10u32.pow(6 - n as u32);
    Some((out, b[at + n..].iter().all(u8::is_ascii_digit)))
}
