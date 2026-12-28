// `travel set-dates` cascade write — date-anchor change trigger.
//
// Implements the write side of `process_1_date_anchor_change` for the
// `set-dates` command. This module is the Phase 4 port of the TS
// StateManager.setDateAnchor() + saveWithTracking('set-dates', ...) path,
// scoped to the date-change cascade only.
//
// Read the plan's spec — what this module must write and must NOT write
// is a strict list. The acceptance gate is byte-for-byte row parity
// against `npm run travel -- set-dates ...` for the disposable
// `test-set-dates-2026` plan (modulo volatile fields listed below).
//
// Writes (on the ACTIVE destination only):
//   1. date_anchors              — UPDATE start_date / end_date / days
//   1b. days.date                — shift every day so Day 1 = start_date; when the number
//                                  of days changes, add/drop/renumber days (`Change`)
//   2. cascade_dirty_flags       — flip dirty=1 for the 4 date-dependent
//                                  processes: process_3_4_packages,
//                                  process_3_transportation,
//                                  process_4_accommodation,
//                                  process_5_daily_itinerary
//   3. plan_events               — INSERT new event rows (date_anchor_changed
//                                  + 4 marked_dirty on dest_process; 1
//                                  date_anchor_changed + 1
//                                  marked_global_dirty + 4 marked_dirty
//                                  on timeline) — see assign_sort_order()
//                                  for the bucket ordering rule
//   4. plan_event_data           — INSERT KV child rows for each new event
//   5. operation_runs            — INSERT 1 row, command_type='set-dates'
//   6. plans.version             — +1 (atomic bump inside this function)
//
// Does NOT write:
//   - process_statuses         (cascade only marks dirty, does NOT reset
//                               status — P3/P4/P5 keep booked/researched)
//   - plan_root_date_anchor    (set-dates does not touch P1 root anchor)
//
// Volatile fields (ignored during diff):
//   - updated_at on every row
//   - operation_runs.run_id / started_at / completed_at
//   - plan_events.event_at and the event data payload
//
// Sort-order assignment (mirrors the TS in-memory append behavior):
//   - dest_process events:  per-(destination, process_id) bucket, assign
//     max(existing sort_order) + 1, +2, ... in emission order.
//   - timeline events:  GLOBAL timeline array index — assign
//     max(existing sort_order over ALL timeline rows) + 1, +2, ... in
//     emission order. TS does the same because timeline events share one
//     in-memory array indexed by append position.

use super::common::{
    insert_event, insert_kv_rows, next_dest_process_sort_order, next_timeline_sort_order,
    now_db_datetime, now_rfc3339, read_version, record_operation,
};
use libsql::Connection;

/// The 4 date-dependent processes that get cascade-marked dirty on
/// `set-dates`. Mirrors state-manager.ts setDateAnchor() lines 620-625.
///
/// `process_3_*` is expanded via plan_schema_contract_nodes in the TS
/// cascade runner (wildcard.ts). The two concrete process_ids for our
/// test plans (and the live data) are:
///   - process_3_transportation
///   - process_3_4_packages
const DATE_DEPENDENT_DIRTY_TARGETS: &[&str] = &[
    "process_3_4_packages",
    "process_3_transportation",
    "process_4_accommodation",
    "process_5_daily_itinerary",
];

/// Which itinerary days a new date range adds and drops, and the numbers the others get.
/// Trip days are numbered 1..n in order, variants after them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    /// Numbers of the new, empty trip days (new numbering).
    pub added: Vec<i64>,
    /// Trip days to delete, each with its variants (old numbering).
    pub dropped: Vec<i64>,
    /// (old, new) numbers of the days that keep their content but move.
    pub moves: Vec<(i64, i64)>,
    /// Trip days after the change.
    pub total: i64,
}

impl Change {
    pub fn is_none(&self) -> bool {
        self.added.is_empty() && self.dropped.is_empty()
    }

    /// Day numbers whose map images would show another day afterwards.
    pub fn reused_numbers(&self) -> Vec<i64> {
        let mut out: Vec<i64> = self.moves.iter().flat_map(|(a, b)| [*a, *b]).collect();
        out.extend(&self.added);
        out.extend(&self.dropped);
        out.sort_unstable();
        out.dedup();
        out
    }
}

fn day_type(rank: i64, total: i64) -> &'static str {
    match rank {
        1 => "arrival",
        r if r == total => "departure",
        _ => "full",
    }
}

/// Write a `Change` to the itinerary tables: delete, renumber, insert, then date every day.
async fn apply_days(
    conn: &Connection,
    plan_id: &str,
    dest: &str,
    start: &str,
    change: &Change,
    now_db: &str,
) -> Result<(), String> {
    use travel_db::repo::days;
    let first = chrono::NaiveDate::parse_from_str(start, "%Y-%m-%d").map_err(|e| format!("{start}: {e}"))?;
    let date = |rank: i64| (first + chrono::Duration::days(rank - 1)).to_string();
    for main in &change.dropped {
        for variant in days::variants_of(conn, plan_id, dest, *main).await? {
            days::delete_day_content(conn, plan_id, dest, variant).await?;
        }
        days::delete_day_content(conn, plan_id, dest, *main).await?;
    }
    days::renumber(conn, plan_id, dest, &change.moves).await?;
    for day in &change.added {
        days::insert_main_day(conn, plan_id, dest, *day, &date(*day), day_type(*day, change.total), now_db)
            .await?;
    }
    for day in 1..=change.total {
        days::set_date_and_type(conn, plan_id, dest, day, &date(day), day_type(day, change.total), now_db)
            .await?;
    }
    Ok(())
}

/// Execute the date-anchor change write for `set-dates`. The caller owns the transaction.
///
/// `old_start` / `old_end` are the previous values read from
/// `date_anchors` before the UPDATE. They populate the
/// `from_dates` field in the event payload. `None` if there was no
/// prior anchor.
///
/// Returns how many itinerary days got a new date by a plain shift (0 when `change` adds or
/// drops days: every day is dated anew then).
#[allow(clippy::too_many_arguments)]
pub async fn execute(
    conn: &Connection,
    plan_id: &str,
    active_dest: &str,
    start: &str,
    end: &str,
    days: i64,
    reason: Option<&str>,
    old_start: Option<&str>,
    old_end: Option<&str>,
    change: &Change,
) -> Result<u64, String> {
    let now_iso = now_rfc3339();
    let now_db = now_db_datetime();

    // 1. Read current plans.version (we need it for operation_runs + the
    //    bump). Fail loud if the plan row is missing.
    let version_before = read_version(conn, plan_id).await.map_err(|e| e.to_string())?;
    let version_after = version_before + 1;

    // 2. UPDATE date_anchors (PK = plan_id + destination; UPDATE is safe,
    //    no ghost rows).
    conn.execute(
        "UPDATE date_anchors \
         SET start_date = ?1, end_date = ?2, days = ?3, updated_at = ?4 \
         WHERE plan_id = ?5 AND destination = ?6",
        libsql::params![
            start.to_string(),
            end.to_string(),
            days,
            now_db.clone(),
            plan_id.to_string(),
            active_dest.to_string()
        ],
    )
    .await.map_err(|e| e.to_string())?;

    // 2b. Keep the itinerary's own dates in step with the anchor: the dashboard,
    //     check-hours and the weather commands all read `days.date`.
    let moved = if change.is_none() {
        travel_db::repo::days::shift_to_start(conn, plan_id, active_dest, start, &now_db).await?.0
    } else {
        apply_days(conn, plan_id, active_dest, start, change, &now_db).await?;
        // Activity booking keys embed the day number.
        let trip_id = plan_id.replace('-', "_");
        crate::sync_bookings::resync_plan_bookings(conn, plan_id, &trip_id).await?;
        0
    };

    // 3. Flip dirty=1 for the 4 date-dependent processes on the active
    //    destination. The TS cascade does NOT touch process_statuses.
    for proc in DATE_DEPENDENT_DIRTY_TARGETS {
        conn.execute(
            "UPDATE cascade_dirty_flags \
             SET dirty = 1, last_changed = ?1 \
             WHERE plan_id = ?2 AND destination = ?3 AND process_id = ?4",
            libsql::params![
                now_iso.clone(),
                plan_id.to_string(),
                active_dest.to_string(),
                proc.to_string()
            ],
        )
        .await.map_err(|e| e.to_string())?;
    }

    // 4. Compute sort_order for new events. See module docstring for the
    //    bucket rule.
    let dest_process_p1_so = next_dest_process_sort_order(
        conn, plan_id, active_dest, "process_1_date_anchor",
    )
    .await.map_err(|e| e.to_string())?;
    let dest_process_p34_so = next_dest_process_sort_order(
        conn, plan_id, active_dest, "process_3_4_packages",
    )
    .await.map_err(|e| e.to_string())?;
    let dest_process_p3t_so = next_dest_process_sort_order(
        conn, plan_id, active_dest, "process_3_transportation",
    )
    .await.map_err(|e| e.to_string())?;
    let dest_process_p4_so = next_dest_process_sort_order(
        conn, plan_id, active_dest, "process_4_accommodation",
    )
    .await.map_err(|e| e.to_string())?;
    let dest_process_p5_so = next_dest_process_sort_order(
        conn, plan_id, active_dest, "process_5_daily_itinerary",
    )
    .await.map_err(|e| e.to_string())?;
    let timeline_base = next_timeline_sort_order(conn, plan_id).await.map_err(|e| e.to_string())?;

    let reason_value = reason.unwrap_or("User updated dates").to_string();
    let from_dates = match (old_start, old_end) {
        (Some(s), Some(e)) => format!("{s} to {e}"),
        _ => "null".to_string(),
    };
    let to_dates = format!("{start} to {end}");
    let mut anchor_kv = vec![
        ("days", days.to_string()),
        ("end", end.to_string()),
        ("from_dates", from_dates),
        ("reason", reason_value),
        ("start", start.to_string()),
        ("to_dates", to_dates),
    ];
    let numbers = |v: &[i64]| v.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(",");
    if !change.is_none() {
        anchor_kv.push(("days_added", numbers(&change.added)));
        anchor_kv.push(("days_dropped", numbers(&change.dropped)));
        anchor_kv.push((
            "days_renumbered",
            change.moves.iter().map(|(a, b)| format!("{a}->{b}")).collect::<Vec<_>>().join(","),
        ));
    }

    // 5. INSERT new plan_events rows. The TS path emits them in a
    //    specific order; the sort_order bucket is per-group.
    //
    //    dest_process group (one bucket per (dest, process_id)):
    //      - process_1_date_anchor   -> date_anchor_changed (1)
    //      - process_3_4_packages    -> marked_dirty           (4 dirty events)
    //      - process_3_transportation
    //      - process_4_accommodation
    //      - process_5_daily_itinerary
    //
    //    timeline group (GLOBAL bucket, one shared index):
    //      - process_1_date_anchor   -> date_anchor_changed
    //      - process_1_date_anchor   -> marked_global_dirty
    //      - process_3_transportation -> marked_dirty
    //      - process_3_4_packages    -> marked_dirty
    //      - process_4_accommodation -> marked_dirty
    //      - process_5_daily_itinerary -> marked_dirty

    // --- dest_process: process_1_date_anchor date_anchor_changed ---
    insert_event(
        conn,
        plan_id,
        "dest_process",
        active_dest,
        "process_1_date_anchor",
        dest_process_p1_so,
        "date_anchor_changed",
        &now_iso,
        None,
        None,
    )
    .await.map_err(|e| e.to_string())?;
    insert_kv_rows(
        conn,
        plan_id,
        "dest_process",
        active_dest,
        "process_1_date_anchor",
        dest_process_p1_so,
        &anchor_kv,
    )
    .await.map_err(|e| e.to_string())?;

    // --- dest_process: marked_dirty × 4 (in TS emission order:
    //     P3 transport, P3+4 packages, P4 accommodation, P5 itinerary) ---
    // (TS emits them in the same order as DATE_DEPENDENT_DIRTY_TARGETS:
    //  process_3_4_packages, process_3_transportation, process_4_accommodation,
    //  process_5_daily_itinerary. That is the same loop order.)
    let dest_dirty_targets: &[(&str, i64)] = &[
        ("process_3_4_packages", dest_process_p34_so),
        ("process_3_transportation", dest_process_p3t_so),
        ("process_4_accommodation", dest_process_p4_so),
        ("process_5_daily_itinerary", dest_process_p5_so),
    ];
    for (proc, so) in dest_dirty_targets {
        insert_event(
            conn,
            plan_id,
            "dest_process",
            active_dest,
            proc,
            *so,
            "marked_dirty",
            &now_iso,
            None,
            None,
        )
        .await.map_err(|e| e.to_string())?;
        insert_kv_rows(
            conn,
            plan_id,
            "dest_process",
            active_dest,
            proc,
            *so,
            &[("dirty", "true".to_string())],
        )
        .await.map_err(|e| e.to_string())?;
    }

    // --- timeline: 6 events appended in this order ---
    let timeline_events: &[(&str, &str)] = &[
        ("process_1_date_anchor", "date_anchor_changed"),
        ("process_1_date_anchor", "marked_global_dirty"),
        ("process_3_transportation", "marked_dirty"),
        ("process_3_4_packages", "marked_dirty"),
        ("process_4_accommodation", "marked_dirty"),
        ("process_5_daily_itinerary", "marked_dirty"),
    ];
    for (i, (proc, evt)) in timeline_events.iter().enumerate() {
        let so = timeline_base + i as i64;
        insert_event(
            conn,
            plan_id,
            "timeline",
            "",
            proc,
            so,
            evt,
            &now_iso,
            None,
            None,
        )
        .await.map_err(|e| e.to_string())?;
        let kv: &[(&str, String)] = match *evt {
            "date_anchor_changed" => &anchor_kv,
            "marked_dirty" | "marked_global_dirty" => &[
                ("dirty", "true".to_string()),
            ],
            _ => &[],
        };
        insert_kv_rows(
            conn,
            plan_id,
            "timeline",
            "",
            proc,
            so,
            kv,
        )
        .await.map_err(|e| e.to_string())?;
    }

    // 6+7. INSERT operation_runs (append-only) + bump plans.version, via the
    //       shared audit-triad back-half helper.
    let summary = format!("{start} {end}");
    record_operation(
        conn,
        plan_id,
        "set-dates",
        &summary,
        version_before,
        version_after,
        &now_db,
    )
    .await?;

    Ok(moved)
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Mirrors state-manager.ts setDateAnchor lines 620-625 — the order
    /// matches the emission order used by the cascade loop.
    #[test]
    fn dirty_targets_match_ts() {
        assert_eq!(
            DATE_DEPENDENT_DIRTY_TARGETS,
            &[
                "process_3_4_packages",
                "process_3_transportation",
                "process_4_accommodation",
                "process_5_daily_itinerary",
            ]
        );
    }

}
