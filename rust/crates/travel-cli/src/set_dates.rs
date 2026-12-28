// `travel set-dates <start> <end> [reason]` — port of
// src/cli/commands/set-dates.ts. WRITE-capable.
//
// Validates the range, works out which itinerary days it adds or drops (`plan_change`), and
// hands the write to `cascade::date_change::execute` in one transaction. A shorter range
// writes nothing until `--drop-days` names the days to delete. Afterwards `date_review`
// lists what a person has to read again.

use crate::cascade::common::{begin_immediate, finish_tx};
use crate::cascade::date_change::{self, Change};
use crate::status::format_date;
use crate::validate::validate_date_range;
use libsql::Connection;
use travel_db::repo::days::{self, DayRow};
use travel_db::repo::records::{ensure_unrecorded, RecordScope};

pub const USAGE: &str = "Usage:
  travel set-dates <start> <end> [reason] [--add-at <day>] [--drop-days <day,day>] [--plan-id <id>]
  (moves every itinerary day so Day 1 = <start>)
  Longer range: the extra days are added empty before the last day, or at --add-at <day>.
  Shorter range: nothing is written until --drop-days names the days to delete.
  A single day: set-dates with an end date one day later (--add-at N) or earlier (--drop-days N).";

/// Command line after the command word.
#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub start: String,
    pub end: String,
    pub reason: Option<String>,
    pub add_at: Option<i64>,
    pub drop: Vec<i64>,
}

pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut words: Vec<&str> = Vec::new();
    let mut it = args.iter();
    let day = |flag: &str, raw: &str| {
        raw.trim()
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("{flag} takes day numbers (got {raw})"))
    };
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("missing value for {a}\n{USAGE}"));
        match a.as_str() {
            "--add-at" => out.add_at = Some(day(a, value()?)?),
            "--drop-days" => {
                out.drop = value()?.split(',').map(|d| day(a, d)).collect::<Result<_, _>>()?;
                out.drop.sort_unstable();
                out.drop.dedup();
            }
            f if crate::plan_resolver::is_resolver_flag(f) => {
                value()?;
            }
            f if f.starts_with("--") => return Err(format!("unknown argument: {f}\n{USAGE}")),
            w => words.push(w),
        }
    }
    let [start, end, reason @ ..] = words.as_slice() else {
        return Err(format!(
            "Error: set-dates requires <start> and <end> dates\n\
             Example: set-dates 2026-02-13 2026-02-17 \"Agent offered Feb 13\"\n{USAGE}"
        ));
    };
    out.start = start.to_string();
    out.end = end.to_string();
    out.reason = (!reason.is_empty()).then(|| reason.join(" "));
    Ok(out)
}

/// The days to add, drop and renumber so the itinerary has `range` trip days.
/// `Ok(None)` = the range is shorter and no day was named.
fn plan_change(
    rows: &[DayRow],
    range: i64,
    add_at: Option<i64>,
    drop: &[i64],
) -> Result<Option<Change>, String> {
    let mains: Vec<i64> = rows.iter().filter(|r| r.variant_of.is_none()).map(|r| r.day).collect();
    let have = mains.len() as i64;
    if mains.is_empty() {
        return if add_at.is_none() && drop.is_empty() {
            Ok(Some(Change::default()))
        } else {
            Err("the plan has no itinerary days yet; run scaffold-itinerary".to_string())
        };
    }
    if add_at.is_some() && !drop.is_empty() {
        return Err("--add-at and --drop-days exclude each other".to_string());
    }
    if let Some(bad) = drop.iter().find(|d| !mains.contains(d)) {
        return Err(match rows.iter().find(|r| r.day == *bad).and_then(|r| r.variant_of) {
            Some(main) => format!("day {bad} is a variant of day {main}; use remove-day-variant"),
            None => format!("the itinerary has no day {bad}"),
        });
    }
    let kept = have - drop.len() as i64;
    if !drop.is_empty() && kept != range {
        return Err(format!(
            "dropping {} of {have} day(s) leaves {kept}, but the new range has {range}",
            drop.len()
        ));
    }
    if kept > range {
        return Ok(None);
    }
    if range == have {
        return match add_at {
            Some(_) => Err(format!("--add-at: the new range has no extra day (still {have})")),
            None => Ok(Some(Change { total: have, ..Change::default() })),
        };
    }

    // The trip days in their new order; `None` is a new one.
    let mut order: Vec<Option<i64>> =
        mains.iter().filter(|d| !drop.contains(d)).map(|d| Some(*d)).collect();
    let extra = (range - kept) as usize;
    if extra > 0 {
        let at = match add_at {
            // Before the departure day; a one-day itinerary has only its arrival.
            None => (order.len() - 1).max(1),
            Some(n) if n == mains[mains.len() - 1] + 1 => order.len(),
            Some(n) => mains
                .iter()
                .position(|d| *d == n)
                .ok_or_else(|| format!("--add-at {n}: the itinerary has no day {n}"))?,
        };
        order.splice(at..at, std::iter::repeat_n(None, extra));
    }
    let mut change = Change { dropped: drop.to_vec(), total: range, ..Change::default() };
    let gone = |r: &DayRow| r.variant_of.is_some_and(|m| drop.contains(&m));
    let variants = rows.iter().filter(|r| r.variant_of.is_some() && !gone(r)).map(|r| Some(r.day));
    for (i, old) in order.into_iter().chain(variants).enumerate() {
        let new = i as i64 + 1;
        match old {
            None => change.added.push(new),
            Some(old) if old != new => change.moves.push((old, new)),
            Some(_) => {}
        }
    }
    Ok(Some(change))
}

/// `Day 3 2027-02-14` and what it holds; variants follow their day.
async fn describe_day(
    conn: &Connection,
    plan_id: &str,
    dest: &str,
    rows: &[DayRow],
    main: i64,
) -> Result<String, String> {
    let mut out = String::new();
    for r in rows.iter().filter(|r| r.day == main || r.variant_of == Some(main)) {
        let variant = if r.variant_of.is_some() { format!(" (variant of day {main})") } else { String::new() };
        out.push_str(&format!("  Day {} {}{variant}\n", r.day, r.date));
        let lines = days::contents(conn, plan_id, dest, r.day).await?;
        if lines.is_empty() {
            out.push_str("    (empty)\n");
        }
        for l in lines {
            out.push_str(&format!("    {l}\n"));
        }
        for l in days::commitments(conn, plan_id, dest, r.day).await? {
            out.push_str(&format!("    CANNOT DROP, {l}\n"));
        }
    }
    Ok(out)
}

/// Refuse to delete a day with a trip record or a commitment, and to renumber a recorded one.
async fn check_droppable(
    conn: &Connection,
    plan_id: &str,
    dest: &str,
    rows: &[DayRow],
    change: &Change,
) -> Result<(), String> {
    let doomed = |r: &&DayRow| change.dropped.contains(&r.variant_of.unwrap_or(r.day));
    for r in rows.iter().filter(doomed) {
        ensure_unrecorded(conn, plan_id, dest, RecordScope::Day { day: r.day })
            .await
            .map_err(|e| format!("day {} cannot be dropped: {e}", r.day))?;
        let held = days::commitments(conn, plan_id, dest, r.day).await?;
        if !held.is_empty() {
            return Err(format!("day {} cannot be dropped, it holds {}", r.day, held.join("; ")));
        }
    }
    for (old, new) in &change.moves {
        ensure_unrecorded(conn, plan_id, dest, RecordScope::Day { day: *old })
            .await
            .map_err(|e| format!("day {old} would become day {new}: {e}"))?;
    }
    Ok(())
}

/// Run set-dates mutation.
///
/// `plan_id` is the resolved plan identifier (from `$TRAVEL_PLAN_ID` or
/// explicit `--plan-id`). The function returns `Err` if the validation
/// fails, the DB write fails, or the plan is missing the `plans` row.
/// No local-data fallback — Turso is the SOLE source of truth.
pub async fn run(args: Args, plan_id: String) -> Result<(), String> {
    let Args { start, end, reason, add_at, drop } = args;
    // 1. Validate (byte-parity error messages with TS — see validate.rs).
    let days = match validate_date_range(&start, &end) {
        Ok(d) => d as i64,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    // 2. Print the header. Mirrors the TS console.log lines:
    //      \n📅 Setting dates: <start_fmt> → <end_fmt> (<N> days)
    //      Reason: <reason>           (only if reason non-empty)
    let start_fmt = format_date(&start);
    let end_fmt = format_date(&end);
    println!("\n📅 Setting dates: {} → {} ({} days)", start_fmt, end_fmt, days);
    if let Some(r) = &reason {
        println!("   Reason: {r}");
    }

    // 3. Connect write-tier (token resolution goes through
    //    turso-util → /home/yanggf/b/gwebcdb/crates/turso-util).
    let conn = match db_connect_write().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error: failed to connect to Turso (write tier): {e}");
            std::process::exit(1);
        }
    };

    // 4. Read the active destination from plan_metadata. The cascade
    //    only writes the active dest's date_anchors + dirty flags.
    let active_dest = match read_active_destination(&conn, &plan_id).await {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Error: failed to resolve active destination: {e}");
            std::process::exit(1);
        }
    };

    // 5. Read the previous date_anchors row (for the event payload's
    //    `from_dates` field). THROWS if the row is missing — no
    //    local-data fallback.
    let (old_start, old_end) = match read_date_anchor(&conn, &plan_id, &active_dest).await {
        Ok((s, e)) => (s, e),
        Err(e) => {
            eprintln!("Error: failed to read current date anchor: {e}");
            std::process::exit(1);
        }
    };

    // 6. Which days come and go. Everything that can refuse does so before any write.
    let rows = days::list(&conn, &plan_id, &active_dest).await?;
    let mains = || rows.iter().filter(|r| r.variant_of.is_none());
    let Some(change) = plan_change(&rows, days, add_at, &drop)? else {
        println!("\nThe new range has {days} day(s), the itinerary has {}:", mains().count());
        for r in mains() {
            print!("{}", describe_day(&conn, &plan_id, &active_dest, &rows, r.day).await?);
        }
        return Err(format!(
            "nothing was written: name the {} day(s) to delete with --drop-days",
            mains().count() as i64 - days
        ));
    };
    check_droppable(&conn, &plan_id, &active_dest, &rows, &change).await?;
    let mut dropped = String::new();
    for d in &change.dropped {
        dropped.push_str(&describe_day(&conn, &plan_id, &active_dest, &rows, *d).await?);
    }

    // 7. Map images are stored by day number: one left behind would show another day's map.
    //    First, so that a failure leaves the plan untouched.
    let reused = if change.is_none() { Vec::new() } else { change.reused_numbers() };
    for day in &reused {
        crate::map_objects::purge_day_maps(&plan_id, *day).await?;
    }

    // 8. The cascade is the SINGLE place that writes for set-dates.
    begin_immediate(&conn, "set-dates").await?;
    let outcome = date_change::execute(
        &conn,
        &plan_id,
        &active_dest,
        &start,
        &end,
        days,
        reason.as_deref(),
        old_start.as_deref(),
        old_end.as_deref(),
        &change,
    )
    .await;
    let moved = finish_tx(&conn, "set-dates", outcome).await?;

    if moved > 0 {
        println!("   Moved {moved} itinerary day(s) to the new dates");
    }
    if !dropped.is_empty() {
        println!("   Deleted:\n{}", dropped.trim_end());
    }
    for d in &change.added {
        println!("   Added day {d} (empty, four sessions)");
    }
    for (old, new) in &change.moves {
        println!("   Day {old} is now day {new}");
    }
    println!("✅ Dates updated and cascade triggered");
    // The dates are saved; a failure from here on only costs the reading list.
    if let Err(e) = crate::date_review::print(&conn, &plan_id, &active_dest, &start, &end, &reused).await {
        println!("\nThe list of things to re-read is incomplete: {e}");
    }
    Ok(())
}

async fn db_connect_write() -> Result<Connection, String> {
    crate::db::connect_write().await
}

async fn read_active_destination(
    conn: &Connection,
    plan_id: &str,
) -> Result<String, String> {
    let mut rows = conn
        .query(
            "SELECT active_destination FROM plan_metadata WHERE plan_id = ?1",
            libsql::params![plan_id.to_string()],
        )
        .await
        .map_err(|e| format!("plan_metadata query failed: {e}"))?;
    if let Some(row) = rows
        .next()
        .await
        .map_err(|e| format!("plan_metadata row read failed: {e}"))?
    {
        let dest: String = row
            .get(0)
            .map_err(|e| format!("active_destination col read failed: {e}"))?;
        if dest.is_empty() {
            return Err(format!(
                "plan_metadata.active_destination is empty for plan_id={plan_id}"
            ));
        }
        return Ok(dest);
    }
    Err(format!(
        "plan_metadata row missing for plan_id={plan_id} (no local-data fallback)"
    ))
}

async fn read_date_anchor(
    conn: &Connection,
    plan_id: &str,
    dest: &str,
) -> Result<(Option<String>, Option<String>), String> {
    let mut rows = conn
        .query(
            "SELECT start_date, end_date FROM date_anchors \
             WHERE plan_id = ?1 AND destination = ?2",
            libsql::params![plan_id.to_string(), dest.to_string()],
        )
        .await
        .map_err(|e| format!("date_anchors query failed: {e}"))?;
    if let Some(row) = rows
        .next()
        .await
        .map_err(|e| format!("date_anchors row read failed: {e}"))?
    {
        let s: String = row.get(0).unwrap_or_default();
        let e: String = row.get(1).unwrap_or_default();
        return Ok((
            if s.is_empty() { None } else { Some(s) },
            if e.is_empty() { None } else { Some(e) },
        ));
    }
    // No prior anchor — first-time set. Event payload uses "null" for
    // from_dates, matching the TS path's `oldStart ? ... : null` branch.
    Ok((None, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(spec: &[(i64, Option<i64>)]) -> Vec<DayRow> {
        spec.iter().map(|(day, variant_of)| DayRow { day: *day, date: String::new(), variant_of: *variant_of }).collect()
    }

    fn mains(n: i64) -> Vec<DayRow> {
        rows(&(1..=n).map(|d| (d, None)).collect::<Vec<_>>())
    }

    fn change(added: &[i64], dropped: &[i64], moves: &[(i64, i64)], total: i64) -> Option<Change> {
        Some(Change { added: added.to_vec(), dropped: dropped.to_vec(), moves: moves.to_vec(), total })
    }

    #[test]
    fn a_longer_range_adds_days_before_the_departure() {
        assert_eq!(plan_change(&mains(5), 6, None, &[]), Ok(change(&[5], &[], &[(5, 6)], 6)));
        assert_eq!(plan_change(&mains(3), 5, None, &[]), Ok(change(&[3, 4], &[], &[(3, 5)], 5)));
        // One day so far: it stays the arrival.
        assert_eq!(plan_change(&mains(1), 2, None, &[]), Ok(change(&[2], &[], &[], 2)));
        assert_eq!(plan_change(&mains(5), 5, None, &[]), Ok(change(&[], &[], &[], 5)));
        assert_eq!(plan_change(&[], 5, None, &[]), Ok(change(&[], &[], &[], 0)));
    }

    #[test]
    fn a_day_can_be_added_at_a_position() {
        assert_eq!(plan_change(&mains(3), 4, Some(2), &[]), Ok(change(&[2], &[], &[(2, 3), (3, 4)], 4)));
        assert_eq!(plan_change(&mains(3), 4, Some(4), &[]), Ok(change(&[4], &[], &[], 4)));
        assert!(plan_change(&mains(3), 4, Some(6), &[]).is_err());
        assert!(plan_change(&mains(3), 3, Some(2), &[]).is_err());
    }

    #[test]
    fn a_shorter_range_needs_the_days_named() {
        assert_eq!(plan_change(&mains(5), 4, None, &[]), Ok(None));
        assert_eq!(plan_change(&mains(5), 4, None, &[2]), Ok(change(&[], &[2], &[(3, 2), (4, 3), (5, 4)], 4)));
        assert!(plan_change(&mains(5), 4, None, &[2, 3]).unwrap_err().contains("leaves 3"));
        assert!(plan_change(&mains(5), 4, None, &[9]).is_err());
        assert!(plan_change(&mains(5), 4, Some(1), &[2]).is_err());
    }

    #[test]
    fn variants_keep_numbers_after_the_trip_days() {
        // Day 4 is a variant of day 2, day 5 of day 3.
        let r = rows(&[(1, None), (2, None), (3, None), (4, Some(2)), (5, Some(3))]);
        assert_eq!(plan_change(&r, 4, None, &[]), Ok(change(&[3], &[], &[(3, 4), (4, 5), (5, 6)], 4)));
        // A dropped day takes its variant along.
        assert_eq!(plan_change(&r, 2, None, &[2]), Ok(change(&[], &[2], &[(3, 2), (5, 3)], 2)));
        assert!(plan_change(&r, 2, None, &[4]).unwrap_err().contains("remove-day-variant"));
    }

    #[test]
    fn flags_stay_out_of_the_reason_and_unknown_ones_fail() {
        let p = |a: &[&str]| parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let a = p(&["2027-02-09", "2027-02-13", "cheaper", "flight", "--drop-days", "4,2", "--plan-id", "x"]).unwrap();
        assert_eq!((a.reason.as_deref(), a.drop), (Some("cheaper flight"), vec![2, 4]));
        assert!(p(&["2027-02-09", "2027-02-13", "--drop-day", "2"]).is_err());
        assert!(p(&["2027-02-09"]).is_err());
        assert!(p(&["2027-02-09", "2027-02-13", "--add-at", "x"]).is_err());
    }
}
