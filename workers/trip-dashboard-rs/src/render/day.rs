use super::{esc, render_activity_text, session};
use crate::i18n::{fill, t, tf, wmo_emoji, wmo_weather};
use crate::model::{ClothingTip, Day, RouteSegment, SessionWeather};

/// Render the day's map landmarks (waypoints listed under the day map). Ported from
/// the TS worker, which listed the day's landmarks beneath the route map.
fn render_landmarks(landmarks: &[String], lang: &str) -> String {
    let mut h = String::new();
    h.push_str(&format!(
        "<div class=\"day-landmarks\"><div class=\"landmarks-heading\">{}</div><ul>",
        esc(t("landmarks", lang))
    ));
    for lm in landmarks {
        h.push_str(&format!("<li>{}</li>", esc(lm)));
    }
    h.push_str("</ul></div>");
    h
}

/// "What to wear" tips from the GLOBAL `clothing_tips` reference table (written
/// by `travel set-clothing-tip`; the band texts are content, not chrome). Three
/// groups, evaluated in this fixed order; within a group the FIRST matching row
/// (rows arrive in `sort_order`) wins and contributes one line:
///   1. primary temperature band — `temp_low_max` (temp_low <= threshold),
///      `temp_high_max` (temp_high <= threshold), `temp_else` (always matches;
///      the catch-all after the thresholds),
///   2. big-swing note — `swing_min` (temp_high - temp_low >= threshold),
///   3. rain gear — `rain_min` (rain_pct >= threshold).
/// `{lo}` / `{hi}` in the text are the rounded temps. An empty table renders no
/// tips — there is deliberately no hardcoded fallback.
/// `temp_low`/`temp_high` should be FEELS-LIKE when available (see weather_strip).
pub fn clothing_tip(
    tips: &[ClothingTip],
    temp_low: f64,
    temp_high: f64,
    rain_pct: f64,
    lang: &str,
) -> Vec<String> {
    let lo = (temp_low.round() as i64).to_string();
    let hi = (temp_high.round() as i64).to_string();
    matched_bands(tips, temp_low, temp_high, rain_pct)
        .into_iter()
        .map(|tip| {
            let text = if lang != "en" { &tip.text_zh } else { &tip.text_en };
            fill(text, &[("lo", &lo), ("hi", &hi)])
        })
        .collect()
}

/// The bands [`clothing_tip`] prints, as bands: the first match of each group,
/// in group order (temperature, swing, rain). The packing summary reads their items.
fn matched_bands(
    tips: &[ClothingTip],
    temp_low: f64,
    temp_high: f64,
    rain_pct: f64,
) -> Vec<&ClothingTip> {
    const GROUPS: [&[&str]; 3] = [
        &["temp_low_max", "temp_high_max", "temp_else"],
        &["swing_min"],
        &["rain_min"],
    ];
    let matches = |tip: &ClothingTip| match (tip.kind.as_str(), tip.threshold) {
        ("temp_low_max", Some(th)) => temp_low <= th,
        ("temp_high_max", Some(th)) => temp_high <= th,
        ("temp_else", _) => true,
        ("swing_min", Some(th)) => temp_high - temp_low >= th,
        ("rain_min", Some(th)) => rain_pct >= th,
        _ => false,
    };
    GROUPS
        .iter()
        .filter_map(|group| {
            tips.iter()
                .filter(|tip| group.contains(&tip.kind.as_str()))
                .find(|tip| matches(tip))
        })
        .collect()
}

/// The day's weather description in the page language: the WMO `weather_code`
/// via `i18n::wmo_weather`; a NULL or unmapped code shows the stored
/// `weather_label` (data, as-is). Empty when neither is present.
fn weather_description<'a>(day: &'a Day, lang: &str) -> &'a str {
    day.weather_code
        .and_then(|code| wmo_weather(code, lang))
        .unwrap_or(&day.weather_label)
}

/// Whether the day has any weather to show (description, a temp, or rain%).
/// The day strip and the weather overview use the same test.
fn has_weather(day: &Day, lang: &str) -> bool {
    !weather_description(day, lang).is_empty()
        || day.temp_low_c.is_some()
        || day.temp_high_c.is_some()
        || day.precipitation_pct.is_some()
}

/// What the clothing bands evaluate a day against: (low, high, rain%) with
/// feels-like temps when available, else actual; rain defaults to 0. None
/// without a temperature pair.
fn day_clothing_inputs(day: &Day) -> Option<(f64, f64, f64)> {
    let tip_low = day.feels_like_low_c.or(day.temp_low_c)?;
    let tip_high = day.feels_like_high_c.or(day.temp_high_c)?;
    Some((tip_low, tip_high, day.precipitation_pct.unwrap_or(0.0)))
}

/// The day's what-to-wear lines (unescaped). Empty without a temperature pair
/// or when no band matches. Shared by the day strip and the weather overview.
fn day_clothing(day: &Day, clothing_tips: &[ClothingTip], lang: &str) -> Vec<String> {
    match day_clothing_inputs(day) {
        Some((tl, th, rain)) => clothing_tip(clothing_tips, tl, th, rain, lang),
        None => Vec::new(),
    }
}

/// The bands that matched the day (same inputs as [`day_clothing`]).
fn day_bands<'a>(day: &Day, clothing_tips: &'a [ClothingTip]) -> Vec<&'a ClothingTip> {
    match day_clothing_inputs(day) {
        Some((tl, th, rain)) => matched_bands(clothing_tips, tl, th, rain),
        None => Vec::new(),
    }
}

/// The weather overview's 要帶的衣物 / What to pack line: every clothing item
/// (content, `clothing_tip_items`) of the bands that matched each given day,
/// with the number of days it is needed — 「圍巾（3 天） · 雨傘（1 天）」. An item
/// counts once per day (deduped by its displayed-language text, so two bands
/// sharing an item do not double-count it); items list in first-appearance
/// order (day order, then band group order, then item sort_order). Empty
/// item texts are skipped. No item on any day → empty string (no div).
fn packing_summary(days: &[&Day], clothing_tips: &[ClothingTip], lang: &str) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for day in days {
        let mut seen: Vec<&str> = Vec::new();
        for band in day_bands(day, clothing_tips) {
            for item in &band.items {
                let text = if lang != "en" { item.zh.trim() } else { item.en.trim() };
                if text.is_empty() || seen.contains(&text) {
                    continue;
                }
                seen.push(text);
                match counts.iter_mut().find(|(t, _)| *t == text) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((text, 1)),
                }
            }
        }
    }
    if counts.is_empty() {
        return String::new();
    }
    let items = counts
        .iter()
        .map(|(text, n)| {
            let key = if *n == 1 { "packItemOneDay" } else { "packItemDays" };
            esc(&tf(key, lang, &[("item", text), ("n", &n.to_string())]))
        })
        .collect::<Vec<_>>()
        .join(" · ");
    format!(
        "<div class=\"wx-pack\"><span class=\"wx-pack-label\">{}</span> {items}</div>",
        esc(t("packList", lang))
    )
}

/// "12–20°C" from a low/high pair, rounded; None unless both are present.
fn temp_range(lo: Option<f64>, hi: Option<f64>) -> Option<String> {
    match (lo, hi) {
        (Some(lo), Some(hi)) => Some(format!(
            "{}\u{2013}{}°C",
            lo.round() as i64,
            hi.round() as i64
        )),
        _ => None,
    }
}

/// Rain amount as shown: whole numbers without a decimal ("9"), else one decimal ("4.5").
fn fmt_mm(v: f64) -> String {
    let r = (v * 10.0).round() / 10.0;
    if r.fract() == 0.0 { format!("{}", r as i64) } else { format!("{r}") }
}

/// One session's weather without its name: "小雨 3mm（最大 5mm/h）". The description
/// is the WMO code's wording (`i18n::wmo_weather`); rain mm only when > 0, the
/// peak mm/h only when >= 1. `None` for an unmapped code (nothing is invented).
pub(crate) fn session_weather_brief(sw: &SessionWeather, lang: &str) -> Option<String> {
    let mut text = wmo_weather(sw.weather_code, lang)?.to_string();
    if sw.precip_mm > 0.0 {
        text.push(' ');
        text.push_str(&tf("wxSessMm", lang, &[("mm", &fmt_mm(sw.precip_mm))]));
    }
    if sw.precip_max_mm_h >= 1.0 {
        text.push_str(&tf("wxSessMax", lang, &[("max", &fmt_mm(sw.precip_max_mm_h))]));
    }
    Some(text)
}

/// The day card's per-session weather line, e.g.
/// 「上午 小雨 2mm／中午 中雨 9mm（最大 5mm/h）／下午 小雨 6mm／晚上 陰」.
/// Empty when the day has no stored session weather.
pub fn session_weather_line(day: &Day, lang: &str) -> String {
    let parts: Vec<String> = day
        .session_weather
        .iter()
        .filter_map(|sw| {
            let brief = session_weather_brief(sw, lang)?;
            Some(format!(
                "<span class=\"wx-sess wx-sess-{}\">{} {}</span>",
                esc(&sw.session),
                esc(session::session_label(&sw.session, lang)),
                esc(&brief)
            ))
        })
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    format!("<div class=\"weather-sessions\">{}</div>", parts.join(t("labelJoin", lang)))
}

/// Attribution under the day's weather, e.g.
/// 「天氣資料（經時段彙整）：Open-Meteo（CC BY 4.0）」 — the aggregation note is
/// the modification credit CC BY 4.0 asks for. The provider name links to its
/// attribution URL and the licence to the licence's terms URL, each only when
/// http(s) (content from Turso `weather_providers`); the label words are
/// chrome. Empty when the day has no resolved provider (unknown id / no source).
pub fn weather_attribution_line(day: &Day, lang: &str) -> String {
    let Some(p) = &day.weather_provider else { return String::new() };
    let name = if lang == "en" { &p.name_en } else { &p.name_zh };
    let name = if name.is_empty() { &p.provider_id } else { name };
    let linked = if p.attribution_url.starts_with("https://") || p.attribution_url.starts_with("http://") {
        format!(
            "<a href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{}</a>",
            esc(&p.attribution_url),
            esc(name)
        )
    } else {
        esc(name)
    };
    let lic = if p.license.is_empty() {
        String::new()
    } else {
        let lic_html = if p.license_url.starts_with("https://") || p.license_url.starts_with("http://") {
            format!(
                "<a href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{}</a>",
                esc(&p.license_url),
                esc(&p.license)
            )
        } else {
            esc(&p.license)
        };
        t("wxLicense", lang).replace("{lic}", &lic_html)
    };
    // Fetch time in the destination's timezone (pre-formatted by the router); omitted when empty.
    let updated = if day.weather_updated.is_empty() {
        String::new()
    } else {
        t("wxUpdated", lang).replace("{time}", &esc(&day.weather_updated))
    };
    format!("<div class=\"weather-attribution\">{}{}{}{}</div>", t("wxAggregated", lang), linked, lic, updated)
}

/// Render the per-day weather strip: icon + description + temp range +
/// feels-like + rain%, followed by the clothing tips. Each piece is shown only
/// when present. The icon comes from the WMO code (`i18n::wmo_emoji`, a neutral
/// 🌡️ for a NULL/unmapped code); the description from [`weather_description`].
fn weather_strip(day: &Day, clothing_tips: &[ClothingTip], lang: &str) -> String {
    // No weather data at all → nothing.
    if !has_weather(day, lang) {
        return String::new();
    }
    let description = weather_description(day, lang);

    let mut strip = format!("<div class=\"weather\">{} ", wmo_emoji(day.weather_code));
    if !description.is_empty() {
        strip.push_str(&esc(description));
    }
    // temp range
    if let Some(range) = temp_range(day.temp_low_c, day.temp_high_c) {
        strip.push_str(&format!(" · {range}"));
    }
    // feels-like range
    if let Some(range) = temp_range(day.feels_like_low_c, day.feels_like_high_c) {
        strip.push_str(&format!(" · {} {range}", t("feelsLike", lang)));
    }
    // rain
    if let Some(rain) = day.precipitation_pct {
        strip.push_str(&format!(" · 💧{}%", rain.round() as i64));
    }
    strip.push_str("</div>");

    let tips = day_clothing(day, clothing_tips, lang);
    if !tips.is_empty() {
        let joined = tips.iter().map(|t| esc(t)).collect::<Vec<_>>().join(" · ");
        strip.push_str(&format!("<div class=\"weather-clothing\">{joined}</div>"));
    }
    strip
}

/// The plan page's collapsible 天氣總覽 / Weather overview: one row per MAIN
/// trip day (variants share their main day's date and carry no weather) with
/// date + weekday, icon + description, temp range, feels-like range, rain%, and
/// the day's clothing tips — the same values the day strips show — then, under
/// the table, the trip's packing summary ([`packing_summary`], same main days). A native
/// `<details open>` (works without JS; the page's collapse-memory script may
/// restore a reader's closed state) that starts OPEN, so nothing is hidden on load. A missing value is an em dash; when no day has
/// any weather the section renders nothing at all. Phones get one stacked block
/// per day (styles.css `.wx-table`), wider screens a table.
/// Stable ids of the two overview blocks: the element id the TOC links to and
/// the `data-block` key the collapse-memory script stores their state under.
pub const BLOCK_WEATHER: &str = "sec-weather";
pub const BLOCK_MEALS: &str = "sec-meals";
/// The 行程總綱 block (same id / `data-block` rule as the overviews).
pub const BLOCK_OUTLINE: &str = "sec-outline";

/// Display width of an outline activity name, in characters.
const OUTLINE_NAME_MAX_CHARS: usize = 40;

/// A bilingual 「中文｜English」 title (the part after the pipe has no CJK) in
/// the page's language; any other title stays whole (unescaped).
pub(crate) fn bilingual_half<'a>(title: &'a str, lang: &str) -> &'a str {
    let is_cjk = |c: char| matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{9FFF}');
    let title = title.trim();
    match title.split_once('｜') {
        Some((zh, en)) if !en.trim().is_empty() && !en.chars().any(is_cjk) => {
            if lang == "zh" { zh.trim() } else { en.trim() }
        }
        _ => title,
    }
}

/// The short name of an activity for the outline (unescaped); long names are cut.
fn outline_name(title: &str, lang: &str) -> String {
    let name = bilingual_half(title, lang);
    if name.chars().count() <= OUTLINE_NAME_MAX_CHARS {
        name.to_string()
    } else {
        let cut: String = name.chars().take(OUTLINE_NAME_MAX_CHARS).collect();
        format!("{}\u{2026}", cut.trim_end())
    }
}

/// The plan page's 行程總綱 / Trip outline (user request 2026-12-24): one row
/// per main day — date (a link to the day card), the day's theme, and every
/// activity of the day in itinerary order. A day with variants gets one row per
/// option, labelled like the meal overview. Skipped activities are left out.
/// No theme and no activity on any day → nothing at all.
pub fn trip_outline(days: &[Day], lang: &str) -> String {
    const DASH: &str = "\u{2014}";
    let theme_label = esc(t("outlineTheme", lang));
    let stops_label = esc(t("outlineStops", lang));
    let mut rows = String::new();
    let mut any = false;
    for main in days.iter().filter(|d| d.variant_of.is_none()) {
        let date = super::summary::date_with_weekday(&main.date, lang)
            .unwrap_or_else(|| tf("dayLabel", lang, &[("day", &main.day_number.to_string())]));
        for day in std::iter::once(main).chain(main.variants.iter()) {
            let option = if main.variants.is_empty() { "" } else { super::day_option_name(day, lang) };
            let label = if option.is_empty() {
                date.clone()
            } else {
                tf("dateOption", lang, &[("date", &date), ("label", option)])
            };
            let target = if day.variant_of.is_none() {
                day_block_id(day.day_number)
            } else {
                variant_block_id(day.day_number)
            };
            let theme = day_theme(day, lang);
            let stops: Vec<String> = day
                .sessions
                .iter()
                .flat_map(|s| &s.activities)
                .filter(|a| a.record_status != "skipped" && !a.title.trim().is_empty())
                .map(|a| format!("<li>{}</li>", esc(&outline_name(&a.title, lang))))
                .collect();
            any |= !theme.is_empty() || !stops.is_empty();
            let theme = if theme.is_empty() { DASH.to_string() } else { esc(theme) };
            let stops = if stops.is_empty() { DASH.to_string() } else { format!("<ul>{}</ul>", stops.concat()) };
            rows.push_str(&format!(
                "<tr><th scope=\"row\" class=\"ol-date\"><a href=\"#{target}\">{}</a></th>\
                 <td class=\"ol-theme\" data-label=\"{theme_label}\">{theme}</td>\
                 <td class=\"ol-stops\" data-label=\"{stops_label}\">{stops}</td></tr>",
                esc(&label),
            ));
        }
    }
    if !any {
        return String::new();
    }
    format!(
        "<details class=\"trip-outline\" id=\"{BLOCK_OUTLINE}\" data-block=\"{BLOCK_OUTLINE}\" open><summary><h2>{}</h2></summary>\
         <table class=\"outline-table\"><thead><tr><th scope=\"col\">{}</th><th scope=\"col\">{theme_label}</th>\
         <th scope=\"col\">{stops_label}</th></tr></thead><tbody>{rows}</tbody></table></details>",
        esc(t("tripOutline", lang)),
        esc(t("wxDate", lang)),
    )
}

/// The id (TOC target + `data-block` key) of a main day card.
pub fn day_block_id(day_number: i64) -> String {
    format!("day-{day_number}")
}

/// The element id of a day variant's `details.day-variant` (the 現在・接下來
/// card links to it; following the link opens it and its day card).
pub fn variant_block_id(day_number: i64) -> String {
    format!("variant-{day_number}")
}

/// The day's theme in the page language (ZH falls back to the EN theme).
pub fn day_theme<'a>(day: &'a Day, lang: &str) -> &'a str {
    if lang == "zh" && !day.theme_zh.is_empty() {
        &day.theme_zh
    } else {
        &day.theme
    }
}

pub fn weather_overview(days: &[Day], clothing_tips: &[ClothingTip], lang: &str) -> String {
    const DASH: &str = "\u{2014}";
    let main_days: Vec<&Day> = days.iter().filter(|d| d.variant_of.is_none()).collect();
    if !main_days.iter().any(|d| has_weather(d, lang)) {
        return String::new();
    }
    let temp_label = esc(t("wxTemp", lang));
    let feels_label = esc(t("feelsLike", lang));
    let rain_label = esc(t("wxRain", lang));
    let mut h = format!(
        "<details class=\"weather-overview\" id=\"{BLOCK_WEATHER}\" data-block=\"{BLOCK_WEATHER}\" open><summary><h2>{}</h2></summary>\
         <table class=\"wx-table\"><thead><tr><th scope=\"col\">{}</th><th scope=\"col\">{}</th>\
         <th scope=\"col\">{temp_label}</th><th scope=\"col\">{feels_label}</th>\
         <th scope=\"col\">{rain_label}</th><th scope=\"col\">{}</th></tr></thead><tbody>",
        esc(t("weatherOverview", lang)),
        esc(t("wxDate", lang)),
        esc(t("wxWeather", lang)),
        esc(t("wxWear", lang)),
    );
    for day in main_days.iter().copied() {
        let raw_date = match super::summary::date_with_weekday(&day.date, lang) {
            Some(d) => d,
            None if day.date.is_empty() => DASH.to_string(),
            None => day.date.clone(),
        };
        let unit = search_unit_attrs(Some(&format!("{} · {raw_date}", t("weatherOverview", lang))));
        let date = esc(&raw_date);
        let description = weather_description(day, lang);
        let description = if description.is_empty() {
            DASH.to_string()
        } else {
            esc(description)
        };
        let temp = temp_range(day.temp_low_c, day.temp_high_c).unwrap_or_else(|| DASH.into());
        let feels = temp_range(day.feels_like_low_c, day.feels_like_high_c)
            .unwrap_or_else(|| DASH.into());
        let rain = day
            .precipitation_pct
            .map(|r| format!("{}%", r.round() as i64))
            .unwrap_or_else(|| DASH.into());
        let tips = day_clothing(day, clothing_tips, lang);
        let wear = if tips.is_empty() {
            DASH.to_string()
        } else {
            tips.iter().map(|t| esc(t)).collect::<Vec<_>>().join(" · ")
        };
        h.push_str(&format!(
            "<tr{unit}><th scope=\"row\" class=\"wx-date\">{date}</th>\
             <td class=\"wx-desc\">{} {description}</td>\
             <td class=\"wx-temp\" data-label=\"{temp_label}\">{temp}</td>\
             <td class=\"wx-feels\" data-label=\"{feels_label}\">{feels}</td>\
             <td class=\"wx-rain\" data-label=\"{rain_label}\">{rain}</td>\
             <td class=\"wx-wear\">{wear}</td></tr>",
            wmo_emoji(day.weather_code),
        ));
    }
    h.push_str("</tbody></table>");
    h.push_str(&packing_summary(&main_days, clothing_tips, lang));
    h.push_str("</details>");
    h
}

/// The plan page's collapsible 用餐總覽 / Meal overview: one row per day per
/// session that has meals, in trip order — each main day's sessions
/// (morning → noon → afternoon → evening), then each of its variants' sessions.
/// Columns: date + weekday, session name, 主選 (the session's first meal in
/// sort_order), 備選 (every later meal, one per line; em dash when none). Cells
/// show [`session::meal_short`]'s 「料理｜店名」 form plus the day cards'
/// AI-recommended badge. A day with variants labels its rows with the day's
/// option name (「11/15（日）· 雨天方案」) and each variant's rows with its own
/// (「11/15（日）· 晴天方案」); a variant's meals are listed even when they
/// repeat the main day's — the table states what each plan has. Variants only
/// count nested under their main day (as the assembler builds them); a stray
/// top-level variant is skipped, like the weather overview does. A native
/// `<details open>` (no JS), the same pattern as [`weather_overview`]; no meals
/// anywhere → nothing at all. Phones get one stacked block per row
/// (styles.css `.meal-table`), wider screens a table.
pub fn meal_overview(days: &[Day], lang: &str) -> String {
    const DASH: &str = "\u{2014}";
    // Unescaped; the row escapes it as cell text and as its search label.
    let date_cell = |day: &Day, fallback_date: &str, option: &str| -> String {
        let raw = if day.date.is_empty() { fallback_date } else { &day.date };
        let date = match super::summary::date_with_weekday(raw, lang) {
            Some(d) => d,
            None if raw.is_empty() => DASH.to_string(),
            None => raw.to_string(),
        };
        if option.is_empty() {
            date
        } else {
            tf("dateOption", lang, &[("date", &date), ("label", option)])
        }
    };
    let meal_cell = |m: &crate::model::Meal| -> String {
        let short = session::meal_short(&m.text);
        let short = if short.is_empty() { DASH.to_string() } else { esc(&short) };
        format!("{short}{}", super::ai_rec_badge(&m.source, lang))
    };
    let main_label = esc(t("mealMain", lang));
    let backup_label = esc(t("mealBackup", lang));
    let mut rows = String::new();
    for main in days.iter().filter(|d| d.variant_of.is_none()) {
        let has_variants = !main.variants.is_empty();
        for day in std::iter::once(main).chain(main.variants.iter()) {
            let option = if has_variants {
                super::day_option_name(day, lang)
            } else {
                ""
            };
            for sess in day.sessions.iter().filter(|s| !s.meals.is_empty()) {
                let (main_meal, backup_meals, _) = session::split_meals(&sess.meals);
                let backups: Vec<String> = backup_meals.into_iter().map(meal_cell).collect();
                let backup = if backups.is_empty() {
                    DASH.to_string()
                } else {
                    backups.join("<br>")
                };
                let date = date_cell(day, &main.date, option);
                let session_name = session::session_label(&sess.session_type, lang);
                let part = if option.is_empty() {
                    session_name.to_string()
                } else {
                    format!("{option} · {session_name}")
                };
                let unit = search_unit_attrs(Some(&format!(
                    "{} · {}",
                    t("mealOverview", lang),
                    tf("dateOption", lang, &[("date", &date_cell(day, &main.date, "")), ("label", &part)])
                )));
                rows.push_str(&format!(
                    "<tr{unit}><th scope=\"row\" class=\"ml-date\">{}</th>\
                     <td class=\"ml-session\">{}</td>\
                     <td class=\"ml-main\" data-label=\"{main_label}\">{}</td>\
                     <td class=\"ml-backup\" data-label=\"{backup_label}\">{backup}</td></tr>",
                    esc(&date),
                    esc(session_name),
                    main_meal.map(meal_cell).unwrap_or_else(|| DASH.to_string()),
                ));
            }
        }
    }
    if rows.is_empty() {
        return String::new();
    }
    format!(
        "<details class=\"meal-overview\" id=\"{BLOCK_MEALS}\" data-block=\"{BLOCK_MEALS}\" open><summary><h2>{}</h2></summary>\
         <table class=\"meal-table\"><thead><tr><th scope=\"col\">{}</th><th scope=\"col\">{}</th>\
         <th scope=\"col\">{main_label}</th><th scope=\"col\">{backup_label}</th></tr></thead>\
         <tbody>{rows}</tbody></table></details>",
        esc(t("mealOverview", lang)),
        esc(t("wxDate", lang)),
        esc(t("mealSession", lang)),
    )
}

/// Icon for a route-segment travel mode.
fn mode_icon(mode: &str) -> &'static str {
    match mode {
        "driving" => "🚗",
        "walking" => "🚶",
        _ => "🚌", // transit + any unknown/default
    }
}

/// Render the per-day "今日路線" (today's route) block from door-to-door segments.
/// With `search_label`, each leg is a search unit (`data-search-unit`) under
/// that label; the now card's copy passes None so search never lists a leg twice.
/// `skipped` legs are omitted (the map drops them too); a `done` leg on a past
/// day — or earlier today than `clock` — carries the 實際 badge and its note.
pub(crate) fn render_route_block_at(segments: &[RouteSegment], lang: &str, search_label: Option<&str>, day_date: &str, clock: Option<&super::now::Clock>) -> String {
    if segments.iter().all(|s| s.record_status == "skipped") { return String::new(); }
    let heading = t("todaysRoute", lang);
    let mut h = String::new();
    h.push_str(&format!(
        "<div class=\"route-block\"><div class=\"route-heading\">{heading}</div>"
    ));
    let unit = search_unit_attrs(search_label);
    for seg in segments.iter().filter(|s| s.record_status != "skipped") {
        // `data-seg-order` (day_route_segments.sort_order) is the leg's stable
        // identity for `travel verify-site`'s record layer (no id column).
        h.push_str(&format!("<div class=\"route-seg\" data-seg-order=\"{}\"{unit}>", seg.sort_order));
        let past = clock.is_some_and(|c| day_date < c.date.as_str()
            || (day_date == c.date && super::now::parse_hhmm(&seg.start_time).is_some_and(|at| at < c.minutes)));
        h.push_str(&route_seg_inner(seg, lang, past));
        h.push_str("</div>");
    }
    h.push_str("</div>");
    h
}

/// ` data-search-unit data-search-label="…"` for a search unit (the 目錄 search
/// in the inline script lists these), or "" without a label.
pub(crate) fn search_unit_attrs(label: Option<&str>) -> String {
    match label {
        Some(l) => format!(" data-search-unit data-search-label=\"{}\"", esc(l)),
        None => String::new(),
    }
}

/// One route leg's content (mode icon, from → to, start time, duration, notes,
/// AI badge) — shared by the day card's 今日路線 and the 現在・接下來 card.
pub(crate) fn route_seg_inner(seg: &RouteSegment, lang: &str, past: bool) -> String {
    let mut h = String::new();
    h.push_str(&format!(
        "<span class=\"route-mode\">{}</span> ",
        mode_icon(&seg.mode)
    ));
    h.push_str(&format!(
        "{} → {}",
        esc(&seg.from_place),
        esc(&seg.to_place)
    ));
    if !seg.start_time.is_empty() {
        h.push_str(&format!(" · {}", esc(&seg.start_time)));
    }
    // NULL duration arrives as 0 — omit it rather than publish "~0 min".
    if seg.duration_min > 0 {
        h.push_str(&format!(
            " · {}",
            tf("aboutMinutes", lang, &[("n", &seg.duration_min.to_string())])
        ));
    }
    if !seg.notes.is_empty() {
        h.push_str(&format!(" · {}", render_activity_text(&seg.notes)));
    }
    h.push_str(&super::ai_rec_badge(&seg.source, lang));
    if past && seg.record_status == "done" { h.push_str(&format!(" <span class=\"record-badge\">{}</span>", esc(t("recDone", lang)))); }
    if past && !seg.record_note.is_empty() { h.push_str(&format!(" · <span class=\"record-note\">{}</span>", esc(&seg.record_note))); }
    h
}

/// The search label for a block of one day: 「11/15（日）· 上午」, with the
/// option name when the day has variants (「11/15（日）· 晴天行程 · 上午」).
pub(crate) fn day_search_label(day: &Day, with_option: bool, part: &str, lang: &str) -> String {
    let date = super::summary::date_with_weekday(&day.date, lang).unwrap_or_else(|| day.date.clone());
    let option = if with_option { super::day_option_name(day, lang) } else { "" };
    let label = if option.is_empty() {
        part.to_string()
    } else {
        format!("{option} · {part}")
    };
    if date.is_empty() {
        label
    } else {
        tf("dateOption", lang, &[("date", &date), ("label", &label)])
    }
}

#[cfg(test)]
pub fn render(
    day: &Day,
    plan_id: &str,
    lang: &str,
    map_version: Option<&str>,
    legend: &[super::map::LegendStop],
) -> String {
    let map_status = super::map::MapStatus {
        days: [(day.day_number, map_version.map(str::to_owned))]
            .into_iter()
            .collect(),
        legends: [(format!("day-{}.png", day.day_number), legend.to_vec())]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    render_with_logistics(day, plan_id, lang, &map_status, &[])
}

fn render_content(
    day: &Day,
    plan_id: &str,
    lang: &str,
    map_status: &super::map::MapStatus,
    clothing_tips: &[ClothingTip],
    option_label: Option<&str>,
    clock: Option<&super::now::Clock>,
) -> String {
    let mut h = format!("<div class=\"theme\">{}</div>", esc(day_theme(day, lang)));
    if option_label.is_none() {
        h.push_str(&weather_strip(day, clothing_tips, lang));
        h.push_str(&session_weather_line(day, lang));
        h.push_str(&weather_attribution_line(day, lang));
    }
    h.push_str("<div class=\"day-map-stack\">");
    let map_version = map_status
        .days
        .get(&day.day_number)
        .and_then(|v| v.as_deref());
    let logistics_version = map_status
        .day_logistics
        .get(&day.day_number)
        .and_then(|v| v.as_deref());
    let away_version = map_status
        .day_away
        .get(&day.day_number)
        .and_then(|v| v.as_deref());
    let legend = map_status.legend_for(&format!("day-{}.png", day.day_number));
    let logistics_legend =
        map_status.legend_for(&format!("day-{}-logistics.png", day.day_number));
    let away_legend = map_status.legend_for(&format!("day-{}-away.png", day.day_number));
    if let Some(label) = option_label {
        h.push_str(&super::map::variant_day_map_slot(
            plan_id,
            day.day_number,
            map_version,
            lang,
            legend,
            label,
        ));
        h.push_str(&super::map::variant_day_logistics_map_slot(
            plan_id,
            day.day_number,
            day.variant_of.unwrap_or(day.day_number),
            logistics_version,
            lang,
            logistics_legend,
            super::day_option_name(day, lang),
        ));
        h.push_str(&super::map::variant_day_away_map_slot(
            plan_id,
            day.day_number,
            day.variant_of.unwrap_or(day.day_number),
            away_version,
            lang,
            away_legend,
            super::day_option_name(day, lang),
        ));
    } else {
        h.push_str(&super::map::day_map_slot(
            plan_id,
            day.day_number,
            map_version,
            lang,
            legend,
        ));
        h.push_str(&super::map::day_logistics_map_slot(
            plan_id,
            day.day_number,
            logistics_version,
            lang,
            logistics_legend,
        ));
        h.push_str(&super::map::day_away_map_slot(
            plan_id,
            day.day_number,
            away_version,
            lang,
            away_legend,
        ));
    }
    h.push_str("</div>");
    if !day.landmarks.is_empty() {
        h.push_str(&render_landmarks(&day.landmarks, lang));
    }
    let with_option = option_label.is_some() || !day.variants.is_empty();
    if !day.route_segments.is_empty() {
        let label = day_search_label(day, with_option, t("todaysRoute", lang), lang);
        h.push_str(&render_route_block_at(&day.route_segments, lang, Some(&label), &day.date, clock));
    }
    for sess in &day.sessions {
        // skip wholly-empty sessions to avoid 4 empty boxes on a light day
        if !session::has_content(sess) {
            continue;
        }
        let label = day_search_label(day, with_option, session::session_label(&sess.session_type, lang), lang);
        h.push_str(&session::render_unit(sess, lang, Some(&label), Some(&session::session_anchor(day.day_number, &sess.session_type)), session::session_is_past(&day.date, sess, clock)));
        h.push_str(&super::map::stop_list(&sess.stops));
    }
    h
}

/// One day card with its map stack and any alternative plans for the same date.
pub fn render_with_logistics(
    day: &Day,
    plan_id: &str,
    lang: &str,
    map_status: &super::map::MapStatus,
    clothing_tips: &[ClothingTip],
) -> String {
    render_with_documents(day, plan_id, lang, map_status, clothing_tips, &[], None, CardOpen::Open)
}

/// How a main day card is served. Outside the trip every card is `Open` (the
/// page as it always was). During the trip (render/now.rs) today's card is
/// `Today` — open, marked `data-today` so the inline script opens it even over a
/// remembered collapsed state — and every other day is `Collapsed` (no `open`;
/// the script still restores a reader's remembered state for it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardOpen {
    Open,
    Today,
    Collapsed,
}

#[allow(clippy::too_many_arguments)]
pub fn render_with_documents(
    day: &Day,
    plan_id: &str,
    lang: &str,
    map_status: &super::map::MapStatus,
    clothing_tips: &[ClothingTip],
    documents: &[crate::model::PlanDocument],
    token: Option<&str>,
    open: CardOpen,
) -> String {
    render_with_documents_at(day, plan_id, lang, map_status, clothing_tips, documents, token, open, None)
}

#[allow(clippy::too_many_arguments)]
pub fn render_with_documents_at(
    day: &Day, plan_id: &str, lang: &str, map_status: &super::map::MapStatus,
    clothing_tips: &[ClothingTip], documents: &[crate::model::PlanDocument],
    token: Option<&str>, open: CardOpen, clock: Option<&super::now::Clock>,
) -> String {
    let mut h = String::new();
    // The card is one collapsible block (native <details open>): the heading is
    // its <summary>, everything else sits in .day-body (the desktop two-column
    // grid lives there, since a <details> cannot be the grid container).
    let block = day_block_id(day.day_number);
    let open_attr = match open {
        CardOpen::Open => " open",
        CardOpen::Today => " data-today open",
        CardOpen::Collapsed => "",
    };
    // The calendar date rides on the day card (spec §6 現在卡片小改): the
    // inline script finds "today's" card by date on a stale offline copy, where
    // `data-day` alone cannot say which day is now. Empty date → no attribute.
    let date_attr = if day.date.is_empty() {
        String::new()
    } else {
        format!(" data-date=\"{}\"", esc(&day.date))
    };
    h.push_str(&format!(
        "<section class=\"day day-{}\" data-day=\"{}\"{date_attr} id=\"{block}\"><details data-block=\"{block}\"{open_attr}>",
        esc(&day.day_type),
        day.day_number
    ));
    h.push_str(&format!(
        "<summary><h2>{}</h2></summary><div class=\"day-body\">",
        esc(&tf(
            "dayHeading",
            lang,
            &[("day", &day.day_number.to_string()), ("date", &day.date)],
        ))
    ));
    if !day.variants.is_empty() {
        h.push_str(&format!(
            "<span class=\"day-option-label\">{}</span>",
            esc(super::day_option_name(day, lang))
        ));
    }
    h.push_str(&super::summary::day_documents(
        documents,
        day.day_number,
        lang,
        token,
    ));
    h.push_str(&render_content(
        day,
        plan_id,
        lang,
        map_status,
        clothing_tips,
        None,
        clock,
    ));
    // Each variant is a native `<details>` that starts COLLAPSED (no `open`):
    // the main plan reads first, the alternative is one tap away.
    // `data-variant-day` (the variant's own day number) is its stable identity
    // for the page's collapse-memory script.
    for variant in &day.variants {
        let option_label = super::day_option_label(variant, day.day_number, lang);
        h.push_str(&format!(
            "<details class=\"day-variant\" id=\"{}\" data-variant-of=\"{}\" data-variant-day=\"{}\"><summary class=\"day-variant-summary\">{}</summary><div class=\"day-variant-body\">",
            variant_block_id(variant.day_number),
            day.day_number,
            variant.day_number,
            esc(&tf(
                "dayVariant",
                lang,
                &[("label", super::day_option_name(variant, lang))],
            ))
        ));
        h.push_str(&render_content(
            variant,
            plan_id,
            lang,
            map_status,
            clothing_tips,
            Some(&option_label),
            None,
        ));
        h.push_str("</div></details>");
    }
    h.push_str("</div></details></section>");
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Activity, Day, Meal, RouteSegment, Session};
    /// Build an Activity carrying only a display title (the common test case).
    fn act(title: &str) -> Activity {
        Activity {
            title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn day_card_carries_data_date() {
        // data-date (the calendar date, not the day number) is how the inline
        // script finds "today's" card on a stale offline copy (spec §6 現在卡片小改).
        let day = Day {
            day_number: 2,
            date: "2026-11-14".into(),
            day_type: "full".into(),
            ..Default::default()
        };
        let html = render_with_documents(
            &day,
            "p-1",
            "zh",
            &super::super::map::MapStatus::default(),
            &[],
            &[],
            None,
            CardOpen::Open,
        );
        assert!(html.contains("data-day=\"2\" data-date=\"2026-11-14\""), "{html}");
        // No date → the attribute is omitted entirely.
        let undated = Day { day_number: 2, day_type: "full".into(), ..Default::default() };
        let html2 = render_with_documents(
            &undated,
            "p-1",
            "zh",
            &super::super::map::MapStatus::default(),
            &[],
            &[],
            None,
            CardOpen::Open,
        );
        assert!(!html2.contains("data-date"), "{html2}");
    }

    #[test]
    fn no_variant_plan_html() {
        let day = Day {
            day_number: 2,
            date: "2026-11-14".into(),
            day_type: "full".into(),
            theme: "Kyoto highlights".into(),
            theme_zh: "京都巡禮".into(),
            weather_label: "Clear sky".into(),
            weather_code: Some(0),
            temp_low_c: Some(12.0),
            temp_high_c: Some(20.0),
            precipitation_pct: Some(10.0),
            landmarks: vec!["金閣寺".into()],
            route_segments: vec![RouteSegment {
                from_place: "旅社".into(),
                to_place: "金閣寺".into(),
                mode: "transit".into(),
                duration_min: 25,
                ..Default::default()
            }],
            sessions: vec![Session {
                session_type: "morning".into(),
                focus_zh: "寺院散策".into(),
                activities: vec![act("金閣寺參觀")],
                ..Default::default()
            }],
            ..Default::default()
        };
        let legend = [super::super::map::LegendStop {
            seq: 1,
            label: "金閣寺".into(),
            lat: 35.0394,
            lon: 135.7292,
            ..Default::default()
        }];
        let map_status = super::super::map::MapStatus {
            days: [(2, Some("day-v1".into()))].into_iter().collect(),
            day_logistics: [(2, Some("log-v1".into()))].into_iter().collect(),
            day_away: [(2, Some("away-v1".into()))].into_iter().collect(),
            legends: [
                ("day-2.png".into(), legend.to_vec()),
                ("day-2-logistics.png".into(), legend.to_vec()),
                ("day-2-away.png".into(), legend.to_vec()),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let html = render_with_logistics(
            &day,
            "kyoto-nov-2026",
            "zh",
            &map_status,
            &sample_tips(),
        );
        assert_eq!(
            html,
            "<section class=\"day day-full\" data-day=\"2\" data-date=\"2026-11-14\" id=\"day-2\"><details data-block=\"day-2\" open><summary><h2>第 2 天 · 2026-11-14</h2></summary><div class=\"day-body\"><div class=\"theme\">京都巡禮</div><div class=\"weather\">☀️ 晴 · 12–20°C · 💧10%</div><div class=\"weather-clothing\">👕 舒適20°C——長短袖皆可，早晚帶薄外套</div><div class=\"day-map-stack\"><figure class=\"map-frame\" data-map-key=\"day-2.png\"><img class=\"daymap\" alt=\"第 2 天路線\" src=\"/map/kyoto-nov-2026/day-2.png?v=dayv1\"><figcaption>第 2 天路線 <span class=\"map-attribution\">© <a href=\"https://www.openstreetmap.org/copyright\" target=\"_blank\" rel=\"noopener\">OpenStreetMap contributors</a></span></figcaption><ol class=\"map-legend\"><li><span class=\"leg-num\">1</span><a href=\"https://www.google.com/maps?q=35.0394,135.7292\" target=\"_blank\" rel=\"noopener\">金閣寺</a></li></ol></figure><figure class=\"map-frame map-frame--day-logistics\" data-map-key=\"day-2-logistics.png\"><img class=\"planmap planmap--inset\" alt=\"第 2 天・旅社來回\" src=\"/map/kyoto-nov-2026/day-2-logistics.png?v=logv1\"><figcaption>第 2 天・旅社來回 <span class=\"map-attribution\">© <a href=\"https://www.openstreetmap.org/copyright\" target=\"_blank\" rel=\"noopener\">OpenStreetMap contributors</a></span></figcaption><ol class=\"map-legend\"><li><span class=\"leg-num\">1</span><a href=\"https://www.google.com/maps?q=35.0394,135.7292\" target=\"_blank\" rel=\"noopener\">金閣寺</a></li></ol></figure><figure class=\"map-frame map-frame--day-logistics map-frame--day-away\" data-map-key=\"day-2-away.png\"><img class=\"planmap planmap--inset\" alt=\"第 2 天・本區以外的行程\" src=\"/map/kyoto-nov-2026/day-2-away.png?v=awayv1\"><figcaption>第 2 天・本區以外的行程 <span class=\"map-attribution\">© <a href=\"https://www.openstreetmap.org/copyright\" target=\"_blank\" rel=\"noopener\">OpenStreetMap contributors</a></span></figcaption><ol class=\"map-legend\"><li><span class=\"leg-num\">1</span><a href=\"https://www.google.com/maps?q=35.0394,135.7292\" target=\"_blank\" rel=\"noopener\">金閣寺</a></li></ol></figure></div><div class=\"day-landmarks\"><div class=\"landmarks-heading\">地圖景點</div><ul><li>金閣寺</li></ul></div><div class=\"route-block\"><div class=\"route-heading\">今日路線</div><div class=\"route-seg\" data-seg-order=\"0\" data-search-unit data-search-label=\"11/14（六）· 今日路線\"><span class=\"route-mode\">🚌</span> 旅社 → 金閣寺 · 約 25 分鐘</div></div><div class=\"session session-morning\" id=\"day-2-morning\" data-search-unit data-search-label=\"11/14（六）· 上午\"><div class=\"session-label\">上午</div><div class=\"session-focus\">寺院散策</div><div class=\"activity\">金閣寺參觀</div></div></div></details></section>"
        );
    }

    #[test]
    fn documents_render_in_main_day_card_but_never_in_variant_blocks() {
        let day = Day {
            day_number: 1,
            day_type: "arrival".into(),
            theme: "Main".into(),
            variants: vec![Day {
                day_number: 3,
                day_type: "arrival".into(),
                theme: "Variant".into(),
                variant_of: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        };
        let documents = vec![
            crate::model::PlanDocument {
                doc_key: "flight".into(),
                kind: "flight_eticket".into(),
                label: "Flight".into(),
                label_zh: "機票".into(),
                r2_key: "p-1/doc-flight.pdf".into(),
                days: vec![1],
                ..Default::default()
            },
            crate::model::PlanDocument {
                doc_key: "hotel".into(),
                kind: "hotel_voucher".into(),
                label: "Hotel".into(),
                label_zh: "住宿券".into(),
                r2_key: "p-1/doc-hotel.pdf".into(),
                days: vec![2],
                ..Default::default()
            },
        ];
        let html = render_with_documents(
            &day,
            "p-1",
            "en",
            &super::super::map::MapStatus::default(),
            &[],
            &documents,
            Some("t0k"),
            CardOpen::Open,
        );
        let main = html.split("<details class=\"day-variant\"").next().unwrap();
        let variant = html.split("<details class=\"day-variant\"").nth(1).unwrap();
        assert!(main.contains("data-doc=\"flight\""), "{main}");
        assert!(main.contains("href=\"/voucher/p-1/doc-flight.pdf?token=t0k\""));
        assert!(!main.contains("data-doc=\"hotel\""));
        assert!(!variant.contains("doc-link"), "{variant}");
        assert!(html.find("day-documents").unwrap() < html.find("<div class=\"theme\">Main</div>").unwrap());
    }

    #[test]
    fn no_mapped_documents_renders_no_day_document_block() {
        let day = Day { day_number: 1, ..Default::default() };
        let html = render_with_documents(
            &day,
            "p-1",
            "en",
            &super::super::map::MapStatus::default(),
            &[],
            &[],
            None,
            CardOpen::Open,
        );
        assert!(!html.contains("day-documents"));
    }

    #[test]
    fn renders_route_block() {
        let day = Day {
            day_number: 2,
            date: "2026-06-13".into(),
            day_type: "full".into(),
            route_segments: vec![RouteSegment {
                from_place: "HOTEL AZAT NAHA".into(),
                to_place: "波上宮".into(),
                mode: "driving".into(),
                duration_min: 12,
                notes: "".into(),
                start_time: "09:00".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "zh", None, &[]);
        assert!(html.contains("今日路線"));
        assert!(html.contains("HOTEL AZAT NAHA"));
        assert!(html.contains("波上宮"));
        assert!(html.contains("🚗"));
        assert!(html.contains("約 12 分鐘"), "{html}");
        let en = render(&day, "okinawa-2026", "en", None, &[]);
        assert!(en.contains("~12 min"), "{en}");
    }

    #[test]
    fn day_heading_follows_the_page_language() {
        let day = Day {
            day_number: 3,
            date: "2026-11-14".into(),
            day_type: "full".into(),
            ..Default::default()
        };
        let zh = render(&day, "kyoto-nov-2026", "zh", None, &[]);
        assert!(zh.contains("<h2>第 3 天 · 2026-11-14</h2>"), "{zh}");
        let en = render(&day, "kyoto-nov-2026", "en", None, &[]);
        assert!(en.contains("<h2>Day 3 · 2026-11-14</h2>"), "{en}");
    }

    #[test]
    fn route_leg_without_duration_omits_minutes() {
        let day = Day {
            day_number: 2,
            date: "2026-11-13".into(),
            day_type: "full".into(),
            route_segments: vec![RouteSegment {
                from_place: "大原".into(),
                to_place: "京都國際會館".into(),
                mode: "transit".into(),
                duration_min: 0,
                ..Default::default()
            }],
            ..Default::default()
        };
        let html = render(&day, "osaka-nov-2026", "zh", None, &[]);
        assert!(html.contains("京都國際會館"));
        assert!(!html.contains("0 分鐘"), "{html}");
    }

    #[test]
    fn ai_recommended_route_segment_renders_badge_en() {
        let day = Day {
            day_number: 2,
            date: "2026-06-13".into(),
            day_type: "full".into(),
            route_segments: vec![RouteSegment {
                from_place: "Hotel".into(),
                to_place: "Beach".into(),
                mode: "walking".into(),
                duration_min: 15,
                source: "ai_recommended".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "en", None, &[]);
        assert!(html.contains("ai-rec-badge"), "got: {html}");
        assert!(html.contains("AI-recommended (unconfirmed)"), "got: {html}");
    }

    #[test]
    fn day_landmarks_render_as_list() {
        let day = Day {
            day_number: 2,
            date: "2026-02-25".into(),
            day_type: "full".into(),
            landmarks: vec!["Kinkaku-ji Temple".into(), "Kitano Tenmangu Shrine".into()],
            ..Default::default()
        };
        let html = render(&day, "kyoto-2026", "en", None, &[]);
        assert!(html.contains("day-landmarks"));
        assert!(html.contains("Kinkaku-ji Temple"));
        assert!(html.contains("Kitano Tenmangu Shrine"));
    }

    #[test]
    fn no_landmarks_means_no_landmarks_block() {
        let day = Day {
            day_number: 1,
            date: "2026-02-24".into(),
            day_type: "arrival".into(),
            ..Default::default()
        };
        let html = render(&day, "kyoto-2026", "en", None, &[]);
        assert!(!html.contains("day-landmarks"));
    }

    #[test]
    fn route_note_embedded_map_url_becomes_labeled_link() {
        let day = Day {
            day_number: 1,
            date: "2026-06-12".into(),
            day_type: "arrival".into(),
            route_segments: vec![RouteSegment {
                from_place: "紅樹林".into(),
                to_place: "大園出國停車場第三停車場".into(),
                mode: "driving".into(),
                duration_min: 60,
                start_time: "04:00".into(),
                notes: "地址：桃園市大園區中山南路544號旁 Google Maps 導航：https://www.google.com/maps/dir/%E6%96%B0%E5%8C%97/%E6%A1%83%E5%9C%92".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "zh", None, &[]);
        assert!(html.contains("🗺️ Google Maps 導航"), "got: {html}");
        assert!(
            html.contains(
                "<a href=\"https://www.google.com/maps/dir/%E6%96%B0%E5%8C%97/%E6%A1%83%E5%9C%92\""
            ),
            "got: {html}"
        );
        assert!(
            !html.contains(">https://www.google.com/maps/dir/"),
            "got: {html}"
        );
    }

    #[test]
    fn renders_zh_theme_and_sessions() {
        let day = Day {
            day_number: 3,
            date: "2026-06-14".into(),
            day_type: "full".into(),
            theme_zh: "壺屋陶器街".into(),
            sessions: vec![Session {
                session_type: "noon".into(),
                meals: vec![Meal {
                    text: "Lunch".into(),
                    source: "confirmed".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "zh", None, &[]);
        assert!(html.contains("壺屋陶器街"));
        assert!(html.contains("中午"));
        assert!(html.contains("Lunch"));
    }
    #[test]
    fn empty_session_is_skipped() {
        let day = Day {
            day_number: 1,
            date: "2026-06-12".into(),
            day_type: "arrival".into(),
            sessions: vec![
                Session {
                    session_type: "morning".into(),
                    activities: vec![act("Arrive")],
                    ..Default::default()
                },
                Session {
                    session_type: "noon".into(),
                    ..Default::default()
                }, // empty → skipped
            ],
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "en", None, &[]);
        assert!(html.contains("Arrive"));
        // the empty noon session should NOT emit a session block
        assert!(!html.contains("session-noon"));
    }
    #[test]
    fn day_includes_day_map_image_when_available() {
        let day = Day {
            day_number: 2,
            date: "2026-06-13".into(),
            day_type: "full".into(),
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "en", Some("v1"), &[]);
        assert!(html.contains("/map/okinawa-2026/day-2.png"));
        assert!(html.contains("map-frame"));
    }

    #[test]
    fn day_map_renders_legend_under_map_when_available() {
        let day = Day {
            day_number: 2,
            date: "2026-06-13".into(),
            day_type: "full".into(),
            ..Default::default()
        };
        let legend = vec![super::super::map::LegendStop {
            seq: 1,
            label: "残波岬".into(),
            lat: 26.1286,
            lon: 127.7303,
            ..Default::default()
        }];
        let html = render(&day, "okinawa-2026", "zh", Some("v1"), &legend);
        assert!(html.contains("<ol class=\"map-legend\">"), "got: {html}");
        assert!(html.contains(">残波岬</a>"), "got: {html}");
        let map_pos = html.find("day-2.png").expect("day map");
        let legend_pos = html.find("map-legend").expect("legend");
        assert!(legend_pos > map_pos, "legend sits under the day map");
    }

    #[test]
    fn day_shows_missing_placeholder_when_map_unavailable() {
        let day = Day {
            day_number: 2,
            date: "2026-06-13".into(),
            day_type: "full".into(),
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "en", None, &[]);
        assert!(html.contains("map-missing"));
        assert!(!html.contains("src=\"/map"));
    }

    /// The clothing_tips rows as loaded into Turso (set-clothing-tip), in
    /// sort_order — the fixture the band-evaluation tests run against.
    fn sample_tips() -> Vec<ClothingTip> {
        let row = |kind: &str, threshold: Option<f64>, zh: &str, en: &str| ClothingTip {
            kind: kind.into(),
            threshold,
            text_zh: zh.into(),
            text_en: en.into(),
            ..Default::default()
        };
        vec![
            row("temp_low_max", Some(0.0), "🧣 早晚接近0°C——厚外套、圍巾、手套", "🧣 Near 0°C morning/evening—heavy coat, scarf, gloves"),
            row("temp_low_max", Some(5.0), "🧥 早晚{lo}°C——冬季外套+毛衣，下午可脫", "🧥 {lo}°C morning/evening—winter coat+sweater, lighter afternoon"),
            row("temp_low_max", Some(10.0), "🧥 早晚{lo}°C——外套+薄毛衣", "🧥 {lo}°C morning/evening—jacket+light sweater"),
            row("temp_high_max", Some(18.0), "🧥 涼爽{hi}°C——長袖+薄外套", "🧥 Cool {hi}°C—long sleeves + light jacket"),
            row("temp_high_max", Some(24.0), "👕 舒適{hi}°C——長短袖皆可，早晚帶薄外套", "👕 Mild {hi}°C—short or long sleeves, light layer for evening"),
            row("temp_high_max", Some(29.0), "👕 溫暖{hi}°C——透氣短袖、好走的鞋", "👕 Warm {hi}°C—breathable short sleeves, comfy shoes"),
            row("temp_else", None, "☀️ 炎熱{hi}°C——排汗短袖、防曬、帽子、多補水", "☀️ Hot {hi}°C—moisture-wicking tee, sun protection, hat, hydrate"),
            row("swing_min", Some(10.0), "☀️ 午後回暖到{hi}°C——穿脫方便的洋蔥式穿搭", "☀️ Warms to {hi}°C afternoon—layer for easy removal"),
            row("rain_min", Some(30.0), "☔ 帶傘（降雨機率高）", "☔ Bring umbrella (likely rain)"),
            row("rain_min", Some(15.0), "🌂 帶折疊傘備用", "🌂 Compact umbrella just in case"),
        ]
    }

    /// Day card rendered with the loaded clothing bands.
    fn render_tips(day: &Day, lang: &str) -> String {
        render_with_logistics(
            day,
            "okinawa-2026",
            lang,
            &super::super::map::MapStatus::default(),
            &sample_tips(),
        )
    }

    // ---- clothing_tip band evaluation (thresholds/order of the old TS clothingTip) ----
    #[test]
    fn clothing_bands_render_exact_text_with_rounded_temps() {
        let tips = clothing_tip(&sample_tips(), 3.4, 14.6, 31.0, "zh");
        assert_eq!(
            tips,
            vec![
                "🧥 早晚3°C——冬季外套+毛衣，下午可脫".to_string(),
                "☀️ 午後回暖到15°C——穿脫方便的洋蔥式穿搭".to_string(),
                "☔ 帶傘（降雨機率高）".to_string(),
            ]
        );
        let en = clothing_tip(&sample_tips(), 7.0, 12.0, 15.0, "en");
        assert_eq!(
            en,
            vec![
                "🧥 7°C morning/evening—jacket+light sweater".to_string(),
                "🌂 Compact umbrella just in case".to_string(),
            ]
        );
        // high <= 18 band once the low is above 10
        assert_eq!(clothing_tip(&sample_tips(), 11.0, 18.0, 0.0, "zh"), vec!["🧥 涼爽18°C——長袖+薄外套".to_string()]);
    }

    #[test]
    fn clothing_empty_table_renders_no_tips() {
        assert!(clothing_tip(&[], 26.0, 30.0, 73.0, "zh").is_empty());
        let day = Day {
            day_number: 3,
            date: "2026-06-14".into(),
            day_type: "full".into(),
            weather_label: "Rain".into(),
            temp_low_c: Some(26.0),
            temp_high_c: Some(30.0),
            precipitation_pct: Some(73.0),
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "zh", None, &[]);
        assert!(!html.contains("weather-clothing"), "got: {html}");
    }

    #[test]
    fn clothing_hot_rainy_day() {
        // high 30, low 26, rain 73 → 炎熱/防曬 AND 帶傘
        let tips = clothing_tip(&sample_tips(), 26.0, 30.0, 73.0, "zh");
        let joined = tips.join(" · ");
        assert!(joined.contains("炎熱"), "got: {joined}");
        assert!(joined.contains("防曬"), "got: {joined}");
        assert!(joined.contains("帶傘"), "got: {joined}");
    }

    #[test]
    fn clothing_mild_day_no_umbrella() {
        // high 22 → 舒適, rain 5 → no umbrella
        let tips = clothing_tip(&sample_tips(), 16.0, 22.0, 5.0, "zh");
        let joined = tips.join(" · ");
        assert!(joined.contains("舒適"), "got: {joined}");
        assert!(!joined.contains("帶傘"), "got: {joined}");
        assert!(!joined.contains("折疊傘"), "got: {joined}");
    }

    #[test]
    fn clothing_freezing_day() {
        let tips = clothing_tip(&sample_tips(), -1.0, 4.0, 0.0, "zh");
        assert!(tips[0].contains("接近0"), "got: {:?}", tips);
    }

    #[test]
    fn clothing_swing_adds_onion_layer() {
        // high 25, low 12 → swing >= 10 → 洋蔥式
        let tips = clothing_tip(&sample_tips(), 12.0, 25.0, 0.0, "zh");
        let joined = tips.join(" · ");
        assert!(joined.contains("洋蔥式"), "got: {joined}");
    }

    #[test]
    fn clothing_moderate_rain_compact_umbrella() {
        let tips = clothing_tip(&sample_tips(), 16.0, 22.0, 20.0, "zh");
        let joined = tips.join(" · ");
        assert!(joined.contains("折疊傘"), "got: {joined}");
        assert!(!joined.contains("帶傘"), "got: {joined}");
    }

    #[test]
    fn clothing_en_hot() {
        let tips = clothing_tip(&sample_tips(), 26.0, 30.0, 73.0, "en");
        let joined = tips.join(" · ");
        assert!(joined.contains("Hot"), "got: {joined}");
        assert!(joined.contains("Bring umbrella"), "got: {joined}");
    }

    #[test]
    fn session_weather_line_formats_zh_and_en_and_hides_zero_values() {
        let sw = |s: &str, code, mm, max| SessionWeather {
            session: s.into(),
            weather_code: code,
            precip_mm: mm,
            precip_max_mm_h: max,
        };
        let day = Day {
            session_weather: vec![
                sw("morning", 61, 2.0, 0.8),
                sw("noon", 63, 9.0, 5.0),
                sw("afternoon", 61, 6.4, 0.9),
                sw("evening", 3, 0.0, 0.0),
            ],
            ..Default::default()
        };
        let zh = session_weather_line(&day, "zh");
        assert!(zh.starts_with("<div class=\"weather-sessions\">"), "{zh}");
        let text: String = {
            let mut o = String::new();
            let mut in_tag = false;
            for c in zh.chars() {
                match c { '<' => in_tag = true, '>' => in_tag = false, _ if !in_tag => o.push(c), _ => {} }
            }
            o
        };
        assert_eq!(text, "上午 小雨 2mm／中午 中雨 9mm（最大 5mm/h）／下午 小雨 6.4mm／晚上 陰");
        let en = session_weather_line(&day, "en");
        assert!(en.contains("Morning Slight rain 2mm"), "{en}");
        assert!(en.contains("Noon Moderate rain 9mm (max 5mm/h)"), "{en}");
        // no rows, or unmapped code -> nothing
        assert_eq!(session_weather_line(&Day::default(), "zh"), "");
        let odd = Day { session_weather: vec![sw("morning", 123, 1.0, 1.0)], ..Default::default() };
        assert_eq!(session_weather_line(&odd, "zh"), "");
    }


    #[test]
    fn weather_attribution_line_renders_escaped_link_and_tolerates_unknown() {
        let day = Day {
            weather_provider: Some(crate::model::WeatherProvider {
                provider_id: "open_meteo".into(),
                name_zh: "Open-Meteo".into(),
                name_en: "Open<Meteo>".into(),
                attribution_url: "https://open-meteo.com/?a=1&b=2".into(),
                license: "CC BY 4.0".into(),
                license_url: String::new(),
            }),
            ..Default::default()
        };
        let zh = weather_attribution_line(&day, "zh");
        assert!(zh.contains("天氣資料（經時段彙整）：<a href=\"https://open-meteo.com/?a=1&amp;b=2\""), "{zh}");
        assert!(zh.contains(">Open-Meteo</a>（CC BY 4.0）</div>"), "{zh}");
        let en = weather_attribution_line(&day, "en");
        assert!(en.contains("Weather data (aggregated): <a") && en.contains("Open&lt;Meteo&gt;</a> (CC BY 4.0)"), "{en}");
        // fetch time from the router-formatted stamp; empty -> time omitted
        let mut stamped = Day { weather_provider: day.weather_provider, ..Default::default() };
        stamped.weather_updated = "11/15 08:39".into();
        let zh = weather_attribution_line(&stamped, "zh");
        assert!(zh.ends_with("（CC BY 4.0） · 更新 11/15 08:39</div>"), "{zh}");
        let en = weather_attribution_line(&stamped, "en");
        assert!(en.ends_with("(CC BY 4.0) · updated 11/15 08:39</div>"), "{en}");
        stamped.weather_updated = String::new();
        assert!(!weather_attribution_line(&stamped, "en").contains("updated"));
        assert!(!weather_attribution_line(&stamped, "zh").contains("更新"));
        let day = stamped;
        // unknown provider id (no row) -> nothing, no panic
        assert_eq!(weather_attribution_line(&Day::default(), "zh"), "");
        // non-http url -> plain text, never a link
        let mut bad = day;
        bad.weather_provider.as_mut().unwrap().attribution_url = "javascript:alert(1)".into();
        assert!(!weather_attribution_line(&bad, "zh").contains("<a "));
    }

    #[test]
    fn provider_line_links_license_when_url_present() {
        // CC BY 4.0 requires naming the modification — the prefix says aggregated,
        // and the licence itself links to its terms when the provider row has one.
        let day = Day {
            weather_provider: Some(crate::model::WeatherProvider {
                provider_id: "open_meteo".into(),
                name_zh: "Open-Meteo".into(),
                name_en: "Open-Meteo".into(),
                attribution_url: "https://open-meteo.com/".into(),
                license: "CC BY 4.0".into(),
                license_url: "https://creativecommons.org/licenses/by/4.0/".into(),
            }),
            ..Default::default()
        };
        let zh = weather_attribution_line(&day, "zh");
        assert!(zh.contains("經時段彙整"), "{zh}");
        assert!(zh.contains("<a href=\"https://creativecommons.org/licenses/by/4.0/\""), "{zh}");
        assert!(zh.contains(">CC BY 4.0</a>"), "{zh}");
        let en = weather_attribution_line(&day, "en");
        assert!(en.contains("Weather data (aggregated): "), "{en}");
        assert!(en.contains(">CC BY 4.0</a>"), "{en}");
    }

    #[test]
    fn provider_line_plain_license_when_url_empty() {
        let day = Day {
            weather_provider: Some(crate::model::WeatherProvider {
                provider_id: "open_meteo".into(),
                name_zh: "Open-Meteo".into(),
                name_en: "Open-Meteo".into(),
                attribution_url: "https://open-meteo.com/".into(),
                license: "CC BY 4.0".into(),
                license_url: String::new(),
            }),
            ..Default::default()
        };
        let zh = weather_attribution_line(&day, "zh");
        assert!(zh.contains("（CC BY 4.0）"), "{zh}");
        assert!(!zh.contains(">CC BY 4.0</a>"), "{zh}");
        // A non-http(s) licence URL is data noise, never a link.
        let mut bad = day;
        bad.weather_provider.as_mut().unwrap().license_url = "javascript:alert(1)".into();
        assert!(!weather_attribution_line(&bad, "zh").contains("<a href=\"javascript"), "{bad:?}");
    }

    // ---- weather strip ----
    #[test]
    fn weather_strip_shows_feels_like_and_rain() {
        let day = Day {
            day_number: 3,
            date: "2026-06-14".into(),
            day_type: "full".into(),
            weather_label: "Cloudy".into(),
            temp_low_c: Some(26.0),
            temp_high_c: Some(30.0),
            precipitation_pct: Some(73.0),
            feels_like_low_c: Some(28.0),
            feels_like_high_c: Some(34.0),
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "zh", None, &[]);
        assert!(html.contains("體感"), "got: {html}");
        assert!(html.contains("💧73%"), "got: {html}");
        assert!(html.contains("26\u{2013}30°C"), "got: {html}"); // en-dash range
    }

    #[test]
    fn weather_strip_hot_rainy_renders_clothing() {
        let day = Day {
            day_number: 3,
            date: "2026-06-14".into(),
            day_type: "full".into(),
            weather_label: "Rain".into(),
            temp_low_c: Some(26.0),
            temp_high_c: Some(30.0),
            precipitation_pct: Some(73.0),
            ..Default::default()
        };
        let html = render_tips(&day, "zh");
        assert!(html.contains("weather-clothing"), "got: {html}");
        assert!(html.contains("炎熱"), "got: {html}");
        assert!(html.contains("帶傘"), "got: {html}");
    }

    #[test]
    fn weather_strip_mild_no_umbrella() {
        let day = Day {
            day_number: 3,
            date: "2026-06-14".into(),
            day_type: "full".into(),
            weather_label: "Clear".into(),
            temp_low_c: Some(16.0),
            temp_high_c: Some(22.0),
            precipitation_pct: Some(5.0),
            ..Default::default()
        };
        let html = render_tips(&day, "zh");
        assert!(html.contains("舒適"), "got: {html}");
        assert!(!html.contains("帶傘"), "got: {html}");
    }

    #[test]
    fn weather_strip_uses_feels_like_for_clothing_when_present() {
        // Actual high 28 (would be 溫暖), but feels-like 34 → should pick 炎熱.
        let day = Day {
            day_number: 3,
            date: "2026-06-14".into(),
            day_type: "full".into(),
            weather_label: "Humid".into(),
            temp_low_c: Some(25.0),
            temp_high_c: Some(28.0),
            precipitation_pct: Some(0.0),
            feels_like_low_c: Some(27.0),
            feels_like_high_c: Some(34.0),
            ..Default::default()
        };
        let html = render_tips(&day, "zh");
        assert!(
            html.contains("炎熱"),
            "expected feels-like-driven 炎熱, got: {html}"
        );
    }

    #[test]
    fn weather_strip_zh_renders_chinese_for_mapped_code() {
        let day = Day {
            day_number: 2,
            date: "2026-11-14".into(),
            day_type: "full".into(),
            weather_label: "Moderate rain showers".into(),
            weather_code: Some(81),
            temp_low_c: Some(13.0),
            temp_high_c: Some(18.0),
            precipitation_pct: Some(94.0),
            feels_like_low_c: Some(13.0),
            feels_like_high_c: Some(19.0),
            ..Default::default()
        };
        let html = render(&day, "kyoto-nov-2026", "zh", None, &[]);
        assert!(
            html.contains(
                "<div class=\"weather\">🌧️ 陣雨 · 13\u{2013}18°C · 體感 13\u{2013}19°C · 💧94%</div>"
            ),
            "got: {html}"
        );
        assert!(!html.contains("Moderate rain showers"), "got: {html}");
    }

    #[test]
    fn weather_strip_en_renders_english_for_mapped_code() {
        let day = Day {
            day_number: 2,
            date: "2026-11-14".into(),
            day_type: "full".into(),
            weather_label: "Foggy".into(),
            weather_code: Some(45),
            temp_low_c: Some(10.0),
            temp_high_c: Some(20.0),
            ..Default::default()
        };
        let html = render(&day, "kyoto-nov-2026", "en", None, &[]);
        assert!(
            html.contains("<div class=\"weather\">🌫️ Foggy · 10\u{2013}20°C</div>"),
            "got: {html}"
        );
        let zh = render(&day, "kyoto-nov-2026", "zh", None, &[]);
        assert!(
            zh.contains("<div class=\"weather\">🌫️ 霧 · 10\u{2013}20°C</div>"),
            "got: {zh}"
        );
    }

    #[test]
    fn weather_strip_falls_back_to_stored_label_for_null_or_unmapped_code() {
        // NULL code → stored label, both languages.
        let null_code = Day {
            day_number: 1,
            date: "2026-11-13".into(),
            day_type: "full".into(),
            weather_label: "Partly sunny".into(),
            weather_code: None,
            temp_low_c: Some(12.0),
            temp_high_c: Some(19.0),
            ..Default::default()
        };
        for lang in ["zh", "en"] {
            let html = render(&null_code, "kyoto-nov-2026", lang, None, &[]);
            assert!(
                html.contains("<div class=\"weather\">🌡️ Partly sunny · 12\u{2013}19°C</div>"),
                "{lang}: {html}"
            );
        }
        // Unmapped code → stored label as-is (it is data), both languages.
        let unmapped = Day {
            weather_label: "WMO 123".into(),
            weather_code: Some(123),
            ..null_code
        };
        for lang in ["zh", "en"] {
            let html = render(&unmapped, "kyoto-nov-2026", lang, None, &[]);
            assert!(
                html.contains("<div class=\"weather\">🌡️ WMO 123 · 12\u{2013}19°C</div>"),
                "{lang}: {html}"
            );
        }
    }

    #[test]
    fn weather_strip_only_label_when_no_temps() {
        let day = Day {
            day_number: 1,
            date: "2026-06-12".into(),
            day_type: "arrival".into(),
            weather_label: "Sunny".into(),
            ..Default::default()
        };
        let html = render(&day, "okinawa-2026", "zh", None, &[]);
        assert!(html.contains("Sunny"), "got: {html}");
        assert!(!html.contains("體感"), "got: {html}");
        assert!(!html.contains("weather-clothing"), "got: {html}");
    }

    // ---- weather overview ----
    fn overview_day() -> Day {
        Day {
            day_number: 2,
            date: "2026-11-14".into(), // a Saturday
            day_type: "full".into(),
            weather_label: "Moderate rain showers".into(),
            weather_code: Some(81),
            temp_low_c: Some(13.2),
            temp_high_c: Some(17.6),
            precipitation_pct: Some(94.0),
            feels_like_low_c: Some(13.0),
            feels_like_high_c: Some(19.0),
            ..Default::default()
        }
    }

    #[test]
    fn weather_overview_zh_renders_open_details_and_a_full_row() {
        let html = weather_overview(&[overview_day()], &sample_tips(), "zh");
        assert!(
            html.starts_with(
                "<details class=\"weather-overview\" id=\"sec-weather\" data-block=\"sec-weather\" open><summary><h2>天氣總覽</h2></summary>\
                 <table class=\"wx-table\"><thead><tr><th scope=\"col\">日期</th><th scope=\"col\">天氣</th>\
                 <th scope=\"col\">氣溫</th><th scope=\"col\">體感</th><th scope=\"col\">降雨機率</th>\
                 <th scope=\"col\">穿著建議</th></tr></thead><tbody>"
            ),
            "got: {html}"
        );
        // Clothing uses the feels-like pair (13/19) and rain 94% — the same
        // lines the day strip prints.
        assert!(
            html.contains(
                "<tr data-search-unit data-search-label=\"天氣總覽 · 11/14（六）\"><th scope=\"row\" class=\"wx-date\">11/14（六）</th>\
                 <td class=\"wx-desc\">\u{1F327}\u{FE0F} 陣雨</td>\
                 <td class=\"wx-temp\" data-label=\"氣溫\">13\u{2013}18°C</td>\
                 <td class=\"wx-feels\" data-label=\"體感\">13\u{2013}19°C</td>\
                 <td class=\"wx-rain\" data-label=\"降雨機率\">94%</td>\
                 <td class=\"wx-wear\">👕 舒適19°C——長短袖皆可，早晚帶薄外套 · ☔ 帶傘（降雨機率高）</td></tr>"
            ),
            "got: {html}"
        );
        assert!(html.ends_with("</tbody></table></details>"), "got: {html}");
        assert!(!html.contains("Moderate rain showers"), "got: {html}");
    }

    #[test]
    fn weather_overview_en_renders_english_chrome_and_row() {
        let html = weather_overview(&[overview_day()], &sample_tips(), "en");
        assert!(html.contains("<summary><h2>Weather overview</h2></summary>"), "got: {html}");
        assert!(html.contains("<th scope=\"col\">What to wear</th>"), "got: {html}");
        assert!(
            html.contains(
                "<tr data-search-unit data-search-label=\"Weather overview · Sat 11/14\"><th scope=\"row\" class=\"wx-date\">Sat 11/14</th>\
                 <td class=\"wx-desc\">\u{1F327}\u{FE0F} Moderate rain showers</td>\
                 <td class=\"wx-temp\" data-label=\"Temp\">13\u{2013}18°C</td>\
                 <td class=\"wx-feels\" data-label=\"Feels\">13\u{2013}19°C</td>\
                 <td class=\"wx-rain\" data-label=\"Rain\">94%</td>\
                 <td class=\"wx-wear\">👕 Mild 19°C—short or long sleeves, light layer for evening · ☔ Bring umbrella (likely rain)</td></tr>"
            ),
            "got: {html}"
        );
        assert!(!html.contains("陣雨") && !html.contains("天氣總覽"), "got: {html}");
    }

    #[test]
    fn weather_overview_skips_variant_days() {
        let variant = Day {
            day_number: 3,
            date: "2026-11-14".into(),
            variant_of: Some(2),
            weather_label: "variant weather must not render".into(),
            temp_low_c: Some(1.0),
            temp_high_c: Some(2.0),
            ..Default::default()
        };
        let main = Day {
            variants: vec![Day { ..variant }],
            ..overview_day()
        };
        // A variant reaching the top-level list (the assembler nests them) is
        // skipped too: one row, for the main day only.
        let stray = Day {
            day_number: 4,
            date: "2026-11-14".into(),
            variant_of: Some(2),
            weather_label: "variant weather must not render".into(),
            ..Default::default()
        };
        let html = weather_overview(&[main, stray], &sample_tips(), "zh");
        assert_eq!(html.matches("scope=\"row\"").count(), 1, "got: {html}");
        assert!(!html.contains("variant weather must not render"), "got: {html}");
        assert!(!html.contains("1\u{2013}2°C"), "got: {html}");
    }

    #[test]
    fn weather_overview_renders_em_dash_for_missing_values() {
        // Day 2 has only a stored label (NULL code, no temps, no rain): the
        // neutral icon + label, and a dash for every number and the clothing
        // (no temperature pair → no band). Day 3 has nothing at all, and its
        // date does not parse (shown as-is, escaped); day 4 has no date.
        let label_only = Day {
            day_number: 2,
            date: "2026-11-15".into(),
            weather_label: "Partly <sunny>".into(),
            ..Default::default()
        };
        let nothing = Day {
            day_number: 3,
            date: "TBD<".into(),
            ..Default::default()
        };
        let no_date = Day { day_number: 4, ..Default::default() };
        let html = weather_overview(
            &[overview_day(), label_only, nothing, no_date],
            &sample_tips(),
            "zh",
        );
        assert_eq!(html.matches("scope=\"row\"").count(), 4, "got: {html}");
        assert!(
            html.contains(
                "<tr data-search-unit data-search-label=\"天氣總覽 · 11/15（日）\"><th scope=\"row\" class=\"wx-date\">11/15（日）</th>\
                 <td class=\"wx-desc\">\u{1F321}\u{FE0F} Partly &lt;sunny&gt;</td>\
                 <td class=\"wx-temp\" data-label=\"氣溫\">\u{2014}</td>\
                 <td class=\"wx-feels\" data-label=\"體感\">\u{2014}</td>\
                 <td class=\"wx-rain\" data-label=\"降雨機率\">\u{2014}</td>\
                 <td class=\"wx-wear\">\u{2014}</td></tr>"
            ),
            "got: {html}"
        );
        assert!(
            html.contains(
                "<tr data-search-unit data-search-label=\"天氣總覽 · TBD&lt;\"><th scope=\"row\" class=\"wx-date\">TBD&lt;</th>\
                 <td class=\"wx-desc\">\u{1F321}\u{FE0F} \u{2014}</td>"
            ),
            "got: {html}"
        );
        assert!(
            html.contains("<tr data-search-unit data-search-label=\"天氣總覽 · \u{2014}\"><th scope=\"row\" class=\"wx-date\">\u{2014}</th>"),
            "got: {html}"
        );
        assert!(!html.contains("Partly <sunny>"), "got: {html}");
    }

    #[test]
    fn weather_overview_renders_nothing_without_any_weather() {
        // A day with neither a code/label nor any number, and only variants
        // (nested and stray) carrying weather: nothing at all — variants are
        // skipped, and the section has no row worth showing.
        let days = || {
            vec![
                Day {
                    day_number: 1,
                    date: "2026-11-13".into(),
                    ..Default::default()
                },
                Day {
                    day_number: 2,
                    date: "2026-11-14".into(),
                    variants: vec![Day { variant_of: Some(2), ..overview_day() }],
                    ..Default::default()
                },
                Day { day_number: 3, variant_of: Some(2), ..overview_day() },
            ]
        };
        for lang in ["zh", "en"] {
            assert_eq!(weather_overview(&[], &sample_tips(), lang), "", "{lang}");
            assert_eq!(weather_overview(&days(), &sample_tips(), lang), "", "{lang}");
        }
    }

    #[test]
    fn trip_record_all_meals_skipped_shows_none() {
        let meal = Meal { text: "Skipped cafe".into(), record_status: "skipped".into(), ..Default::default() };
        let day = Day { date: "2026-11-16".into(), sessions: vec![Session { session_type: "noon".into(), meals: vec![meal], ..Default::default() }], ..Default::default() };
        let html = meal_overview(&[day], "en");
        assert!(html.contains("class=\"ml-main\" data-label=\"Main pick\">—"), "{html}");
        assert!(!html.contains("Skipped cafe"));
    }
    #[test]
    fn trip_record_skipped_leg_hidden_and_done_has_badge_and_note() {
        let skipped = RouteSegment { from_place: "Hidden".into(), record_status: "skipped".into(), ..Default::default() };
        let done = RouteSegment { from_place: "Seen".into(), start_time: "09:00".into(), record_status: "done".into(), record_note: "<safe>".into(), ..Default::default() };
        let segments = [skipped, done];
        let clock = crate::render::now::Clock { date: "2026-11-16".into(), minutes: 600, pinned: true };
        let html = render_route_block_at(&segments, "en", None, "2026-11-16", Some(&clock));
        assert!(!html.contains("Hidden"));
        assert!(html.contains("Actual"));
        assert!(html.contains("&lt;safe&gt;"));
        // verify-site's record layer finds the leg's record note in its own element.
        assert!(html.contains("<span class=\"record-note\">&lt;safe&gt;</span>"), "{html}");
        let future = render_route_block_at(&segments, "en", None, "2026-11-17", Some(&clock));
        assert!(!future.contains("Actual"), "{future}");
    }

    #[test]
    fn route_legs_carry_their_sort_order() {
        // `travel verify-site`'s record layer matches day_route_segments rows to
        // the route block by data-seg-order (the table has no id column).
        let segments = [
            RouteSegment { from_place: "A".into(), to_place: "B".into(), sort_order: 0, ..Default::default() },
            RouteSegment { from_place: "B".into(), to_place: "C".into(), sort_order: 3, ..Default::default() },
        ];
        let html = render_route_block_at(&segments, "en", Some("x · route"), "2026-11-16", None);
        assert!(html.contains("<div class=\"route-seg\" data-seg-order=\"0\" data-search-unit"), "{html}");
        assert!(html.contains("data-seg-order=\"3\""), "{html}");
    }

    // ---- meal overview ----
    fn ml(text: &str, source: &str) -> Meal {
        Meal { text: text.into(), source: source.into(), ..Default::default() }
    }

    /// The four canonical sessions; `meals` maps a session type to its meals.
    fn meal_sessions(meals: Vec<(&str, Vec<Meal>)>) -> Vec<Session> {
        crate::model::SESSION_ORDER
            .iter()
            .map(|&st| Session {
                session_type: st.into(),
                meals: meals
                    .iter()
                    .find(|(t, _)| *t == st)
                    .map(|(_, m)| m.clone())
                    .unwrap_or_default(),
                ..Default::default()
            })
            .collect()
    }

    const KANEYO: &str = "主選：鰻魚飯｜京極かねよ：新京極六角，排隊約 20 分；招牌錦糸丼｜map:京極かねよ";
    const PEACH: &str = "去程午餐｜樂桃不含機上餐；機場先買便當";

    fn meal_day() -> Day {
        Day {
            day_number: 2,
            date: "2026-11-14".into(), // a Saturday
            sessions: meal_sessions(vec![
                ("noon", vec![ml(PEACH, "confirmed")]),
                (
                    "evening",
                    vec![
                        ml(KANEYO, "confirmed"),
                        ml("備選：親子丼｜鳥岩樓：西陣｜map:鳥岩樓", "ai_recommended"),
                        ml("Ramen & <gyoza> at the station food court near the hotel", "confirmed"),
                    ],
                ),
            ]),
            ..Default::default()
        }
    }

    #[test]
    fn meal_overview_zh_renders_open_details_and_short_rows() {
        let html = meal_overview(&[meal_day()], "zh");
        assert!(
            html.starts_with(
                "<details class=\"meal-overview\" id=\"sec-meals\" data-block=\"sec-meals\" open><summary><h2>用餐總覽</h2></summary>\
                 <table class=\"meal-table\"><thead><tr><th scope=\"col\">日期</th>\
                 <th scope=\"col\">餐別</th><th scope=\"col\">主選</th><th scope=\"col\">備選</th>\
                 </tr></thead><tbody>"
            ),
            "got: {html}"
        );
        // Noon: a single meal → its short form, no backup (em dash).
        assert!(
            html.contains(
                "<tr data-search-unit data-search-label=\"用餐總覽 · 11/14（六）· 中午\"><th scope=\"row\" class=\"ml-date\">11/14（六）</th>\
                 <td class=\"ml-session\">中午</td>\
                 <td class=\"ml-main\" data-label=\"主選\">去程午餐｜樂桃不含機上餐</td>\
                 <td class=\"ml-backup\" data-label=\"備選\">\u{2014}</td></tr>"
            ),
            "got: {html}"
        );
        // Evening: sort_order 0 is 主選; 1 and 2 are both 備選, one per line,
        // the AI-recommended one carrying the day cards' badge, the free-text
        // one cut to 30 characters (escaped).
        assert!(
            html.contains(
                "<tr data-search-unit data-search-label=\"用餐總覽 · 11/14（六）· 晚上\"><th scope=\"row\" class=\"ml-date\">11/14（六）</th>\
                 <td class=\"ml-session\">晚上</td>\
                 <td class=\"ml-main\" data-label=\"主選\">鰻魚飯｜京極かねよ</td>\
                 <td class=\"ml-backup\" data-label=\"備選\">親子丼｜鳥岩樓\
                 <span class=\"ai-rec-badge\">🤖 建議（未確認）</span>\
                 <br>Ramen &amp; &lt;gyoza&gt; at the station\u{2026}</td></tr>"
            ),
            "got: {html}"
        );
        assert!(html.ends_with("</tbody></table></details>"), "got: {html}");
        // The pin, the role prefix and the detail tail never reach the table.
        for raw in ["map:", "主選：", "新京極六角", "機場先買便當"] {
            assert!(!html.contains(raw), "{raw} leaked; got: {html}");
        }
    }

    #[test]
    fn meal_overview_en_renders_english_chrome() {
        let html = meal_overview(&[meal_day()], "en");
        assert!(html.contains("<summary><h2>Meal overview</h2></summary>"), "got: {html}");
        assert!(
            html.contains(
                "<th scope=\"col\">Date</th><th scope=\"col\">Meal</th>\
                 <th scope=\"col\">Main pick</th><th scope=\"col\">Backup</th>"
            ),
            "got: {html}"
        );
        assert!(
            html.contains(
                "<tr data-search-unit data-search-label=\"Meal overview · Sat 11/14 · Evening\"><th scope=\"row\" class=\"ml-date\">Sat 11/14</th>\
                 <td class=\"ml-session\">Evening</td>\
                 <td class=\"ml-main\" data-label=\"Main pick\">鰻魚飯｜京極かねよ</td>\
                 <td class=\"ml-backup\" data-label=\"Backup\">親子丼｜鳥岩樓\
                 <span class=\"ai-rec-badge\">🤖 AI-recommended (unconfirmed)</span>"
            ),
            "got: {html}"
        );
        for zh in ["用餐總覽", "餐別", "晚上", "（六）", "建議（未確認）"] {
            assert!(!html.contains(zh), "{zh} in EN page; got: {html}");
        }
    }

    #[test]
    fn meal_overview_rows_follow_day_then_session_order() {
        let day1 = Day {
            day_number: 1,
            date: "2026-11-13".into(),
            sessions: meal_sessions(vec![
                ("evening", vec![ml("D1 dinner", "confirmed")]),
                ("morning", vec![ml("D1 breakfast", "confirmed")]),
            ]),
            ..Default::default()
        };
        let day2 = Day {
            day_number: 2,
            date: "2026-11-14".into(),
            sessions: meal_sessions(vec![
                ("afternoon", vec![ml("D2 tea", "confirmed")]),
                ("noon", vec![ml("D2 lunch", "confirmed")]),
            ]),
            ..Default::default()
        };
        let html = meal_overview(&[day1, day2], "en");
        let order: Vec<usize> = ["D1 breakfast", "D1 dinner", "D2 lunch", "D2 tea"]
            .iter()
            .map(|m| html.find(m).unwrap_or_else(|| panic!("{m} missing: {html}")))
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}: {html}");
        // Sessions without meals get no row.
        assert_eq!(html.matches("scope=\"row\"").count(), 4, "got: {html}");
    }

    #[test]
    fn meal_overview_labels_main_and_variant_rows_with_their_option_names() {
        let lunch = || vec![("noon", vec![ml("湯豆腐｜奧丹：南禪寺參道｜map:奧丹", "confirmed")])];
        let variant = Day {
            day_number: 4,
            date: "2026-11-15".into(),
            variant_of: Some(3),
            variant_label: "Sunny-day plan".into(),
            variant_label_zh: "晴天方案".into(),
            // Same lunch as the main day: still listed, under the variant's label.
            sessions: meal_sessions(lunch()),
            ..Default::default()
        };
        let main = Day {
            day_number: 3,
            date: "2026-11-15".into(), // a Sunday
            variant_label: "Rainy-day plan".into(),
            variant_label_zh: "雨天方案".into(),
            sessions: meal_sessions(lunch()),
            variants: vec![variant],
            ..Default::default()
        };
        // A stray top-level variant (the assembler nests them) is skipped.
        let stray = Day {
            day_number: 5,
            date: "2026-11-15".into(),
            variant_of: Some(3),
            sessions: meal_sessions(vec![("noon", vec![ml("stray must not render", "confirmed")])]),
            ..Default::default()
        };
        let html = meal_overview(&[main, stray], "zh");
        assert_eq!(html.matches("scope=\"row\"").count(), 2, "got: {html}");
        let rainy = html
            .find("<th scope=\"row\" class=\"ml-date\">11/15（日）· 雨天方案</th><td class=\"ml-session\">中午</td><td class=\"ml-main\" data-label=\"主選\">湯豆腐｜奧丹</td>")
            .unwrap_or_else(|| panic!("rainy row: {html}"));
        let sunny = html
            .find("<th scope=\"row\" class=\"ml-date\">11/15（日）· 晴天方案</th><td class=\"ml-session\">中午</td><td class=\"ml-main\" data-label=\"主選\">湯豆腐｜奧丹</td>")
            .unwrap_or_else(|| panic!("sunny row: {html}"));
        assert!(rainy < sunny, "main day first; got: {html}");
        assert!(!html.contains("stray must not render"), "got: {html}");

        let en = meal_overview(
            &[Day {
                day_number: 3,
                date: "2026-11-15".into(),
                variant_label: "Rainy-day plan".into(),
                variant_label_zh: "雨天方案".into(),
                sessions: meal_sessions(lunch()),
                variants: vec![Day {
                    day_number: 4,
                    date: String::new(), // no own date → the main day's
                    variant_of: Some(3),
                    variant_label: "Sunny-day plan".into(),
                    variant_label_zh: "晴天方案".into(),
                    sessions: meal_sessions(lunch()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            "en",
        );
        assert!(en.contains("<th scope=\"row\" class=\"ml-date\">Sun 11/15 · Rainy-day plan</th>"), "got: {en}");
        assert!(en.contains("<th scope=\"row\" class=\"ml-date\">Sun 11/15 · Sunny-day plan</th>"), "got: {en}");
    }

    #[test]
    fn meal_overview_day_without_variants_has_no_option_label() {
        // A plain day keeps a bare date even if a stale variant label lingers.
        let day = Day { variant_label_zh: "雨天方案".into(), ..meal_day() };
        let html = meal_overview(&[day], "zh");
        assert!(html.contains("<th scope=\"row\" class=\"ml-date\">11/14（六）</th>"), "got: {html}");
        assert!(!html.contains("雨天方案"), "got: {html}");
    }

    #[test]
    fn meal_overview_renders_nothing_without_meals() {
        // Days with sessions but no meals, plus a stray top-level variant with
        // meals (skipped): nothing at all.
        let days = || {
            vec![
                Day {
                    day_number: 1,
                    date: "2026-11-13".into(),
                    sessions: meal_sessions(vec![]),
                    ..Default::default()
                },
                Day { day_number: 2, date: "2026-11-14".into(), ..Default::default() },
                Day { day_number: 3, variant_of: Some(2), ..meal_day() },
            ]
        };
        for lang in ["zh", "en"] {
            assert_eq!(meal_overview(&[], lang), "", "{lang}");
            assert_eq!(meal_overview(&days(), lang), "", "{lang}");
        }
    }

    // ---- trip outline (行程總綱) ----
    #[test]
    fn trip_outline_lists_theme_and_stops_per_day_in_the_page_language() {
        let act = |title: &str, status: &str| crate::model::Activity {
            title: title.into(),
            record_status: status.into(),
            ..Default::default()
        };
        let day = Day {
            day_number: 2,
            date: "2026-11-14".into(),
            theme: "Inari <only>".into(),
            theme_zh: "只去伏見稻荷".into(),
            sessions: vec![crate::model::Session {
                session_type: "morning".into(),
                activities: vec![
                    act("伏見稻荷大社｜Fushimi Inari", ""),
                    act("金山老街｜台2線海岸線", ""),
                    act("沒去的｜Not visited", "skipped"),
                ],
                ..Default::default()
            }],
            variants: vec![],
            ..Default::default()
        };
        let zh = trip_outline(std::slice::from_ref(&day), "zh");
        assert!(zh.contains("<a href=\"#day-2\">11/14（六）</a>"), "{zh}");
        assert!(zh.contains(">只去伏見稻荷</td>"), "{zh}");
        assert!(zh.contains("<ul><li>伏見稻荷大社</li><li>金山老街｜台2線海岸線</li></ul>"), "{zh}");
        let en = trip_outline(&[day], "en");
        assert!(en.contains("Inari &lt;only&gt;") && en.contains("<li>Fushimi Inari</li>"), "{en}");
        assert!(!en.contains("行程總綱") && !en.contains("Not visited"), "{en}");
        assert_eq!(trip_outline(&[Day { day_number: 1, ..Default::default() }], "zh"), "");
    }

    #[test]
    fn trip_outline_gives_each_variant_its_own_row_and_link() {
        let day = Day {
            day_number: 3,
            date: "2026-11-15".into(),
            theme_zh: "雨天".into(),
            variant_label_zh: "雨天方案".into(),
            variants: vec![Day {
                day_number: 4,
                variant_of: Some(3),
                theme_zh: "晴天".into(),
                variant_label_zh: "晴天方案".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let html = trip_outline(&[day], "zh");
        assert!(html.contains("<a href=\"#day-3\">11/15（日）· 雨天方案</a>"), "{html}");
        assert!(html.contains("<a href=\"#variant-4\">11/15（日）· 晴天方案</a>"), "{html}");
    }

    // ---- packing summary (要帶的衣物) ----
    /// Bands with items: two bands share 薄外套 (deduped per day), and the swing
    /// band's 外套 shares its EN name with 薄外套 (deduped in EN only).
    fn packing_tips() -> Vec<ClothingTip> {
        let item = |zh: &str, en: &str| crate::model::ClothingItem { zh: zh.into(), en: en.into() };
        let band = |kind: &str, threshold: Option<f64>, items: Vec<crate::model::ClothingItem>| ClothingTip {
            tip_id: kind.into(),
            kind: kind.into(),
            threshold,
            text_zh: format!("zh {kind}"),
            text_en: format!("en {kind}"),
            items,
        };
        vec![
            band("temp_low_max", Some(5.0), vec![item("圍巾", "Scarf"), item("手套", "Gloves")]),
            band("temp_else", None, vec![item("薄外套", "Light jacket")]),
            band("swing_min", Some(10.0), vec![item("薄外套", "Light jacket"), item("外套", "Light jacket"), item("帽子", "Hat")]),
            band("rain_min", Some(30.0), vec![item("雨傘", "Umbrella")]),
        ]
    }

    fn packing_days() -> Vec<Day> {
        let day = |n: i64, lo: Option<f64>, hi: Option<f64>, rain: Option<f64>| Day {
            day_number: n,
            date: format!("2026-11-{:02}", 12 + n),
            temp_low_c: lo,
            temp_high_c: hi,
            precipitation_pct: rain,
            ..Default::default()
        };
        // Day 1: feels-like 3/9 wins over actual 6/20 (no swing) → cold + rain.
        let d1 = Day { feels_like_low_c: Some(3.0), feels_like_high_c: Some(9.0), ..day(1, Some(6.0), Some(20.0), Some(50.0)) };
        // Day 2: mild catch-all + big swing (12 → 24), no rain → 薄外套 once, 外套, 帽子.
        // It also carries a nested variant with freezing weather — never counted.
        let d2 = Day {
            variants: vec![Day { variant_of: Some(2), ..day(9, Some(-5.0), Some(0.0), Some(90.0)) }],
            ..day(2, Some(12.0), Some(24.0), None)
        };
        // Day 3: cold + rain again (actual temps, no feels-like).
        let d3 = day(3, Some(2.0), Some(8.0), Some(40.0));
        // A stray top-level variant and a day without temps count nothing.
        let stray = Day { variant_of: Some(3), ..day(4, Some(-5.0), Some(0.0), Some(90.0)) };
        let no_temps = Day { weather_label: "Cloudy".into(), ..day(5, None, None, Some(80.0)) };
        vec![d1, d2, d3, stray, no_temps]
    }

    #[test]
    fn packing_summary_counts_days_per_item_in_first_appearance_order_zh() {
        let html = weather_overview(&packing_days(), &packing_tips(), "zh");
        assert!(
            html.ends_with(
                "</tbody></table><div class=\"wx-pack\"><span class=\"wx-pack-label\">要帶的衣物</span> \
                 圍巾（2 天） · 手套（2 天） · 雨傘（2 天） · 薄外套（1 天） · 外套（1 天） · 帽子（1 天）</div></details>"
            ),
            "got: {html}"
        );
    }

    #[test]
    fn packing_summary_dedupes_by_displayed_text_en() {
        // In EN 薄外套 and 外套 are both "Light jacket": one entry, one day.
        let html = weather_overview(&packing_days(), &packing_tips(), "en");
        assert!(
            html.contains(
                "<div class=\"wx-pack\"><span class=\"wx-pack-label\">What to pack</span> \
                 Scarf (2 days) · Gloves (2 days) · Umbrella (2 days) · Light jacket (1 day) · Hat (1 day)</div>"
            ),
            "got: {html}"
        );
        assert!(!html.contains("要帶的衣物"), "got: {html}");
    }

    #[test]
    fn packing_summary_excludes_variants_and_escapes_items() {
        // Only the variants would match the freezing band: no main day does → no div.
        let mut tips = packing_tips();
        tips[0].threshold = Some(-1.0);
        tips[0].items = vec![crate::model::ClothingItem { zh: "<羽絨>".into(), en: "<Down>".into() }];
        tips.truncate(1);
        let days = packing_days();
        assert!(!weather_overview(&days, &tips, "zh").contains("wx-pack"));
        // Lower the threshold onto day 3 (actual low 2): the item renders escaped.
        tips[0].threshold = Some(2.0);
        let html = weather_overview(&days, &tips, "zh");
        assert!(html.contains("> &lt;羽絨&gt;（1 天）</div>"), "got: {html}");
        assert!(!html.contains("<羽絨>"), "got: {html}");
    }

    #[test]
    fn packing_summary_omitted_without_items() {
        // Bands match but carry no items (the sample fixture) → no div at all.
        for lang in ["zh", "en"] {
            let html = weather_overview(&packing_days(), &sample_tips(), lang);
            assert!(!html.contains("wx-pack"), "{lang}: {html}");
            assert!(html.ends_with("</tbody></table></details>"), "{lang}: {html}");
            // Blank item names are skipped, not rendered as an empty entry.
            let mut tips = packing_tips();
            for t in &mut tips {
                t.items = vec![crate::model::ClothingItem { zh: "  ".into(), en: "".into() }];
            }
            assert!(!weather_overview(&packing_days(), &tips, lang).contains("wx-pack"), "{lang}");
        }
    }

    #[test]
    fn clothing_tip_text_is_unchanged_by_band_items() {
        // The per-day strings stay the band texts; items only feed the summary.
        let day1 = &packing_days()[0];
        assert_eq!(day_clothing(day1, &packing_tips(), "zh"), vec!["zh temp_low_max", "zh rain_min"]);
    }
}
