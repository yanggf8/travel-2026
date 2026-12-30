//! `travel check-hours` — pre-trip open-hours, closing-day and label-freshness check.
//!
//! **Hours check**: every activity and every meal, main and backup, on its date. The facts come
//! from `place_hours` (`travel set-place-hours`): a meal finds its record through the name after
//! `map:`, an activity through its title (either side of ｜) or a `map:` name in its notes. An
//! activity without a record still uses `Hours: HH:MM-HH:MM` / `Closed: Mon,Tue` in its notes.
//! Public holidays are those of the destination's country (`holidays`).
//! Without a start_time the session stands in for the visit (`session_window`).
//!
//! Each line is one of: open / open only part of the time / CLOSED / HOLIDAY? (public holiday,
//! closing unknown) / not verified (a fact is missing). Only the first counts as open.
//!
//! **Label freshness**: compares day themes and session focus labels against
//! actual activities. Flags when a theme mentions a place that no longer
//! appears in that day's activities (e.g., after deleting or moving activities).

use crate::cascade::common::resolve_active_destination;
use crate::db;
use crate::place_hours::{judge, key, weekday, Holiday, Verdict};
use libsql::{params, Connection};
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;
use travel_db::repo::holidays;
use travel_db::repo::place_hours::{self as hours_repo, PlaceHours};

// ── session time windows (minutes since midnight) ────────────────────────────
const SESSION_WINDOWS: &[(&str, i64, i64)] = &[
    ("morning",   9 * 60,  12 * 60),
    ("noon",     12 * 60,  14 * 60),
    ("afternoon",14 * 60,  18 * 60),
    ("evening",  18 * 60,  22 * 60),
];

fn session_window(session: &str) -> (i64, i64) {
    for (name, open, close) in SESSION_WINDOWS {
        if session == *name {
            return (*open, *close);
        }
    }
    (9 * 60, 22 * 60) // fallback: full day
}

// ── helpers ──────────────────────────────────────────────────────────────────

fn parse_hhmm(s: &str) -> Option<i64> {
    let s = s.trim();
    let (h, m) = s.split_once(':')?;
    let hh: i64 = h.trim().parse().ok()?;
    let mm: i64 = m.trim().parse().ok()?;
    Some(hh * 60 + mm)
}

fn fmt_hhmm(mins: i64) -> String {
    format!("{:02}:{:02}", mins / 60, mins % 60)
}

/// Parse `Hours: HH:MM-HH:MM` from notes. Returns (open_min, close_min).
fn parse_hours(notes: &str) -> Option<(i64, i64)> {
    let lower = notes.to_lowercase();
    let idx = lower.find("hours:")?;
    // must be at start or preceded by whitespace
    if idx != 0 {
        let prev = notes[..idx].chars().last();
        if !matches!(prev, Some(c) if c.is_whitespace()) {
            return None;
        }
    }
    let after = &notes[idx + "hours:".len()..];
    let segment: String = after.chars().take_while(|&c| c != '\n').collect();
    let segment = segment.trim();
    // scan for HH:MM-HH:MM (dash or en-dash)
    let chars: Vec<char> = segment.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // try to read HH:MM at position i
        if let Some((open, ni)) = scan_hhmm(&chars, i) {
            let mut j = ni;
            while j < chars.len() && chars[j] == ' ' { j += 1; }
            if j < chars.len() && (chars[j] == '-' || chars[j] == '\u{2013}') {
                j += 1;
                while j < chars.len() && chars[j] == ' ' { j += 1; }
                if let Some((close, _)) = scan_hhmm(&chars, j) {
                    return Some((open, close));
                }
            }
        }
        i += 1;
    }
    None
}

fn scan_hhmm(chars: &[char], start: usize) -> Option<(i64, usize)> {
    let mut i = start;
    // 1-2 digit hour
    let h_start = i;
    while i < chars.len() && chars[i].is_ascii_digit() { i += 1; }
    if i == h_start || i > h_start + 2 { return None; }
    if i >= chars.len() || chars[i] != ':' { return None; }
    i += 1; // skip ':'
    let m_start = i;
    while i < chars.len() && chars[i].is_ascii_digit() { i += 1; }
    if i - m_start != 2 { return None; }
    let h: i64 = chars[h_start..m_start - 1].iter().collect::<String>().parse().ok()?;
    let m: i64 = chars[m_start..i].iter().collect::<String>().parse().ok()?;
    Some((h * 60 + m, i))
}

/// Parse `Closed: Mon,Tue,...` or `Closed: Wed` from notes.
/// Returns the closed weekdays as `Mon`..`Sun`.
fn parse_closed_days(notes: &str) -> Vec<&'static str> {
    let lower = notes.to_lowercase();
    let idx = match lower.find("closed:") {
        Some(i) => i,
        None => return vec![],
    };
    let after = &lower[idx + "closed:".len()..];
    let segment: String = after.chars().take_while(|&c| c != '\n' && c != '|').collect();
    let mut days = Vec::new();
    for token in segment.split(|c: char| c == ',' || c == ' ' || c == '/') {
        let t = token.trim();
        let dow = match t {
            "mon" | "monday"    => Some("Mon"),
            "tue" | "tuesday"   => Some("Tue"),
            "wed" | "wednesday" => Some("Wed"),
            "thu" | "thursday"  => Some("Thu"),
            "fri" | "friday"    => Some("Fri"),
            "sat" | "saturday"  => Some("Sat"),
            "sun" | "sunday"    => Some("Sun"),
            _ => None,
        };
        if let Some(d) = dow { days.push(d); }
    }
    days
}

// ── result types ─────────────────────────────────────────────────────────────

struct ActivityCheck {
    title: String,
    session: String,
    verdict: Verdict,
    notes: String,
}

/// One restaurant of a meal row.
struct MealCheck {
    session: String,
    /// "meal", "meal (main)" or "meal (backup)".
    role: &'static str,
    name: String,
    verdict: Verdict,
}

struct DayCheck {
    day_number: i64,
    date: String,
    theme: String,
    theme_zh: String,
    session_focus: Vec<(String, String, String)>, // (session, focus, focus_zh)
    activities: Vec<ActivityCheck>,
    meals: Vec<MealCheck>,
    holiday: Holiday,
}

impl DayCheck {
    /// (session, kind, name, verdict) of everything checked, by session.
    fn lines(&self) -> Vec<(&str, &str, String, &Verdict)> {
        let mut out: Vec<(&str, &str, String, &Verdict)> = self
            .activities
            .iter()
            .map(|a| (a.session.as_str(), "activity", place_title(&a.title), &a.verdict))
            .chain(self.meals.iter().map(|m| (m.session.as_str(), m.role, m.name.clone(), &m.verdict)))
            .collect();
        out.sort_by_key(|l| ["morning", "noon", "afternoon", "evening"].iter().position(|s| *s == l.0));
        out
    }

    fn heading(&self) -> String {
        let holiday = match &self.holiday {
            Holiday::Named(name) => format!("  PUBLIC HOLIDAY {name}"),
            _ => String::new(),
        };
        format!("Day {} · {} {}{holiday}", self.day_number, self.date, weekday(&self.date).unwrap_or(""))
    }
}

fn line(l: &(&str, &str, String, &Verdict)) -> String {
    let (word, detail) = match l.3 {
        Verdict::Open(d) => ("open", d),
        Verdict::Partly(d) => ("PARTLY", d),
        Verdict::Closed(d) => ("CLOSED", d),
        Verdict::HolidayUnknown(d) => ("HOLIDAY?", d),
        Verdict::NotVerified(d) => ("no data", d),
    };
    format!("  {word:<8} {:<9} {}: {} — {detail}", l.0, l.1, l.2)
}

/// A verdict someone has to act on.
fn is_issue(v: &Verdict) -> bool {
    matches!(v, Verdict::Closed(_) | Verdict::Partly(_) | Verdict::HolidayUnknown(_))
}

fn counts(days: &[DayCheck]) -> String {
    let all: Vec<&Verdict> = days
        .iter()
        .flat_map(|d| d.activities.iter().map(|a| &a.verdict).chain(d.meals.iter().map(|m| &m.verdict)))
        .collect();
    let n = |f: fn(&Verdict) -> bool| all.iter().filter(|v| f(v)).count();
    format!(
        "Checked {} places: {} open, {} closed, {} open only part of the time, {} on a public holiday with closing unknown, {} not verified",
        all.len(),
        n(|v| matches!(v, Verdict::Open(_))),
        n(|v| matches!(v, Verdict::Closed(_))),
        n(|v| matches!(v, Verdict::Partly(_))),
        n(|v| matches!(v, Verdict::HolidayUnknown(_))),
        n(|v| matches!(v, Verdict::NotVerified(_))),
    )
}

/// Only the lines that need action, for the end of `set-dates`.
pub async fn print_summary(conn: &Connection, plan_id: &str, dest: &str) -> Result<(), String> {
    let (days, calendar) = load_days(conn, plan_id, dest).await?;
    println!("Opening days on the new dates. {}", counts(&days));
    println!("  {calendar}");
    for day in &days {
        let issues: Vec<String> = day.lines().iter().filter(|l| is_issue(l.3)).map(line).collect();
        if !issues.is_empty() || matches!(day.holiday, Holiday::Named(_)) {
            println!("  {}", day.heading());
            issues.iter().for_each(|l| println!("  {l}"));
        }
    }
    println!("  Full list: travel check-hours --plan-id {plan_id}");
    Ok(())
}

/// After two days exchanged their content: what is closed on the new dates, and text that still
/// names the old date, weekday or public holiday.
pub async fn print_swapped(conn: &Connection, plan_id: &str, dest: &str, swapped: [i64; 2]) -> Result<(), String> {
    let (days, calendar) = load_days(conn, plan_id, dest).await?;
    let trip: Vec<chrono::NaiveDate> = days.iter().filter_map(|d| d.date.parse().ok()).collect();
    let texts = travel_db::repo::plan_text::list(conn, plan_id, dest).await?;
    let is_holiday = |d: &DayCheck| matches!(d.holiday, Holiday::Named(_));
    let pair: Vec<&DayCheck> = days.iter().filter(|d| swapped.contains(&d.day_number)).collect();
    let holiday_changed = matches!(pair[..], [a, b] if is_holiday(a) != is_holiday(b));

    println!("\nOn the new dates ({calendar}):");
    for day in &pair {
        println!("  {}  {}", day.heading(), day.theme);
        let mut found = 0;
        for l in day.lines().iter().filter(|l| is_issue(l.3)) {
            println!("  {}", line(l));
            found += 1;
        }
        let Ok(date) = day.date.parse() else { continue };
        for t in texts.iter().filter(|t| t.day() == Some(day.day_number)) {
            let mut words = crate::stale_dates::find(&t.text, date, &trip);
            if holiday_changed {
                words.extend(["國定假日", "假日人"].iter().filter(|w| t.text.contains(**w)).map(|w| w.to_string()));
            }
            if !words.is_empty() {
                println!("    text     {}: {}", t.place, words.join(", "));
                found += 1;
            }
        }
        if found == 0 {
            println!("    nothing closed, no old date in the text");
        }
    }
    println!("  Nothing was rewritten. Places without stored hours: travel check-hours --plan-id {plan_id}");
    println!("  Then: snapshot-maps, verify-site");
    Ok(())
}

// ── main entry ───────────────────────────────────────────────────────────────

pub async fn run(args: &[String], plan_id: String) -> Result<(), String> {
    let mut dest_flag = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dest" => dest_flag = Some(it.next().ok_or("missing value for --dest")?.as_str()),
            f if crate::plan_resolver::is_resolver_flag(f) => {
                it.next();
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let conn = db::connect_read().await?;
    let dest = resolve_active_destination(&conn, &plan_id, dest_flag).await?;
    let (days, calendar) = load_days(&conn, &plan_id, &dest).await?;

    println!("Open-hours check — {plan_id} ({dest})");
    println!("{calendar}");
    println!();
    let mut any_issue = false;
    let mut total = 0;
    let mut n_unknown = 0;
    for day in &days {
        println!("{}  {}", day.heading(), day.theme);
        for l in day.lines() {
            println!("{}", line(&l));
            any_issue |= is_issue(l.3);
            total += 1;
            n_unknown += usize::from(matches!(l.3, Verdict::NotVerified(_)));
        }
        println!();
    }
    println!("─────────────────────────────────────────────");
    println!("{}", counts(&days));

    // ── label freshness check ─────────────────────────────────────────────────
    let stale_labels = check_label_freshness(&days);

    // ── meal-reservation lint ──────────────────────────────────────────────────
    let meal_issues = check_meal_reservations(&days);

    // ── map-link integrity ─────────────────────────────────────────────────────
    // Reuse the single source of truth in validate_itinerary so this can't drift
    // from the pre-commit gate. Catches broken Google Maps transit/route links
    // (a stop that cleans to nothing or carries junk) — the bug that slipped
    // through three times before this guard existed.
    let map_link_issues = crate::validate_itinerary::map_link_errors(&plan_id).await;

    if any_issue || !stale_labels.is_empty() || !meal_issues.is_empty() || !map_link_issues.is_empty() {
        if !stale_labels.is_empty() {
            println!();
            println!("Label freshness issues:");
            for label in &stale_labels {
                println!("  ⚠️  {}", label);
            }
        }
        if !meal_issues.is_empty() {
            println!();
            println!("Meal reservation issues (walk-in preferred; reservation only if Google 4.8+ AND online):");
            for m in &meal_issues {
                println!("  ⚠️  {}", m);
            }
        }
        if !map_link_issues.is_empty() {
            println!();
            println!("Map-link issues (transit/route links that won't open correctly):");
            for (day, msg) in &map_link_issues {
                println!("  ❌ Day {}: {}", day, msg);
            }
        }
        println!();
        println!("Issues found — review the CLOSED, PARTLY, HOLIDAY? and ❌/⚠️  items above.");
        std::process::exit(1);
    } else {
        println!();
        println!("{}", hours_verdict(total, n_unknown));
        println!("All labels match their activities.");
        println!("No meal activity is marked reservation-required (text check only — walk-in not verified).");
        println!("All transit/route map links are well-formed.");
    }

    Ok(())
}

/// The closing hours line when nothing failed. A place without data was NOT checked, so it
/// never counts as open.
fn hours_verdict(total: usize, unknown: usize) -> String {
    let verified = total - unknown;
    if total == 0 {
        "Nothing to check.".to_string()
    } else if verified == 0 {
        format!("Opening hours NOT verified: none of the {total} places has enough data (travel set-place-hours).")
    } else if unknown > 0 {
        format!("{verified} of {total} places verified open at the planned time; {unknown} NOT verified (travel set-place-hours).")
    } else {
        format!("All {total} places are open at the planned time.")
    }
}

/// First line of a title, before ｜: what a place record for it is called.
fn place_title(title: &str) -> String {
    title.split(['\n', '｜']).next().unwrap_or("").trim().to_string()
}

/// The names after `map:` in a text.
fn map_names(text: &str) -> Vec<String> {
    static MAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[｜|]\s*map:([^｜|\n]+)").expect("map regex"));
    MAP.captures_iter(text)
        .map(|c| c[1].trim().trim_end_matches([',', '，', '、', ';', '；']).trim().to_string())
        .collect()
}

/// The restaurants of one meal row. One row can hold both 主選 and 備選.
fn meal_parts(meal: &str) -> Vec<(&'static str, String)> {
    static ROLE: LazyLock<Regex> = LazyLock::new(|| Regex::new("(主選|備選)[：:]").expect("role regex"));
    let mut cuts: Vec<(usize, &'static str)> = ROLE
        .captures_iter(meal)
        .filter_map(|c| {
            let role = if &c[1] == "主選" { "meal (main)" } else { "meal (backup)" };
            c.get(0).map(|m| (m.start(), role))
        })
        .collect();
    if cuts.first().is_none_or(|(at, _)| !meal[..*at].trim().is_empty()) {
        cuts.insert(0, (0, "meal"));
    }
    let ends = cuts.iter().skip(1).map(|(at, _)| *at).chain([meal.len()]).collect::<Vec<_>>();
    cuts.iter().zip(ends).map(|((at, role), end)| (*role, meal[*at..end].to_string())).collect()
}

/// Meals start earlier than sights in the morning; otherwise the session window holds.
fn meal_window(session: &str) -> (i64, i64) {
    if session == "morning" { (7 * 60, 10 * 60) } else { session_window(session) }
}

/// Being let in for an hour is enough for a meal.
const MEAL_MINUTES: i64 = 60;

/// `Hours:` / `Closed:` markers of an activity without a place record. They say nothing
/// about public holidays.
fn from_notes(notes: &str) -> Option<PlaceHours> {
    let closed = parse_closed_days(notes);
    let hours = parse_hours(notes);
    if closed.is_empty() && hours.is_none() {
        return None;
    }
    Some(PlaceHours {
        hours: hours.map(|(a, b)| format!("{}-{}", fmt_hhmm(a), fmt_hhmm(b))).unwrap_or_default(),
        closed_weekdays: if closed.is_empty() { "none".to_string() } else { closed.join(",") },
        ..Default::default()
    })
}

/// Extract keywords from a theme/focus string (split by ・, ·, /, ,)
fn extract_place_keywords(text: &str) -> Vec<String> {
    text
        .split(|c| c == '・' || c == '·' || c == '/' || c == '、')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() > 1)
        .collect()
}

/// Normalize common Traditional-Chinese ↔ Japanese-shinjitai character variants
/// so themes written in 繁體 (e.g. "國際通り", "縣立") match activity titles
/// written with Japanese forms (e.g. "国際通り", "県立"). Only folds variants
/// that actually occur in this project's place names; everything else passes through.
fn normalize_cjk(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '國' => '国', '縣' => '県', '灣' => '湾', '區' => '区',
            '號' => '号', '關' => '関', '澤' => '沢', '驛' => '駅',
            '櫻' => '桜', '龍' => '竜', '寶' => '宝', '舊' => '旧',
            '濱' => '浜', '橫' => '横', '會' => '会', '廣' => '広',
            other => other,
        })
        .collect()
}

/// Check label freshness: verify day themes match actual activities.
/// Returns a list of stale label descriptions.
fn check_label_freshness(days: &[DayCheck]) -> Vec<String> {
    let mut issues = Vec::new();

    for day in days {
        // Collect all activity titles for this day (lowercase + CJK-normalized for matching)
        let day_titles_lower: Vec<String> = day.activities.iter()
            .map(|a| normalize_cjk(&a.title.to_lowercase()))
            .collect();

        // Check if theme keywords appear in any activity
        let theme_keywords = extract_place_keywords(&day.theme);
        let theme_zh_keywords = extract_place_keywords(&day.theme_zh);
        let all_keywords: std::collections::HashSet<_> = theme_keywords.iter()
            .chain(theme_zh_keywords.iter())
            .collect();

        for kw in all_keywords {
            if kw.len() < 2 {
                continue;
            }
            let kw_lower = normalize_cjk(&kw.to_lowercase());
            let is_generic = ["購物", "漫步", "散步", "美食", "返程", "抵達", "搭單軌",
                             "紀念品", "晚餐", "午餐", "早餐", "住宿", "飯店"].iter()
                .any(|g| kw_lower.contains(g));
            if is_generic {
                continue;
            }

            // Lenient matching:
            // 1. Full substring match
            // 2. First 2 characters match (handles shortened forms like "牧志市場" → "牧志公設市場")
            // 3. Common ZH→EN translations
            let first_two: String = kw_lower.chars().take(2).collect();
            let en_equivalents: &[&str] = match kw_lower.as_str() {
                k if k.contains("博物館") || k.contains("美術館") => &["museum"],
                k if k.contains("公園") => &["park"],
                k if k.contains("市場") => &["market"],
                k if k.contains("城") => &["castle"],
                k if k.contains("宮") || k.contains("神社") => &["shrine"],
                k if k.contains("園") => &["garden"],
                _ => &[],
            };
            let found = day_titles_lower.iter().any(|t| {
                t.contains(&kw_lower) || t.contains(&first_two)
                    || en_equivalents.iter().any(|en| t.contains(en))
            });

            if !found {
                issues.push(format!(
                    "Day {} theme mentions '{}' but no activity matches",
                    day.day_number, kw
                ));
            }
        }
    }

    issues
}

/// True if the title marks this activity as a meal (早餐/午餐/晚餐/宵夜 or
/// breakfast/lunch/dinner/supper), matching the dashboard's meal-alert rule.
fn is_meal_title(title: &str) -> bool {
    let t = title.trim_start();
    const PREFIXES: &[&str] = &[
        "早餐", "午餐", "晚餐", "宵夜",
        "breakfast", "lunch", "dinner", "supper",
    ];
    let lower = t.to_lowercase();
    PREFIXES.iter().any(|p| lower.starts_with(&p.to_lowercase()))
}

/// Meal-reservation lint. Yang's rule: walk-in by default; a phone-only
/// reservation is unacceptable. A reservation is allowed ONLY when the place is
/// Google 4.8+ AND has online booking. This flags meal activities whose
/// title/notes REQUIRE a reservation but don't clear that bar.
///
/// Heuristics over the title+notes text, ordered to avoid false positives:
///   1. negation wins  — 無需訂位 / 不需預約 / walk-in / no reservation → walk-in, skip
///   2. required only   — 需訂位 / 要訂 / 必須預約 / 予約必須 (NOT 建議訂位 = merely recommended)
///   3. online booking  — a real booking host (autoreserve/tablecheck/…) or 線上訂位;
///                        a plain google.com/maps link does NOT count as booking
///   4. rating gate     — a 4.8 / 4.9 / 5.0 token
fn check_meal_reservations(days: &[DayCheck]) -> Vec<String> {
    let mut issues = Vec::new();

    for day in days {
        for a in &day.activities {
            if !is_meal_title(&a.title) {
                continue;
            }
            let hay = format!("{}\n{}", a.title, a.notes).to_lowercase();

            // 1. Negation / explicit walk-in → fine, skip.
            let walk_in = ["無需訂位", "不需訂位", "無需預約", "不需預約", "免訂位",
                           "walk-in", "walk in", "no reservation"]
                .iter().any(|k| hay.contains(&k.to_lowercase()));
            if walk_in {
                continue;
            }

            // 2. Reservation REQUIRED (not merely "建議"/recommended).
            let required = ["需訂位", "需訂", "要訂位", "要訂", "必須預約", "必訂",
                            "予約必須", "予約制", "套餐制需訂", "reservation required", "需預約"]
                .iter().any(|k| hay.contains(&k.to_lowercase()));
            if !required {
                continue; // recommended-only or walk-in — fine
            }

            // 3. Online booking present? A bare Google Maps link does NOT count.
            let has_online = ["線上訂位", "线上订位", "online booking", "autoreserve",
                              "tablecheck", "tabelog.com/.../reserve", "オンライン予約",
                              "ebica", "opentable"]
                .iter().any(|k| hay.contains(&k.to_lowercase()));

            // 4. Google 4.8+ rating?
            let high_rating = ["4.8", "4.9", "5.0"].iter().any(|r| hay.contains(r));

            // Allowed only if BOTH high rating AND online booking.
            if high_rating && has_online {
                continue;
            }

            let title1 = a.title.split('\n').next().unwrap_or(&a.title).trim();
            let reason = if !has_online {
                "reservation required, no online booking (phone-only rejected)"
            } else {
                "reservation required & online, but Google rating below 4.8"
            };
            issues.push(format!("Day {} {} — {} :: {}", day.day_number, a.session, title1, reason));
        }
    }

    issues
}

/// The itinerary with a verdict on every place, and one line about the holiday calendar.
async fn load_days(
    conn: &Connection,
    plan_id: &str,
    dest: &str,
) -> Result<(Vec<DayCheck>, String), String> {
    let places: HashMap<String, PlaceHours> =
        hours_repo::list(conn).await?.into_iter().map(|p| (key(&p.place), p)).collect();

    // Load days with both EN and ZH themes
    let mut day_rows = conn
        .query(
            "SELECT day_number, date, \
                    COALESCE(NULLIF(theme_zh,''), NULLIF(theme,''), day_type), \
                    COALESCE(theme_zh, '') \
             FROM days WHERE plan_id = ?1 AND destination = ?2 ORDER BY day_number",
            params![plan_id.to_string(), dest.to_string()],
        )
        .await
        .map_err(|e| format!("days query failed: {e}"))?;

    let mut days: Vec<DayCheck> = Vec::new();
    while let Some(r) = day_rows.next().await.map_err(|e| format!("days row: {e}"))? {
        days.push(DayCheck {
            day_number: r.get(0).unwrap_or(0),
            date: r.get(1).unwrap_or_default(),
            theme: r.get(2).unwrap_or_default(),
            theme_zh: r.get(3).unwrap_or_default(),
            session_focus: Vec::new(),
            activities: Vec::new(),
            meals: Vec::new(),
            holiday: Holiday::Unchecked,
        });
    }
    let calendar = mark_holidays(conn, dest, &mut days).await?;

    // Load session focus labels
    let mut tod_rows = conn
        .query(
            "SELECT day_number, session_type, COALESCE(focus, ''), COALESCE(focus_zh, '') \
             FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
             ORDER BY day_number, \
               CASE session_type WHEN 'morning' THEN 0 WHEN 'noon' THEN 1 \
                 WHEN 'afternoon' THEN 2 ELSE 3 END",
            params![plan_id.to_string(), dest.to_string()],
        )
        .await
        .map_err(|e| format!("timesofday query failed: {e}"))?;

    while let Some(r) = tod_rows.next().await.map_err(|e| format!("tod row: {e}"))? {
        let day_number: i64 = r.get(0).unwrap_or(0);
        let session: String = r.get(1).unwrap_or_default();
        let focus: String = r.get(2).unwrap_or_default();
        let focus_zh: String = r.get(3).unwrap_or_default();

        if let Some(day) = days.iter_mut().find(|d| d.day_number == day_number) {
            day.session_focus.push((session, focus, focus_zh));
        }
    }

    // Load activities
    let mut act_rows = conn
        .query(
            "SELECT day_number, session_type, title, start_time, end_time, notes \
             FROM activities WHERE plan_id = ?1 AND destination = ?2 \
             ORDER BY day_number, \
               CASE session_type WHEN 'morning' THEN 0 WHEN 'noon' THEN 1 \
                 WHEN 'afternoon' THEN 2 ELSE 3 END, sort_order",
            params![plan_id.to_string(), dest.to_string()],
        )
        .await
        .map_err(|e| format!("activities query failed: {e}"))?;

    while let Some(r) = act_rows.next().await.map_err(|e| format!("act row: {e}"))? {
        let day_number: i64 = r.get(0).unwrap_or(0);
        let session: String = r.get(1).unwrap_or_default();
        let title: String = r.get(2).unwrap_or_default();
        let start_time: Option<String> = r.get(3).ok().flatten().filter(|s: &String| !s.is_empty());
        let end_time: Option<String>   = r.get(4).ok().flatten().filter(|s: &String| !s.is_empty());
        let notes: Option<String>      = r.get(5).ok().flatten();

        let Some(day) = days.iter_mut().find(|d| d.day_number == day_number) else {
            continue;
        };

        let notes_str = notes.as_deref().unwrap_or("");
        // Determine visit window
        let (vis_open, vis_close) = if let (Some(s), Some(e)) = (&start_time, &end_time) {
            match (parse_hhmm(s), parse_hhmm(e)) {
                (Some(so), Some(ec)) => (so, ec),
                _ => session_window(&session),
            }
        } else if let Some(s) = &start_time {
            let so = parse_hhmm(s).unwrap_or_else(|| session_window(&session).0);
            (so, so + 90) // assume 90 min if no end_time
        } else {
            session_window(&session)
        };

        let mut names = vec![title.clone(), place_title(&title)];
        names.extend(title.split(['\n', '｜']).map(|t| t.trim().to_string()));
        names.extend(map_names(notes_str));
        names.extend(map_names(&title));
        let record = names.iter().find_map(|n| places.get(&key(n))).cloned();
        let verdict = match record.or_else(|| from_notes(notes_str)) {
            Some(p) => judge(&p, &day.date, &day.holiday, (vis_open, vis_close), i64::MAX),
            None => no_record(&place_title(&title)),
        };
        day.activities.push(ActivityCheck { title, session, verdict, notes: notes_str.to_string() });
    }

    let mut meal_rows = conn
        .query(
            "SELECT day_number, session_type, meal FROM session_meals \
             WHERE plan_id = ?1 AND destination = ?2 ORDER BY day_number, session_type, sort_order",
            params![plan_id.to_string(), dest.to_string()],
        )
        .await
        .map_err(|e| format!("session_meals query failed: {e}"))?;
    while let Some(r) = meal_rows.next().await.map_err(|e| format!("meal row: {e}"))? {
        let number: i64 = r.get(0).map_err(|e| format!("meal day: {e}"))?;
        let session: String = r.get(1).map_err(|e| format!("meal session: {e}"))?;
        let meal: String = r.get(2).map_err(|e| format!("meal text: {e}"))?;
        let Some(day) = days.iter_mut().find(|d| d.day_number == number) else { continue };
        for (role, text) in meal_parts(&meal) {
            let (name, verdict) = match map_names(&text).into_iter().next() {
                None => (
                    text.chars().take(24).collect(),
                    Verdict::NotVerified("no `map:` name in the meal, so no place record".to_string()),
                ),
                Some(name) => {
                    let verdict = match places.get(&key(&name)) {
                        Some(p) => judge(p, &day.date, &day.holiday, meal_window(&session), MEAL_MINUTES),
                        None => no_record(&name),
                    };
                    (name, verdict)
                }
            };
            day.meals.push(MealCheck { session: session.clone(), role, name, verdict });
        }
    }
    Ok((days, calendar))
}

fn no_record(name: &str) -> Verdict {
    Verdict::NotVerified(format!("no record; travel set-place-hours \"{name}\" ..."))
}

/// Set each day's `holiday` from the destination country's calendar.
async fn mark_holidays(conn: &Connection, dest: &str, days: &mut [DayCheck]) -> Result<String, String> {
    let Some(country) = holidays::country_of(conn, dest).await? else {
        return Ok(format!("Public holidays NOT CHECKED: no calendar is known for {dest}'s country"));
    };
    let mut years: HashMap<i32, Option<Vec<(String, String)>>> = HashMap::new();
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for day in days {
        let Some(year) = day.date.get(..4).and_then(|y| y.parse::<i32>().ok()) else { continue };
        if !years.contains_key(&year) {
            years.insert(year, holidays::named(conn, country, year).await?);
        }
        day.holiday = match &years[&year] {
            None => {
                missing.push(year);
                Holiday::Unchecked
            }
            Some(list) => match list.iter().find(|(d, _)| *d == day.date) {
                Some((_, name)) => Holiday::Named(name.clone()),
                None => Holiday::No,
            },
        };
        if let Holiday::Named(name) = &day.holiday {
            let text = format!("{} {name}", day.date);
            if !found.contains(&text) {
                found.push(text);
            }
        }
    }
    missing.dedup();
    if let Some(year) = missing.first() {
        return Ok(format!(
            "Public holidays NOT CHECKED: no {country} calendar for {year} (travel db fetch holidays <csv-url>)"
        ));
    }
    let list = if found.is_empty() { "none on these days".to_string() } else { found.join(", ") };
    Ok(format!("Public holidays ({country}): {list}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_verdict_never_calls_unchecked_activities_open() {
        let none = hours_verdict(15, 15);
        assert!(none.contains("NOT verified") && none.contains("15"), "{none}");
        assert!(!none.contains("All"), "{none}");
        let some = hours_verdict(5, 2);
        assert!(some.contains("3 of 5") && some.contains("2 NOT verified"), "{some}");
        assert_eq!(hours_verdict(4, 0), "All 4 places are open at the planned time.");
        assert_eq!(hours_verdict(0, 0), "Nothing to check.");
    }

    #[test]
    fn a_meal_row_gives_its_main_and_backup_places() {
        let both = "主選：博多烏龍麵｜葉隠うどん：予約不可｜map:葉隠うどん 博多, 備選：烏龍麵｜弥太郎｜map:弥太郎うどん 天神南";
        let parts = meal_parts(both);
        assert_eq!(parts.iter().map(|p| p.0).collect::<Vec<_>>(), ["meal (main)", "meal (backup)"]);
        assert_eq!(map_names(&parts[0].1), ["葉隠うどん 博多"]);
        assert_eq!(map_names(&parts[1].1), ["弥太郎うどん 天神南"]);
        let plain = meal_parts("關西機場簡餐｜12:55起飛｜map:関西国際空港");
        assert_eq!((plain.len(), plain[0].0), (1, "meal"));
        assert!(map_names("機上午餐").is_empty());
    }

    #[test]
    fn note_markers_still_work_but_say_nothing_about_holidays() {
        let p = from_notes("Hours: 9:00-17:00\nClosed: Mon,Tue").unwrap();
        assert_eq!((p.hours.as_str(), p.closed_weekdays.as_str(), p.closed_holidays.as_str()), ("09:00-17:00", "Mon,Tue", ""));
        assert_eq!(from_notes("Hours: 09:00-17:00").unwrap().closed_weekdays, "none");
        assert_eq!(from_notes("庭園8:45-17:30"), None);
    }
}
