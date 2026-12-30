// `travel swap-days <dayA> <dayB> [--dest <slug>]` — port of the
// swap-days subcommand in src/cli/commands/day.ts (StateManager.swapDays).
// NO CASCADE.
//
// The TS path swaps the *content* of two days while preserving each day's
// date / day_number / day_type:
//   - all four session objects (morning/noon/afternoon/evening), which carry
//     focus, transit/booking notes, time range, activities, meals, etc.
//   - the day-level `theme` (and `notes`, which has no DB column — no-op).
//
// In the normalized tables this means re-pointing, between the two
// day_numbers:
//   - days.theme / days.theme_zh (day-level fields)
//   - timesofday rows (session content)
//   - activities rows (per-session activity rows; PK is id, so just flip
//     day_number)
//   - session_meals / session_activities_zh child rows
//   - day_route_segments / day_landmarks (day-scoped: the route legs and map
//     landmarks belong to the day's content, not to its date)
// then touch the itinerary and emit a `days_swapped` plan_event + bump
// plans.version + record an operation_runs audit row.

use libsql::Connection;
use travel_db::repo::{days, itinerary};

#[derive(Default, Debug)]
struct ParsedArgs {
    day_a: i64,
    day_b: i64,
    dest: Option<String>,
}

pub async fn run(args: &[String], plan_id: String) -> Result<(), String> {
    let parsed = parse_args(args)?;

    let conn = crate::db::connect_write().await?;
    let destination = read_destination(&conn, &plan_id, &parsed.dest).await?;

    // Validate both days exist (mirror TS: throw if missing).
    require_day(&conn, &plan_id, &destination, parsed.day_a, "dayA").await?;
    require_day(&conn, &plan_id, &destination, parsed.day_b, "dayB").await?;

    // Variant rules: allowed = main <-> its own variant, or two trip days.
    let parent_a = days::variant_parent(&conn, &plan_id, &destination, parsed.day_a).await?;
    let parent_b = days::variant_parent(&conn, &plan_id, &destination, parsed.day_b).await?;
    let trip_day_swap = parent_a.is_none() && parent_b.is_none();
    let promote = parent_a == Some(parsed.day_b) || parent_b == Some(parsed.day_a);
    if !trip_day_swap && !promote {
        let fmt = |p: Option<i64>| p.map_or("none (trip day)".to_string(), |m| m.to_string());
        return Err(format!(
            "swap-days refused: day {} (variant_of {}) and day {} (variant_of {}) — allowed pairs are \
             two trip days, or a main day with its own variant",
            parsed.day_a,
            fmt(parent_a),
            parsed.day_b,
            fmt(parent_b)
        ));
    }

    println!("\n🔄 Swapping days:");
    println!("   Destination: {destination}");
    println!("   Day {} ↔ Day {}", parsed.day_a, parsed.day_b);

    // Variants to carry along (trip-day swap only), read BEFORE the content flip.
    let (vars_a, vars_b) = if trip_day_swap {
        (
            days::variants_of(&conn, &plan_id, &destination, parsed.day_a).await?,
            days::variants_of(&conn, &plan_id, &destination, parsed.day_b).await?,
        )
    } else {
        (Vec::new(), Vec::new())
    };

    conn.execute("BEGIN", libsql::params![])
        .await
        .map_err(|e| format!("swap-days BEGIN failed: {e}"))?;
    let outcome: Result<usize, String> = async {
        swap_content(&conn, &plan_id, &destination, parsed.day_a, parsed.day_b).await?;

        // Each side's variants follow their content: variant_of a->b / b->a, date/day_type of the new main.
        let mut repointed: Vec<String> = Vec::new();
        if trip_day_swap {
            let now_db = now_db_datetime();
            let (date_a, type_a) =
                days::date_and_type(&conn, &plan_id, &destination, parsed.day_a).await?;
            let (date_b, type_b) =
                days::date_and_type(&conn, &plan_id, &destination, parsed.day_b).await?;
            for v in &vars_a {
                days::repoint_variant(
                    &conn,
                    &plan_id,
                    &destination,
                    *v,
                    parsed.day_b,
                    &date_b,
                    &type_b,
                    &now_db,
                )
                .await?;
                repointed.push(format!("{v}->{}", parsed.day_b));
            }
            for v in &vars_b {
                days::repoint_variant(
                    &conn,
                    &plan_id,
                    &destination,
                    *v,
                    parsed.day_a,
                    &date_a,
                    &type_a,
                    &now_db,
                )
                .await?;
                repointed.push(format!("{v}->{}", parsed.day_a));
            }
        }

        // touchItinerary — bump updated_at on both day rows.
        touch_day(&conn, &plan_id, &destination, parsed.day_a).await?;
        touch_day(&conn, &plan_id, &destination, parsed.day_b).await?;

        let kv: Vec<(&str, String)> = vec![
            ("day_a", parsed.day_a.to_string()),
            ("day_b", parsed.day_b.to_string()),
            ("variants_repointed", repointed.join(",")),
        ];
        let trip_id = plan_id.replace('-', "_");
        let n = crate::sync_bookings::resync_plan_bookings(&conn, &plan_id, &trip_id).await?;
        execute_event(
            &conn,
            &plan_id,
            &destination,
            "days_swapped",
            "swap-days",
            &format!("D{} ↔ D{}", parsed.day_a, parsed.day_b),
            &kv,
        )
        .await?;
        Ok(n)
    }
    .await;
    let n = match outcome {
        Ok(n) => {
            conn.execute("COMMIT", libsql::params![])
                .await
                .map_err(|e| format!("swap-days COMMIT failed: {e}"))?;
            n
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", libsql::params![]).await;
            return Err(e);
        }
    };
    println!("bookings re-synced ({n})");

    println!("✅ Days swapped successfully");
    // The swap is saved; a failed look-up must not read as a failed swap.
    if let Err(e) =
        crate::check_hours::print_swapped(&conn, &plan_id, &destination, [parsed.day_a, parsed.day_b]).await
    {
        eprintln!("⚠ could not check the new dates: {e}; run travel check-hours --plan-id {plan_id}");
    }
    Ok(())
}

fn parse_args(args: &[String]) -> Result<ParsedArgs, String> {
    let mut p = ParsedArgs::default();
    let mut positional: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--dest" => {
                p.dest = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "missing value for --dest".to_string())?
                        .clone(),
                );
                i += 2;
            }
            f if crate::plan_resolver::is_resolver_flag(f) => {
                // any plan-selection flag (--plan-id / --plan-path / --travel-date /
                // --travel-start / --travel-end) is consumed by the resolver; skip flag + value
                i += 2;
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown argument: {other}"));
            }
            _ => {
                positional.push(a.clone());
                i += 1;
            }
        }
    }
    if positional.len() < 2 {
        return Err("Error: swap-days requires <dayA> <dayB>\nExample: swap-days 2 3".to_string());
    }
    p.day_a = positional[0]
        .parse::<i64>()
        .map_err(|_| "<dayA> must be a positive integer".to_string())?;
    p.day_b = positional[1]
        .parse::<i64>()
        .map_err(|_| "<dayB> must be a positive integer".to_string())?;
    if p.day_a < 1 || p.day_b < 1 {
        return Err("<dayA>/<dayB> must be positive integers".to_string());
    }
    if p.day_a == p.day_b {
        return Err("Error: dayA and dayB must be different".to_string());
    }
    Ok(p)
}

// Swap mutable content between two day_numbers using a temporary
// out-of-range day_number to avoid PK collisions during the flip.
async fn swap_content(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day_a: i64,
    day_b: i64,
) -> Result<(), String> {
    // 1. Day-level fields: theme / theme_zh (theme-only UPDATE, NO updated_at —
    //    the observable updated_at change comes from the separate touch_day
    //    calls the caller runs afterwards).
    let (theme_a, theme_zh_a) = read_day_theme(conn, plan_id, destination, day_a).await?;
    let (theme_b, theme_zh_b) = read_day_theme(conn, plan_id, destination, day_b).await?;
    itinerary::swap_day_theme(conn, plan_id, destination, day_a, &theme_b, &theme_zh_b).await?;
    itinerary::swap_day_theme(conn, plan_id, destination, day_b, &theme_a, &theme_zh_a).await?;
    // Variant labels describe the content too (a promoted variant keeps its label with it).
    let lab_a = days::variant_labels(conn, plan_id, destination, day_a).await?;
    let lab_b = days::variant_labels(conn, plan_id, destination, day_b).await?;
    days::set_variant_labels(conn, plan_id, destination, day_a, &lab_b.0, &lab_b.1).await?;
    days::set_variant_labels(conn, plan_id, destination, day_b, &lab_a.0, &lab_a.1).await?;
    // The excursion flag describes the content (a far-off day trip), so it moves too.
    let exc_a = itinerary::day_excursion(conn, plan_id, destination, day_a)
        .await?
        .unwrap_or(false);
    let exc_b = itinerary::day_excursion(conn, plan_id, destination, day_b)
        .await?
        .unwrap_or(false);
    itinerary::set_day_excursion(conn, plan_id, destination, day_a, exc_b).await?;
    itinerary::set_day_excursion(conn, plan_id, destination, day_b, exc_a).await?;

    // 2. Session- and day-scoped rows: timesofday, activities, session_meals,
    //    session_activities_zh, day_route_segments, day_landmarks. Re-point day_number a → TMP, b → a, TMP → b.
    //    A negative TMP day_number can never collide with a real day and
    //    is removed by the third step.
    itinerary::swap_session_day_numbers(conn, plan_id, destination, day_a, day_b).await?;
    Ok(())
}

async fn require_day(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
    label: &str,
) -> Result<(), String> {
    let mut rows = conn
        .query(
            "SELECT 1 FROM days WHERE plan_id = ?1 AND destination = ?2 AND day_number = ?3",
            libsql::params![plan_id.to_string(), destination.to_string(), day],
        )
        .await
        .map_err(|e| format!("days lookup failed: {e}"))?;
    if rows
        .next()
        .await
        .map_err(|e| format!("days row read failed: {e}"))?
        .is_none()
    {
        return Err(format!("Day {day} not found ({label})"));
    }
    Ok(())
}

async fn read_day_theme(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<(Option<String>, Option<String>), String> {
    let mut rows = conn
        .query(
            "SELECT theme, theme_zh FROM days \
             WHERE plan_id = ?1 AND destination = ?2 AND day_number = ?3",
            libsql::params![plan_id.to_string(), destination.to_string(), day],
        )
        .await
        .map_err(|e| format!("days theme query failed: {e}"))?;
    if let Some(row) = rows
        .next()
        .await
        .map_err(|e| format!("days theme row read failed: {e}"))?
    {
        let theme: Option<String> = row.get(0).ok();
        let theme_zh: Option<String> = row.get(1).ok();
        return Ok((theme, theme_zh));
    }
    Err(format!("Day {day} disappeared"))
}

// ─────────────────────────────────────────────────────────────────
// Shared helpers (mirrors set_activity.rs / set_day_theme.rs)
// ─────────────────────────────────────────────────────────────────

async fn read_destination(
    conn: &Connection,
    plan_id: &str,
    dest_opt: &Option<String>,
) -> Result<String, String> {
    crate::cascade::common::resolve_active_destination(conn, plan_id, dest_opt.as_deref()).await
}

async fn touch_day(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<(), String> {
    itinerary::touch_day(conn, plan_id, destination, day, &now_db_datetime()).await
}

async fn execute_event(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    event_name: &str,
    command_type: &str,
    command_summary: &str,
    kv: &[(&str, String)],
) -> Result<(), String> {
    let now_iso = now_rfc3339();
    let now_db = now_db_datetime();
    let version_before = read_version(conn, plan_id).await?;
    let version_after = version_before + 1;

    let dest_process_so =
        next_dest_process_sort_order(conn, plan_id, destination, "process_5_daily_itinerary")
            .await?;
    let timeline_so = next_timeline_sort_order(conn, plan_id).await?;

    insert_event(
        conn,
        plan_id,
        "dest_process",
        destination,
        "process_5_daily_itinerary",
        dest_process_so,
        event_name,
        &now_iso,
    )
    .await?;
    insert_kv(
        conn,
        plan_id,
        "dest_process",
        destination,
        "process_5_daily_itinerary",
        dest_process_so,
        kv,
    )
    .await?;
    insert_event(
        conn,
        plan_id,
        "timeline",
        "",
        "process_5_daily_itinerary",
        timeline_so,
        event_name,
        &now_iso,
    )
    .await?;
    insert_kv(
        conn,
        plan_id,
        "timeline",
        "",
        "process_5_daily_itinerary",
        timeline_so,
        kv,
    )
    .await?;

    crate::cascade::common::record_operation(
        conn,
        plan_id,
        command_type,
        command_summary,
        version_before,
        version_after,
        &now_db,
    )
    .await?;
    Ok(())
}

async fn read_version(conn: &Connection, plan_id: &str) -> Result<i64, String> {
    let mut rows = conn
        .query(
            "SELECT version FROM plans WHERE plan_id = ?1",
            libsql::params![plan_id.to_string()],
        )
        .await
        .map_err(|e| format!("plans query failed: {e}"))?;
    if let Some(row) = rows
        .next()
        .await
        .map_err(|e| format!("plans row read failed: {e}"))?
    {
        let v: i64 = row
            .get(0)
            .map_err(|e| format!("version col read failed: {e}"))?;
        return Ok(v);
    }
    Err(format!("plans row missing for plan_id={plan_id}"))
}

async fn next_dest_process_sort_order(
    conn: &Connection,
    plan_id: &str,
    dest: &str,
    process_id: &str,
) -> Result<i64, String> {
    let mut rows = conn
        .query(
            "SELECT COALESCE(MAX(sort_order), -1) AS m FROM plan_events \
             WHERE plan_id = ?1 AND scope = 'dest_process' \
               AND destination = ?2 AND process_id = ?3",
            libsql::params![
                plan_id.to_string(),
                dest.to_string(),
                process_id.to_string()
            ],
        )
        .await
        .map_err(|e| format!("plan_events MAX query failed: {e}"))?;
    if let Some(row) = rows
        .next()
        .await
        .map_err(|e| format!("plan_events MAX row read failed: {e}"))?
    {
        let m: i64 = row
            .get(0)
            .map_err(|e| format!("plan_events MAX col read failed: {e}"))?;
        return Ok(m + 1);
    }
    Ok(0)
}

async fn next_timeline_sort_order(conn: &Connection, plan_id: &str) -> Result<i64, String> {
    let mut rows = conn
        .query(
            "SELECT COALESCE(MAX(sort_order), -1) AS m FROM plan_events \
             WHERE plan_id = ?1 AND scope = 'timeline'",
            libsql::params![plan_id.to_string()],
        )
        .await
        .map_err(|e| format!("plan_events MAX(timeline) query failed: {e}"))?;
    if let Some(row) = rows
        .next()
        .await
        .map_err(|e| format!("plan_events MAX(timeline) row read failed: {e}"))?
    {
        let m: i64 = row
            .get(0)
            .map_err(|e| format!("plan_events MAX(timeline) col read failed: {e}"))?;
        return Ok(m + 1);
    }
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
async fn insert_event(
    conn: &Connection,
    plan_id: &str,
    scope: &str,
    destination: &str,
    process_id: &str,
    sort_order: i64,
    event: &str,
    event_at: &str,
) -> Result<(), String> {
    conn.execute(
        "DELETE FROM plan_events \
         WHERE plan_id = ?1 AND scope = ?2 AND destination = ?3 \
           AND process_id = ?4 AND sort_order = ?5",
        libsql::params![
            plan_id.to_string(),
            scope.to_string(),
            destination.to_string(),
            process_id.to_string(),
            sort_order
        ],
    )
    .await
    .map_err(|e| format!("plan_events DELETE failed: {e}"))?;
    conn.execute(
        "INSERT INTO plan_events \
            (plan_id, scope, destination, process_id, sort_order, \
             event, event_at, from_state, to_state) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL)",
        libsql::params![
            plan_id.to_string(),
            scope.to_string(),
            destination.to_string(),
            process_id.to_string(),
            sort_order,
            event.to_string(),
            event_at.to_string()
        ],
    )
    .await
    .map_err(|e| format!("plan_events INSERT failed: {e}"))?;
    Ok(())
}

async fn insert_kv(
    conn: &Connection,
    plan_id: &str,
    scope: &str,
    destination: &str,
    process_id: &str,
    sort_order: i64,
    kv: &[(&str, String)],
) -> Result<(), String> {
    conn.execute(
        "DELETE FROM plan_event_data \
         WHERE plan_id = ?1 AND scope = ?2 AND destination = ?3 \
           AND process_id = ?4 AND sort_order = ?5",
        libsql::params![
            plan_id.to_string(),
            scope.to_string(),
            destination.to_string(),
            process_id.to_string(),
            sort_order
        ],
    )
    .await
    .map_err(|e| format!("plan_event_data DELETE failed: {e}"))?;
    for (k, v) in kv {
        conn.execute(
            "INSERT INTO plan_event_data \
                (plan_id, scope, destination, process_id, sort_order, key, value) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            libsql::params![
                plan_id.to_string(),
                scope.to_string(),
                destination.to_string(),
                process_id.to_string(),
                sort_order,
                k.to_string(),
                v.clone()
            ],
        )
        .await
        .map_err(|e| format!("plan_event_data INSERT failed: {e}"))?;
    }
    Ok(())
}

fn now_rfc3339() -> String {
    let (year, month, day, hour, min, sec, ms) = now_civil();
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{ms:03}Z")
}

fn now_db_datetime() -> String {
    let (year, month, day, hour, min, sec, _) = now_civil();
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}")
}

fn now_civil() -> (i32, u32, u32, u32, u32, u32, u32) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs() as i64;
    let ms = d.subsec_millis();
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d_ = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as u32, d_ as u32, hour, min, sec, ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_ok() {
        let p = parse_args(&["2".to_string(), "3".to_string()]).unwrap();
        assert_eq!(p.day_a, 2);
        assert_eq!(p.day_b, 3);
    }

    #[test]
    fn parse_args_same_day_rejected() {
        assert!(parse_args(&["2".to_string(), "2".to_string()]).is_err());
    }

    #[test]
    fn parse_args_missing() {
        assert!(parse_args(&["2".to_string()]).is_err());
    }

    #[test]
    fn parse_args_with_dest() {
        let p = parse_args(&[
            "1".to_string(),
            "4".to_string(),
            "--dest".to_string(),
            "tokyo_2026".to_string(),
        ])
        .unwrap();
        assert_eq!(p.dest.as_deref(), Some("tokyo_2026"));
    }
}
