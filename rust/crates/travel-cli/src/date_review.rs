//! What a person has to read again after `set-dates`: texts that name a date or a weekday,
//! bookings and flights on other dates, FIT quotes for the old dates, map images, and the
//! places that are closed on their new day. Reports only; no text is rewritten.

use chrono::{Datelike, NaiveDate};
use libsql::{params, Connection};
use regex::Regex;
use std::sync::LazyLock;

static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://\S+").expect("url regex"));
static DATE_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        \d{4}-\d{2}-\d{2}
        | (?:\d{4}/)?(?-u:\b)(?:0?[1-9]|1[0-2])/(?:[12]\d|3[01]|0?[1-9])(?-u:\b)
        | (?:1[0-2]|[1-9])月(?:[12]\d|3[01]|[1-9])[日號号]?
        | 本日[週周][一二三四五六日天]
        | (?:每)?(?:[週周]|星期|禮拜)[一二三四五六日天]
        | 平日 | 假日 | [週周]末 | 国定假日 | 祝日
        | (?-u:\b)(?:Mon|Tues?|Wed(?:nes)?|Thu(?:rs)?|Fri|Sat(?:ur)?|Sun)(?:days?)?(?-u:\b)
        | (?-u:\b)(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*\.?\ \d{1,2}(?-u:\b)
        | (?-u:\b)(?:[Ww]eekdays?|[Ww]eekends?|[Hh]olidays?)(?-u:\b)",
    )
    .expect("date word regex")
});

/// Dates and weekdays named in a text (ASCII word boundaries: 2/9晚上 has no Unicode one), in order, without repeats.
fn date_words(text: &str) -> Vec<String> {
    let text = URL.replace_all(text, " ");
    let mut out: Vec<String> = Vec::new();
    for m in DATE_WORD.find_iter(&text) {
        if !out.iter().any(|w| w == m.as_str()) {
            out.push(m.as_str().to_string());
        }
    }
    out
}

/// `本日週四` on a day that is not a Thursday any more.
fn wrong_today(words: &[String], date: &str) -> bool {
    let Ok(d) = NaiveDate::parse_from_str(date, "%Y-%m-%d") else { return false };
    let today = ["一", "二", "三", "四", "五", "六", "日"][d.weekday().num_days_from_monday() as usize];
    words
        .iter()
        .filter_map(|w| w.strip_prefix("本日"))
        .any(|w| !w.ends_with(today) && !(today == "日" && w.ends_with('天')))
}

async fn rows(conn: &Connection, sql: &str, plan: &str, dest: &str, n: i32) -> Result<Vec<Vec<String>>, String> {
    let mut q = conn
        .query(sql, params![plan.to_string(), dest.to_string()])
        .await
        .map_err(|e| format!("{e} [{sql}]"))?;
    let mut out = Vec::new();
    while let Some(r) = q.next().await.map_err(|e| e.to_string())? {
        let text = |i: i32| match r.get_value(i) {
            Ok(libsql::Value::Text(s)) => s,
            Ok(libsql::Value::Integer(v)) => v.to_string(),
            _ => String::new(),
        };
        out.push((0..n).map(text).collect());
    }
    Ok(out)
}

const TEXTS: &str = "\
    SELECT d.day_number, d.date, x.what, x.body FROM (\
      SELECT day_number, 0 AS o, 'theme' AS what, theme_zh AS body FROM days WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 0, 'theme (EN)', theme FROM days WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 1, session_type || ' focus', focus_zh FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 1, session_type || ' focus (EN)', focus FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 2, session_type || ' transit', transit_notes_zh FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 2, session_type || ' transit (EN)', transit_notes FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 2, session_type || ' booking note', booking_notes FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 3, session_type || ' activity', title || ' ' || COALESCE(notes, '') FROM activities WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 4, session_type || ' activity (ZH)', activity FROM session_activities_zh WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 5, session_type || ' meal', meal FROM session_meals WHERE plan_id = ?1 AND destination = ?2 \
      UNION ALL SELECT day_number, 6, 'route ' || from_place || ' -> ' || to_place, notes FROM day_route_segments WHERE plan_id = ?1 AND destination = ?2 \
    ) x JOIN days d ON d.plan_id = ?1 AND d.destination = ?2 AND d.day_number = x.day_number \
    WHERE COALESCE(x.body, '') <> '' \
    ORDER BY d.day_number, x.o = 6, CASE substr(x.what, 1, 4) \
      WHEN 'morn' THEN 1 WHEN 'noon' THEN 2 WHEN 'afte' THEN 3 WHEN 'even' THEN 4 ELSE 0 END, x.o, x.what";

const PLAN_TEXTS: &str = "\
    SELECT 'airport transfer (' || direction || ')', COALESCE(selected_schedule, '') || ' ' || COALESCE(selected_notes, '') \
      FROM airport_transfers WHERE plan_id = ?1 AND destination = ?2 \
    UNION ALL SELECT 'hotel note', COALESCE(notes, '') FROM hotels WHERE plan_id = ?1 AND destination = ?2 \
    UNION ALL SELECT 'transit summary (' || lang || ')', line FROM itinerary_transit_key_lines WHERE plan_id = ?1 AND destination = ?2 \
    UNION ALL SELECT 'trip note', COALESCE(title, '') || ' ' || COALESCE(body, '') FROM notes \
      WHERE attached_plan_id = ?1 AND (attached_destination = ?2 OR attached_destination IS NULL) AND deleted_at IS NULL";

fn cut(text: &str) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= 70 {
        return one;
    }
    format!("{}...", one.chars().take(70).collect::<String>())
}

fn section(title: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    println!("\n{title}: {}", lines.len());
    for l in lines {
        println!("  {l}");
    }
}

/// `purged` = day numbers whose map images were deleted because they now mean another day.
pub async fn print(
    conn: &Connection,
    plan: &str,
    dest: &str,
    start: &str,
    end: &str,
    purged: &[i64],
) -> Result<(), String> {
    println!("\nRead again after the date change (nothing below was rewritten)");

    let mut lines = Vec::new();
    for r in rows(conn, TEXTS, plan, dest, 4).await? {
        let words = date_words(&r[3]);
        if words.is_empty() {
            continue;
        }
        let wrong = if wrong_today(&words, &r[1]) { " WRONG WEEKDAY NOW" } else { "" };
        let weekday = crate::place_hours::weekday(&r[1]).unwrap_or("");
        lines.push(format!("Day {} {} {weekday} {}: [{}]{wrong} {}", r[0], r[1], r[2], words.join(", "), cut(&r[3])));
    }
    for r in rows(conn, PLAN_TEXTS, plan, dest, 2).await? {
        let words = date_words(&r[1]);
        if !words.is_empty() {
            lines.push(format!("{}: [{}] {}", r[0], words.join(", "), cut(&r[1])));
        }
    }
    section("Texts that name a date or weekday", &lines);

    let mut lines = Vec::new();
    for r in rows(
        conn,
        "SELECT direction, COALESCE(flight_number, ''), COALESCE(flight_date, '') FROM flight_legs \
         WHERE plan_id = ?1 AND destination = ?2 AND COALESCE(flight_date, '') <> '' ORDER BY direction, leg_order",
        plan,
        dest,
        3,
    )
    .await?
    {
        let want = if r[0] == "outbound" { start } else { end };
        if r[2] != want {
            lines.push(format!("flight {} {} is on {}, the trip day is {want}", r[0], r[1], r[2]));
        }
    }
    for r in rows(
        conn,
        "SELECT COALESCE(name, ''), COALESCE(check_in, '') FROM hotels WHERE plan_id = ?1 AND destination = ?2",
        plan,
        dest,
        2,
    )
    .await?
    {
        // Some rows hold only a time (`15:00`).
        let dated = r[1].get(..10).is_some_and(|d| crate::place_hours::weekday(d).is_some());
        if dated && !r[1].starts_with(start) {
            lines.push(format!("hotel {} check-in is {}", r[0], r[1]));
        }
    }
    for r in rows(
        conn,
        "SELECT a.day_number, d.date, a.title FROM activities a JOIN days d ON d.plan_id = a.plan_id \
         AND d.destination = a.destination AND d.day_number = a.day_number \
         WHERE a.plan_id = ?1 AND a.destination = ?2 \
         AND (a.booking_status = 'booked' OR COALESCE(a.booking_ref, '') <> '') ORDER BY a.day_number",
        plan,
        dest,
        3,
    )
    .await?
    {
        lines.push(format!("booked activity now on day {} {}: {}", r[0], r[1], cut(&r[2])));
    }
    section("Bookings to check against the new dates", &lines);

    let mut lines = Vec::new();
    for r in rows(
        conn,
        "SELECT p.offer_id, COALESCE(MAX(o.departure_date), ''), COALESCE(MAX(o.return_date), '') \
         FROM plan_fit_offers p LEFT JOIN offers o ON o.id = p.offer_id \
         WHERE p.plan_id = ?1 AND p.destination = ?2 GROUP BY p.offer_id ORDER BY MIN(p.sort_order)",
        plan,
        dest,
        3,
    )
    .await?
    {
        if r[1].is_empty() {
            lines.push(format!("offer {} has no stored dates", r[0]));
        } else if r[1] != start || r[2] != end {
            lines.push(format!("offer {} is for {} to {}", r[0], r[1], r[2]));
        }
    }
    for r in rows(
        conn,
        "SELECT CASE source_id WHEN '' THEN 'overview' ELSE source_id END, body_zh FROM plan_fit_notes \
         WHERE plan_id = ?1 AND destination = ?2 ORDER BY source_id",
        plan,
        dest,
        2,
    )
    .await?
    {
        lines.push(format!("note {}, written for the earlier dates: {}", r[0], cut(&r[1])));
    }
    section("FIT comparison", &lines);

    let maps = rows(
        conn,
        "SELECT map_key FROM map_artifacts WHERE plan_id = ?1 AND ?2 <> '' AND status = 'uploaded'",
        plan,
        dest,
        1,
    )
    .await?;
    if !purged.is_empty() || !maps.is_empty() {
        println!("\nMaps: run `travel snapshot-maps --plan-id {plan}`");
        if !purged.is_empty() {
            let days: Vec<String> = purged.iter().map(|d| d.to_string()).collect();
            println!("  removed, their day number now means another day: day {}", days.join(", "));
        }
        if !maps.is_empty() {
            println!("  {} image(s) from before the change", maps.len());
        }
    }
    let weather = rows(
        conn,
        "SELECT COUNT(*) FROM days WHERE plan_id = ?1 AND destination = ?2 AND COALESCE(weather_sourced_at, '') <> ''",
        plan,
        dest,
        1,
    )
    .await?;
    if weather.first().is_some_and(|r| r[0] != "0") {
        println!("\nWeather: {} day(s) carry a forecast fetched before the change", weather[0][0]);
    }

    println!();
    crate::check_hours::print_summary(conn, plan, dest).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_weekdays_are_found_in_plan_texts() {
        let words = |t: &str| date_words(t).join(",");
        assert_eq!(words("2/9晚上先看預報，2/10風大就和2/12（平等院）對調"), "2/9,2/10,2/12");
        assert_eq!(words("12:00-22:00，週四休（本日週二有開）"), "週四,本日週二");
        assert_eq!(words("平日班次，2027/1/8-3/18特別公開"), "平日,2027/1/8,3/18");
        assert_eq!(words("2月11日是假日"), "2月11日,假日");
        assert_eq!(words("Closed Wed, open weekends from Feb 13"), "Wed,weekends,Feb 13");
        assert_eq!(words("到 2027-02-14"), "2027-02-14");
        for none in ["約850-1,430日圓", "11:00-15:00", "Google：https://x.test/2/9?d=Mon", "Sunset walk", "Friends"] {
            assert_eq!(words(none), "", "{none}");
        }
    }

    #[test]
    fn a_stated_weekday_is_compared_with_the_day() {
        let w = |t: &str, d: &str| wrong_today(&date_words(t), d);
        assert!(w("週四休（本日週五有開）", "2027-02-11"));
        assert!(!w("週三休（本日週四有開）", "2027-02-11"));
        assert!(!w("週三休", "2027-02-11"));
    }
}
