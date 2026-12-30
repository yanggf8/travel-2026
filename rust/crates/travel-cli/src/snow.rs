//! `travel snow-forecast` — on which day of the trip is a place most likely white? Compares every
//! candidate day at the place itself (a mountain village is not the city) with the destination's
//! own weather point. Read-only: it names the swap, it never makes it.

use crate::plan_resolver;
use crate::weather;
use chrono::{Duration, NaiveDate};
use serde_json::Value;
use std::collections::HashMap;
use travel_db::repo::{geocodes, plan_text};

pub const USAGE: &str = "travel snow-forecast --place \"<name>\" [--lat N --lon N] [--start YYYY-MM-DD --end YYYY-MM-DD] [--dest <slug>] [--plan-id <id> | --travel-date ...]\n  (compare the days between arrival and departure and name the one most likely to have snow on the ground at the place; Open-Meteo, up to 16 days ahead; read-only.\n   The place is a pinned activity or a stored map position; --lat/--lon give it directly. --start/--end check other dates.)";

const VALUE_FLAGS: &[&str] = &[
    "--place", "--lat", "--lon", "--start", "--end", "--dest", "--plan-id", "--plan-path",
    "--travel-date", "--travel-start", "--travel-end",
];
/// Open-Meteo's forecast window.
const WINDOW_DAYS: i64 = 16;
/// Beyond this many days a snow forecast changes from run to run.
const FIRM_DAYS: i64 = 3;
/// Snow in one night and day that can stop a mountain bus.
const HEAVY_CM: f64 = 15.0;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Snow {
    /// Deepest snow on the ground, 09-17.
    ground_cm: f64,
    /// Fallen from 18:00 the evening before until 09:00.
    night_cm: f64,
    /// Falling 09-17.
    day_cm: f64,
    low_c: f64,
    high_c: f64,
}

impl Snow {
    fn is_white(&self) -> bool {
        self.ground_cm >= 1.0 || self.night_cm >= 1.0
    }

    fn any(&self) -> bool {
        self.is_white() || self.day_cm > 0.0
    }

    fn heavy(&self) -> bool {
        self.night_cm + self.day_cm >= HEAVY_CM
    }

    fn line(&self) -> String {
        format!(
            "ground {:.0} cm, night before {:.1} cm, daytime {:.1} cm, {:.0} to {:.0} C",
            self.ground_cm, self.night_cm, self.day_cm, self.low_c, self.high_c
        )
    }
}

/// Hourly values by `YYYY-MM-DDTHH`. Snowfall at a stamp fell in the hour BEFORE it.
struct Hours(HashMap<String, [Option<f64>; 3]>);

impl Hours {
    fn parse(data: &Value) -> Result<Self, String> {
        let hourly = data.get("hourly").ok_or("no hourly data in the Open-Meteo response")?;
        let list = |k: &str| {
            hourly.get(k).and_then(Value::as_array).ok_or_else(|| format!("Open-Meteo returned no {k}"))
        };
        let (time, fall, depth, temp) =
            (list("time")?, list("snowfall")?, list("snow_depth")?, list("temperature_2m")?);
        let at = |a: &Vec<Value>, i: usize| a.get(i).and_then(Value::as_f64);
        Ok(Hours(
            time.iter()
                .enumerate()
                .filter_map(|(i, t)| {
                    let key = t.as_str()?.get(..13)?.to_string();
                    Some((key, [at(fall, i), at(depth, i), at(temp, i)]))
                })
                .collect(),
        ))
    }

    fn column(&self, day: NaiveDate, hours: std::ops::RangeInclusive<u32>, col: usize) -> Vec<f64> {
        hours.filter_map(|h| self.0.get(&format!("{day}T{h:02}")).and_then(|v| v[col])).collect()
    }

    /// `None` when a value the comparison needs is missing: no data is not "no snow".
    fn day(&self, day: NaiveDate) -> Option<Snow> {
        let before = day - Duration::days(1);
        let mut night = self.column(before, 19..=23, 0);
        night.extend(self.column(day, 0..=9, 0));
        let daytime = self.column(day, 10..=17, 0);
        let ground = self.column(day, 9..=17, 1);
        let temp = self.column(day, 9..=17, 2);
        if night.len() < 15 || daytime.len() < 8 || ground.is_empty() || temp.is_empty() {
            return None;
        }
        Some(Snow {
            ground_cm: ground.iter().cloned().fold(0.0, f64::max) * 100.0,
            night_cm: night.iter().sum(),
            day_cm: daytime.iter().sum(),
            // `+ 0.0` turns a rounded -0 into 0.
            low_c: temp.iter().cloned().fold(f64::INFINITY, f64::min).round() + 0.0,
            high_c: temp.iter().cloned().fold(f64::NEG_INFINITY, f64::max).round() + 0.0,
        })
    }
}

/// Snow already lying when the day starts, then the calmer day; a day heavy enough to stop the bus
/// only when nothing else is white. `None` when no day has any snow.
fn best(days: &[(NaiveDate, Snow)]) -> Option<NaiveDate> {
    let rank = |s: &Snow| (s.is_white(), !s.heavy(), s.ground_cm + s.night_cm, -s.day_cm);
    days.iter()
        .filter(|(_, s)| s.any())
        .max_by(|(da, a), (db, b)| {
            rank(a).partial_cmp(&rank(b)).unwrap_or(std::cmp::Ordering::Equal).then(db.cmp(da))
        })
        .map(|(d, _)| *d)
}

async fn hours(lat: f64, lon: f64, tz: &str, from: NaiveDate, to: NaiveDate) -> Result<Hours, String> {
    let url = weather::hourly_url(lat, lon, tz, "snowfall,snow_depth,temperature_2m", from, to);
    Hours::parse(&weather::open_meteo_json(&url).await?)
}

fn number(args: &[String], flag: &str, limit: f64) -> Result<Option<f64>, String> {
    crate::fit::opt(args, flag)?
        .map(|v| {
            v.parse::<f64>()
                .ok()
                .filter(|n| n.abs() <= limit && *n != 0.0)
                .ok_or_else(|| format!("{flag} is not a usable coordinate: {v}"))
        })
        .transpose()
}

pub async fn run(args: &[String], plan_id: String) -> Result<(), String> {
    plan_resolver::reject_unknown_flags(args, VALUE_FLAGS, &[])?;
    let place = crate::fit::opt(args, "--place")?.ok_or_else(|| format!("Usage:\n  {USAGE}"))?;
    let given = match (number(args, "--lat", 90.0)?, number(args, "--lon", 180.0)?) {
        (Some(lat), Some(lon)) => Some((lat, lon)),
        (None, None) => None,
        _ => return Err("--lat and --lon must be given together".to_string()),
    };
    let day = |flag: &str| -> Result<Option<NaiveDate>, String> {
        crate::fit::opt(args, flag)?
            .map(|v| v.parse::<NaiveDate>().map_err(|_| format!("{flag} must be YYYY-MM-DD: {v}")))
            .transpose()
    };
    let range = match (day("--start")?, day("--end")?) {
        (Some(a), Some(b)) if a <= b => Some((a, b)),
        (None, None) => None,
        _ => return Err("--start and --end go together, start first".to_string()),
    };

    let conn = crate::db::connect_read().await?;
    let dest = crate::fit::opt(args, "--dest")?;
    let dest =
        crate::cascade::common::resolve_active_destination(&conn, &plan_id, dest.as_deref()).await?;
    let trip: Vec<(i64, NaiveDate)> = weather::load_days(&conn, &plan_id, &dest)
        .await?
        .into_iter()
        .filter_map(|(n, d)| d.parse().ok().map(|d| (n, d)))
        .collect();
    let days: Vec<(Option<i64>, NaiveDate)> = match range {
        Some((a, b)) => a.iter_days().take_while(|d| *d <= b).map(|d| (None, d)).collect(),
        // Arrival and departure days have no room for an outing.
        None if trip.len() > 2 => trip[1..trip.len() - 1].iter().map(|(n, d)| (Some(*n), *d)).collect(),
        None => return Err(format!("{plan_id} has no day between arrival and departure; use --start/--end")),
    };
    let (city_lat, city_lon, tz) = weather::read_coords(&conn, &dest).await?;
    let (lat, lon) = match given {
        Some(p) => p,
        None => locate(&conn, &plan_id, &dest, &place).await?,
    };

    let today = chrono::Local::now().date_naive();
    let reach = today + Duration::days(WINDOW_DAYS - 1);
    let (ahead, late): (Vec<_>, Vec<_>) =
        days.into_iter().filter(|(_, d)| *d >= today).partition(|(_, d)| *d <= reach);
    println!("Snow at {place} ({lat:.4}, {lon:.4}) | {plan_id} / {dest}");
    if let Some((_, first)) = late.first() {
        println!(
            "Not forecast yet: {} day(s) from {first}; the first can be read from {}",
            late.len(),
            *first - Duration::days(WINDOW_DAYS - 1)
        );
    }
    let (Some((_, first)), Some((_, last))) = (ahead.first(), ahead.last()) else {
        println!("No day to compare.");
        return Ok(());
    };
    let from = *first - Duration::days(1);
    let (there, city) =
        tokio::try_join!(hours(lat, lon, &tz, from, *last), hours(city_lat, city_lon, &tz, from, *last))?;

    let mut known = Vec::new();
    for (n, d) in &ahead {
        let label = n.map(|n| format!("Day {n} ")).unwrap_or_default();
        println!("\n{label}{d} {}", d.format("%a"));
        match there.day(*d) {
            Some(s) => {
                let note = if s.heavy() { "  ⚠ heavy: check that the bus runs" } else { "" };
                println!("  {place}: {}{note}", s.line());
                known.push((*d, s));
            }
            None => println!("  {place}: no data"),
        }
        match city.day(*d) {
            Some(s) => println!("  {dest}: {}", s.line()),
            None => println!("  {dest}: no data"),
        }
    }

    println!();
    let Some(pick) = best(&known) else {
        println!("No snow in sight; no reason to move the day.");
        return Ok(());
    };
    let number = |d: NaiveDate| ahead.iter().find(|(_, x)| *x == d).and_then(|(n, _)| *n);
    println!("Best chance: {}{pick}", number(pick).map(|n| format!("Day {n} ")).unwrap_or_default());
    if (pick - today).num_days() > FIRM_DAYS {
        println!("More than {FIRM_DAYS} days away: read it again nearer the day before moving anything.");
    }
    if let (Some(to), Some(now)) = (number(pick), day_of(&conn, &plan_id, &dest, &place).await?) {
        if to == now {
            println!("{place} is already on Day {now}.");
        } else {
            println!("{place} is on Day {now}. To exchange: travel swap-days {now} {to} --plan-id {plan_id}");
        }
    }
    println!("Weather data by Open-Meteo.com; depth is a model value for the area, not a measurement.");
    Ok(())
}

async fn locate(
    conn: &libsql::Connection,
    plan_id: &str,
    dest: &str,
    place: &str,
) -> Result<(f64, f64), String> {
    let pins = plan_text::pinned_activities(conn, plan_id, dest).await?;
    if let Some((_, lat, lon)) = pins.into_iter().find(|(title, _, _)| title.contains(place)) {
        return Ok((lat, lon));
    }
    let context = crate::snapshot_maps::geocode_context(conn, dest).await?;
    geocodes::coords(conn, &crate::set_place_geocode::cache_key(place, &context)).await?.ok_or_else(|| {
        format!("no stored position for \"{place}\": use words of a pinned activity's title, or give --lat and --lon")
    })
}

/// The day whose activity names the place.
async fn day_of(
    conn: &libsql::Connection,
    plan_id: &str,
    dest: &str,
    place: &str,
) -> Result<Option<i64>, String> {
    Ok(plan_text::list(conn, plan_id, dest)
        .await?
        .iter()
        .filter(|t| t.place.ends_with(" activity") && t.text.contains(place))
        .find_map(|t| t.day()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn snow(ground_cm: f64, night_cm: f64, day_cm: f64) -> Snow {
        Snow { ground_cm, night_cm, day_cm, ..Default::default() }
    }

    #[test]
    fn night_day_and_ground_are_split_by_the_hour_before_the_stamp() {
        let (mut time, mut fall, mut depth, mut temp) = (vec![], vec![], vec![], vec![]);
        for (day, base) in [("2027-02-09", 0), ("2027-02-10", 24)] {
            for h in 0..24 {
                time.push(json!(format!("{day}T{h:02}:00")));
                // 18:00 stamp = before the night; 19:00 and 09:00 = night; 10:00 and 17:00 = day.
                fall.push(json!(if [18, 19, 24 + 9, 24 + 10, 24 + 17, 24 + 18].contains(&(base + h)) { 1.0 } else { 0.0 }));
                depth.push(json!(if base + h == 24 + 12 { 0.05 } else { 0.0 }));
                temp.push(json!(h));
            }
        }
        let hours = json!({"hourly": {"time": time, "snowfall": fall, "snow_depth": depth, "temperature_2m": temp}});
        let hours = Hours::parse(&hours).unwrap();
        let s = hours.day(d("2027-02-10")).unwrap();
        assert_eq!((s.ground_cm, s.night_cm, s.day_cm, s.low_c, s.high_c), (5.0, 2.0, 2.0, 9.0, 17.0));
        assert_eq!(hours.day(d("2027-02-11")), None, "missing hours are not a snowless day");
    }

    #[test]
    fn snow_on_the_ground_beats_a_shower_and_a_blizzard() {
        let days = |v: &[(&str, Snow)]| v.iter().map(|(s, x)| (d(s), *x)).collect::<Vec<_>>();
        let list = days(&[
            ("2027-02-10", snow(0.0, 0.2, 3.0)),
            ("2027-02-11", snow(30.0, 14.0, 9.0)),
            ("2027-02-12", snow(8.0, 3.0, 0.5)),
            ("2027-02-13", snow(4.0, 0.0, 0.0)),
        ]);
        assert_eq!(best(&list), Some(d("2027-02-12")));
        assert_eq!(best(&list[..2]), Some(d("2027-02-11")), "heavy still beats no snow on the ground");
        assert_eq!(best(&days(&[("2027-02-10", snow(0.4, 0.0, 0.0))])), None);
        let same = days(&[("2027-02-10", snow(2.0, 0.0, 0.0)), ("2027-02-11", snow(2.0, 0.0, 0.0))]);
        assert_eq!(best(&same), Some(d("2027-02-10")), "a tie goes to the earlier day");
    }
}
