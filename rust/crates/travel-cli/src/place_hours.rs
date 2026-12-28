//! `travel set-place-hours` / `travel list-place-hours` — opening hours, closing weekdays and
//! public-holiday closing of a shop or sight (`place_hours`), one record per place for every
//! plan — and the rules that turn a record plus a date into open / closed / not known.

use crate::cascade::common::{begin_immediate, finish_tx, now_db_datetime};
use crate::catalog_audit::record_catalog_run;
use crate::db;
use chrono::{Datelike, NaiveDate, Weekday};
use travel_db::repo::place_hours::{self, PlaceHours};

const USAGE: &str = "Usage:
  travel set-place-hours \"<place>\" [--hours \"11:00-15:00[,17:00-21:00]\"|unknown] [--closed Wed,Thu|none|unknown]
      [--holidays open|closed|unknown] [--source <url>] [--checked YYYY-MM-DD] [--note \"<text>\"]
  travel set-place-hours \"<place>\" --remove
  travel list-place-hours
  <place> is the name after `map:` in a meal, or an activity's title (either side of ｜).
  A flag left out keeps the stored value. --checked defaults to today when a fact is set.";

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

pub fn weekday(date: &str) -> Option<&'static str> {
    let d = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some(WEEKDAYS[d.weekday().num_days_from_monday() as usize])
}

/// Spacing and case do not separate two places.
pub fn key(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn minutes(hhmm: &str) -> Option<i64> {
    let (h, m) = hhmm.trim().split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    ((0..=29).contains(&h) && (0..60).contains(&m)).then_some(h * 60 + m)
}

/// `11:00-14:00,17:00-01:00` in minutes; a closing time past midnight counts on (25:00).
pub fn ranges(hours: &str) -> Result<Vec<(i64, i64)>, String> {
    hours
        .split(',')
        .map(|r| {
            let (open, close) = r
                .split_once('-')
                .and_then(|(a, b)| Some((minutes(a)?, minutes(b)?)))
                .ok_or_else(|| format!("--hours must be like 11:00-15:00,17:00-21:00 (got {r})"))?;
            Ok((open, if close <= open { close + 24 * 60 } else { close }))
        })
        .collect()
}

fn closed_weekdays(raw: &str) -> Result<String, String> {
    if raw.eq_ignore_ascii_case("none") {
        return Ok("none".to_string());
    }
    let mut days = Vec::new();
    for word in raw.split(',') {
        let day: Weekday = word
            .trim()
            .parse()
            .map_err(|_| format!("--closed must be weekdays like Wed,Thu, none or unknown (got {word})"))?;
        days.push(day.num_days_from_monday() as usize);
    }
    days.sort_unstable();
    days.dedup();
    Ok(days.into_iter().map(|d| WEEKDAYS[d]).collect::<Vec<_>>().join(","))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Open(String),
    /// Open for only part of the planned time.
    Partly(String),
    Closed(String),
    /// The day is a public holiday and nobody recorded whether the place closes then.
    HolidayUnknown(String),
    /// A fact needed to say "open" is missing.
    NotVerified(String),
}

/// What is known about the date itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holiday {
    No,
    Named(String),
    /// The country's calendar for that year is not loaded.
    Unchecked,
}

/// `visit` is the planned time; `enough` minutes inside the opening hours will do.
pub fn judge(
    p: &PlaceHours,
    date: &str,
    holiday: &Holiday,
    visit: (i64, i64),
    enough: i64,
) -> Verdict {
    let Some(day) = weekday(date) else {
        return Verdict::NotVerified(format!("bad date {date}"));
    };
    if p.closed_weekdays.split(',').any(|d| d == day) {
        return Verdict::Closed(format!("closed on {day}"));
    }
    if let (Holiday::Named(name), "closed") = (holiday, p.closed_holidays.as_str()) {
        return Verdict::Closed(format!("closed on public holidays ({name})"));
    }
    let hhmm = |m: i64| format!("{:02}:{:02}", m / 60, m % 60);
    let open = if p.hours.is_empty() { Vec::new() } else { ranges(&p.hours).unwrap_or_default() };
    let overlap = open.iter().map(|(a, b)| (visit.1.min(*b) - visit.0.max(*a)).max(0)).max();
    if overlap == Some(0) {
        return Verdict::Closed(format!(
            "open {}, planned {}-{}",
            p.hours,
            hhmm(visit.0),
            hhmm(visit.1)
        ));
    }
    if let (Holiday::Named(name), "") = (holiday, p.closed_holidays.as_str()) {
        return Verdict::HolidayUnknown(format!("public holiday ({name}), closing on holidays: unknown"));
    }
    let mut missing = Vec::new();
    if p.closed_weekdays.is_empty() {
        missing.push("closing weekdays unknown");
    }
    if overlap.is_none() {
        missing.push("opening hours unknown");
    }
    if *holiday == Holiday::Unchecked && p.closed_holidays != "open" {
        missing.push("public holidays not checked");
    }
    if !missing.is_empty() {
        return Verdict::NotVerified(missing.join(", "));
    }
    if overlap.unwrap_or(0) < enough.min(visit.1 - visit.0) {
        return Verdict::Partly(format!("open {}, planned {}-{}", p.hours, hhmm(visit.0), hhmm(visit.1)));
    }
    Verdict::Open(format!("open {}", p.hours))
}

fn describe(p: &PlaceHours) -> String {
    let known = |v: &str| if v.is_empty() { "unknown".to_string() } else { v.to_string() };
    let mut out = format!(
        "{} | hours {} | closed on {} | public holidays: {}",
        p.place,
        known(&p.hours),
        known(&p.closed_weekdays),
        known(&p.closed_holidays)
    );
    if !p.checked_on.is_empty() {
        out.push_str(&format!(" | checked {}", p.checked_on));
    }
    for (label, v) in [("source", &p.source), ("note", &p.note)] {
        if !v.is_empty() {
            out.push_str(&format!(" | {label} {v}"));
        }
    }
    out
}

/// Put the flags of one command line onto `row`. True when a fact (not just a note) changed.
fn apply(args: &[String], row: &mut PlaceHours) -> Result<bool, String> {
    let mut fact = false;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let v = it
            .next()
            .map(|v| v.trim())
            .filter(|v| !v.is_empty() && !v.starts_with("--"))
            .ok_or_else(|| format!("missing value for {flag}\n{USAGE}"))?;
        let unknown = v.eq_ignore_ascii_case("unknown");
        match flag.as_str() {
            "--hours" => {
                row.hours = if unknown { String::new() } else { v.replace(' ', "") };
                if !unknown {
                    ranges(&row.hours)?;
                }
                fact = true;
            }
            "--closed" => {
                row.closed_weekdays = if unknown { String::new() } else { closed_weekdays(v)? };
                fact = true;
            }
            "--holidays" => {
                row.closed_holidays = match v {
                    "open" | "closed" => v.to_string(),
                    _ if unknown => String::new(),
                    _ => return Err(format!("--holidays must be open, closed or unknown (got {v})")),
                };
                fact = true;
            }
            "--source" => row.source = v.to_string(),
            "--note" => row.note = v.to_string(),
            "--checked" => {
                NaiveDate::parse_from_str(v, "%Y-%m-%d")
                    .map_err(|_| format!("--checked must be YYYY-MM-DD (got {v})"))?;
                row.checked_on = v.to_string();
            }
            f => return Err(format!("unknown argument: {f}\n{USAGE}")),
        }
    }
    Ok(fact)
}

pub async fn run_set(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let Some((place, flags)) = args.split_first().filter(|(p, _)| !p.starts_with("--") && !p.trim().is_empty())
    else {
        return Err(format!("missing <place>\n{USAGE}"));
    };
    if flags.is_empty() {
        return Err(format!("nothing to set\n{USAGE}"));
    }
    let remove = flags.len() == 1 && flags[0] == "--remove";
    let mut row = PlaceHours::default();
    if !remove {
        // Bad input fails before the database is asked for anything.
        apply(flags, &mut row)?;
    }

    let conn = db::connect_write().await?;
    let existing = place_hours::list(&conn).await?.into_iter().find(|p| key(&p.place) == key(place));
    if remove && existing.is_none() {
        return Err(format!("no hours stored for {place}; see `travel list-place-hours`"));
    }
    let is_new = existing.is_none();
    row = existing.unwrap_or_else(|| PlaceHours {
        place: place.split_whitespace().collect::<Vec<_>>().join(" "),
        ..Default::default()
    });
    if !remove && apply(flags, &mut row)? && !flags.iter().any(|f| f == "--checked") {
        row.checked_on = chrono::Local::now().format("%Y-%m-%d").to_string();
    }

    begin_immediate(&conn, "set-place-hours").await?;
    let outcome = async {
        let action = if remove {
            place_hours::delete(&conn, &row.place).await?;
            "removed"
        } else {
            place_hours::upsert(&conn, &row, &now_db_datetime()).await?;
            if is_new { "added" } else { "updated" }
        };
        record_catalog_run(&conn, "set-place-hours", &format!("{} {action}", row.place)).await?;
        Ok(action)
    }
    .await;
    let action = finish_tx(&conn, "set-place-hours", outcome).await?;
    println!("{action}: {}", describe(&row));
    Ok(())
}

pub async fn run_list(args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        println!("{USAGE}");
        return if args[0] == "--help" || args[0] == "-h" { Ok(()) } else { Err("list-place-hours takes no arguments".into()) };
    }
    let rows = place_hours::list(&db::connect_read().await?).await?;
    println!("Place hours: {}", rows.len());
    for p in &rows {
        println!("  {}", describe(p));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: (i64, i64) = (12 * 60, 14 * 60);

    fn place(hours: &str, weekdays: &str, holidays: &str) -> PlaceHours {
        PlaceHours {
            hours: hours.into(),
            closed_weekdays: weekdays.into(),
            closed_holidays: holidays.into(),
            ..Default::default()
        }
    }

    fn kensetsu() -> Holiday {
        Holiday::Named("建国記念の日".to_string())
    }

    #[test]
    fn a_public_holiday_closes_opens_or_stays_unknown() {
        let thu = "2027-02-11";
        let at = |p: &PlaceHours, h: &Holiday| judge(p, thu, h, NOON, 60);
        assert!(matches!(at(&place("11:00-15:00", "none", "closed"), &kensetsu()), Verdict::Closed(d) if d.contains("建国記念の日")));
        assert!(matches!(at(&place("11:00-15:00", "none", ""), &kensetsu()), Verdict::HolidayUnknown(_)));
        assert!(matches!(at(&place("11:00-15:00", "none", "open"), &kensetsu()), Verdict::Open(_)));
        // Unknown holiday closing matters only on a holiday.
        assert!(matches!(at(&place("11:00-15:00", "none", ""), &Holiday::No), Verdict::Open(_)));
        // Without the calendar "open" cannot be promised, except where holidays do not matter.
        assert!(matches!(at(&place("11:00-15:00", "none", ""), &Holiday::Unchecked), Verdict::NotVerified(_)));
        assert!(matches!(at(&place("11:00-15:00", "none", "open"), &Holiday::Unchecked), Verdict::Open(_)));
    }

    #[test]
    fn a_closing_weekday_closes_only_that_weekday() {
        let p = place("11:00-15:00", "Wed", "open");
        assert_eq!(judge(&p, "2027-02-10", &Holiday::No, NOON, 60), Verdict::Closed("closed on Wed".into()));
        for d in ["2027-02-09", "2027-02-11", "2027-02-12", "2027-02-13", "2027-02-14", "2027-02-15"] {
            assert!(matches!(judge(&p, d, &Holiday::No, NOON, 60), Verdict::Open(_)), "{d}");
        }
    }

    #[test]
    fn hours_are_compared_with_the_planned_time() {
        let at = |hours: &str, visit| judge(&place(hours, "none", "open"), "2027-02-09", &Holiday::No, visit, 60);
        assert!(matches!(at("11:00-13:30", NOON), Verdict::Open(_)));
        assert!(matches!(at("11:00-12:30", NOON), Verdict::Partly(_)));
        assert!(matches!(at("17:00-21:00", NOON), Verdict::Closed(_)));
        assert!(matches!(at("11:00-14:00,17:00-21:00", (18 * 60, 20 * 60)), Verdict::Open(_)));
        // Past midnight.
        assert!(matches!(at("06:00-01:00", (22 * 60, 24 * 60)), Verdict::Open(_)));
        assert!(matches!(at("", NOON), Verdict::NotVerified(d) if d.contains("hours unknown")));
        // Hours alone do not make a place open: it may close on that weekday.
        let p = place("11:00-15:00", "", "open");
        assert!(matches!(judge(&p, "2027-02-09", &Holiday::No, NOON, 60), Verdict::NotVerified(d) if d.contains("weekdays unknown")));
    }

    #[test]
    fn flags_are_checked_and_unknown_clears() {
        let set = |a: &[&str], mut row: PlaceHours| {
            apply(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &mut row).map(|fact| (row, fact))
        };
        let (row, fact) = set(&["--hours", "11:00-15:00", "--closed", "thursday,Wed", "--holidays", "closed"], PlaceHours::default()).unwrap();
        assert!(fact);
        assert_eq!((row.closed_weekdays.as_str(), row.closed_holidays.as_str()), ("Wed,Thu", "closed"));
        let (row, _) = set(&["--holidays", "unknown"], row).unwrap();
        assert_eq!((row.closed_holidays.as_str(), row.hours.as_str()), ("", "11:00-15:00"));
        assert!(!set(&["--note", "x"], PlaceHours::default()).unwrap().1);
        for bad in [["--hours", "11-15"], ["--closed", "Wensday"], ["--holidays", "yes"], ["--checked", "2/9"], ["--open", "x"]] {
            assert!(set(&bad, PlaceHours::default()).is_err(), "{bad:?}");
        }
        assert_eq!(key("東寺うどん　 京都"), key("東寺うどん 京都"));
    }
}
