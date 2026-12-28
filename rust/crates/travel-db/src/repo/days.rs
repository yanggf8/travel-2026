//! `days`-table domain access shared by the itinerary mutations (`set-day-theme`, route segments,
//! …). DAL boundary: owns the `days` domain SQL; the audit triad stays in `travel-cli`.

use libsql::Connection;

/// True if a `days` row exists for `(plan_id, destination, day)`. Mutations require the parent day
/// to pre-exist (scaffolded separately) so a `completed` audit always implies a row actually
/// changed — callers fail loud when this is false.
pub async fn exists(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<bool, String> {
    let mut rows = conn
        .query(
            "SELECT 1 FROM days WHERE plan_id = ?1 AND destination = ?2 AND day_number = ?3",
            libsql::params![plan_id.to_string(), destination.to_string(), day],
        )
        .await
        .map_err(|e| format!("days existence query failed: {e}"))?;
    Ok(rows
        .next()
        .await
        .map_err(|e| format!("days existence row read failed: {e}"))?
        .is_some())
}

/// Day-variant parent: `Ok(None)` = a trip day (`variant_of IS NULL`), `Ok(Some(main))` = a variant
/// of day `main`. `Err` when the day does not exist (fail loud, never a silent "trip day").
pub async fn variant_parent(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<Option<i64>, String> {
    let mut rows = conn
        .query(
            "SELECT variant_of FROM days WHERE plan_id = ?1 AND destination = ?2 AND day_number = ?3",
            libsql::params![plan_id.to_string(), destination.to_string(), day],
        )
        .await
        .map_err(|e| format!("days variant_of query failed: {e}"))?;
    match rows
        .next()
        .await
        .map_err(|e| format!("days variant_of row read failed: {e}"))?
    {
        Some(row) => row
            .get::<Option<i64>>(0)
            .map_err(|e| format!("days variant_of decode failed: {e}")),
        None => Err(format!(
            "day {day} does not exist for plan {plan_id} ({destination})"
        )),
    }
}

/// Day numbers of the variants of `main_day`, ascending.
pub async fn variants_of(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    main_day: i64,
) -> Result<Vec<i64>, String> {
    let mut rows = conn
        .query(
            "SELECT day_number FROM days WHERE plan_id = ?1 AND destination = ?2 \
             AND variant_of = ?3 ORDER BY day_number",
            libsql::params![plan_id.to_string(), destination.to_string(), main_day],
        )
        .await
        .map_err(|e| format!("days variants query failed: {e}"))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .await
        .map_err(|e| format!("days variants row read failed: {e}"))?
    {
        out.push(row.get::<i64>(0).map_err(|e| format!("days variants decode failed: {e}"))?);
    }
    Ok(out)
}

/// Every day variant of a plan (optionally one destination): variant day_number -> (main day,
/// EN label). The label is `None` only on an invariant violation validate already blocks.
pub async fn variant_map(
    conn: &Connection,
    plan_id: &str,
    destination: Option<&str>,
) -> Result<std::collections::HashMap<i64, (i64, Option<String>)>, String> {
    let mut rows = conn
        .query(
            "SELECT day_number, variant_of, variant_label FROM days WHERE plan_id = ?1 \
             AND variant_of IS NOT NULL AND (?2 IS NULL OR destination = ?2)",
            libsql::params![plan_id.to_string(), destination.map(str::to_string)],
        )
        .await
        .map_err(|e| format!("days variant map query failed: {e}"))?;
    let mut out = std::collections::HashMap::new();
    while let Some(row) = rows
        .next()
        .await
        .map_err(|e| format!("days variant map row read failed: {e}"))?
    {
        out.insert(
            row.get::<i64>(0).map_err(|e| format!("days variant map day decode failed: {e}"))?,
            (
                row.get::<i64>(1).map_err(|e| format!("days variant map parent decode failed: {e}"))?,
                row.get::<Option<String>>(2)
                    .map_err(|e| format!("days variant map label decode failed: {e}"))?,
            ),
        );
    }
    Ok(out)
}

/// Every day variant's (main day, EN label, ZH label), optionally for one destination. Labels are
/// `None` only on an invariant violation validate already blocks.
pub async fn variant_label_rows(
    conn: &Connection,
    plan_id: &str,
    destination: Option<&str>,
) -> Result<Vec<(i64, Option<String>, Option<String>)>, String> {
    let mut rows = conn
        .query(
            "SELECT variant_of, variant_label, variant_label_zh FROM days WHERE plan_id = ?1 \
             AND variant_of IS NOT NULL AND (?2 IS NULL OR destination = ?2) ORDER BY day_number",
            libsql::params![plan_id.to_string(), destination.map(str::to_string)],
        )
        .await
        .map_err(|e| format!("days variant labels query failed: {e}"))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .await
        .map_err(|e| format!("days variant labels row read failed: {e}"))?
    {
        let g = |e: libsql::Error| format!("days variant labels decode failed: {e}");
        out.push((
            row.get::<i64>(0).map_err(g)?,
            row.get::<Option<String>>(1).map_err(g)?,
            row.get::<Option<String>>(2).map_err(g)?,
        ));
    }
    Ok(out)
}

/// The earliest MAIN-day date of a plan (`days.date`, variants excluded); None when no main day
/// has a date. `travel verify-site` pins the dashboard clock (`?at=`) to the day before it, so
/// its page checks see the page outside the trip window (no 現在・接下來 card, every block open).
pub async fn first_main_day_date(conn: &Connection, plan_id: &str) -> Result<Option<String>, String> {
    let mut rows = conn
        .query(
            "SELECT MIN(date) FROM days WHERE plan_id = ?1 AND variant_of IS NULL \
             AND date IS NOT NULL AND date <> ''",
            libsql::params![plan_id.to_string()],
        )
        .await
        .map_err(|e| format!("days first-date query failed: {e}"))?;
    match rows.next().await.map_err(|e| format!("days first-date row read failed: {e}"))? {
        Some(row) => row.get::<Option<String>>(0).map_err(|e| format!("days first-date decode failed: {e}")),
        None => Ok(None),
    }
}

/// Every distinct MAIN-day date of a plan (`days.date`, variants excluded), ascending. Empty when
/// no main day has a date. `travel verify-site --at` matches its clock date against this set
/// (not just min/max) to tell whether the pinned page is a during-trip one.
pub async fn main_day_dates(conn: &Connection, plan_id: &str) -> Result<Vec<String>, String> {
    let mut rows = conn
        .query(
            "SELECT DISTINCT date FROM days WHERE plan_id = ?1 AND variant_of IS NULL \
             AND date IS NOT NULL AND date <> '' ORDER BY date",
            libsql::params![plan_id.to_string()],
        )
        .await
        .map_err(|e| format!("days main-dates query failed: {e}"))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(|e| format!("days main-dates row read failed: {e}"))? {
        out.push(row.get::<String>(0).map_err(|e| format!("days main-dates decode failed: {e}"))?);
    }
    Ok(out)
}

/// Next free day_number for plan+destination: `MAX(day_number)+1` over trip days AND variants
/// (1 when the plan has no days yet).
pub async fn next_day_number(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
) -> Result<i64, String> {
    let mut rows = conn
        .query(
            "SELECT COALESCE(MAX(day_number), 0) + 1 FROM days WHERE plan_id = ?1 AND destination = ?2",
            libsql::params![plan_id.to_string(), destination.to_string()],
        )
        .await
        .map_err(|e| format!("days next number query failed: {e}"))?;
    match rows
        .next()
        .await
        .map_err(|e| format!("days next number row read failed: {e}"))?
    {
        Some(row) => row
            .get::<i64>(0)
            .map_err(|e| format!("days next number decode failed: {e}")),
        None => Ok(1),
    }
}

/// (variant_label, variant_label_zh) of one day row (both NULL when unset).
pub async fn variant_labels(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<(Option<String>, Option<String>), String> {
    let mut rows = conn
        .query(
            "SELECT variant_label, variant_label_zh FROM days \
             WHERE plan_id = ?1 AND destination = ?2 AND day_number = ?3",
            libsql::params![plan_id.to_string(), destination.to_string(), day],
        )
        .await
        .map_err(|e| format!("days labels query failed: {e}"))?;
    match rows
        .next()
        .await
        .map_err(|e| format!("days labels row read failed: {e}"))?
    {
        Some(row) => Ok((
            row.get::<Option<String>>(0).map_err(|e| format!("days label decode failed: {e}"))?,
            row.get::<Option<String>>(1).map_err(|e| format!("days label_zh decode failed: {e}"))?,
        )),
        None => Err(format!("day {day} does not exist for plan {plan_id} ({destination})")),
    }
}

/// Overwrite both variant labels of a day (NULL clears); no `updated_at` bump (swap-days touches separately).
pub async fn set_variant_labels(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
    label: &Option<String>,
    label_zh: &Option<String>,
) -> Result<(), String> {
    conn.execute(
        "UPDATE days SET variant_label = ?1, variant_label_zh = ?2 \
         WHERE plan_id = ?3 AND destination = ?4 AND day_number = ?5",
        libsql::params![
            label.clone(),
            label_zh.clone(),
            plan_id.to_string(),
            destination.to_string(),
            day
        ],
    )
    .await
    .map_err(|e| format!("days label update failed: {e}"))?;
    Ok(())
}

/// Re-point the variant `variant_day` at `new_main`, copying the new main's `date`/`day_type`.
pub async fn repoint_variant(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    variant_day: i64,
    new_main: i64,
    date: &Option<String>,
    day_type: &Option<String>,
    now_db: &str,
) -> Result<(), String> {
    conn.execute(
        "UPDATE days SET variant_of = ?1, date = ?2, day_type = ?3, updated_at = ?4 \
         WHERE plan_id = ?5 AND destination = ?6 AND day_number = ?7",
        libsql::params![
            new_main,
            date.clone(),
            day_type.clone(),
            now_db.to_string(),
            plan_id.to_string(),
            destination.to_string(),
            variant_day
        ],
    )
    .await
    .map_err(|e| format!("days variant repoint failed: {e}"))?;
    Ok(())
}

/// Move every `days.date` of a destination so Day 1 falls on `start` (variants move
/// with their main day). Returns (rows moved, number of main days); a plan with no
/// Day 1 yet moves nothing.
pub async fn shift_to_start(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    start: &str,
    now_db: &str,
) -> Result<(u64, i64), String> {
    let mut rows = conn
        .query(
            "SELECT CAST(julianday(?3) - julianday( \
                 (SELECT date FROM days WHERE plan_id = ?1 AND destination = ?2 AND day_number = 1) \
             ) AS INTEGER), \
             (SELECT COUNT(*) FROM days WHERE plan_id = ?1 AND destination = ?2 AND variant_of IS NULL)",
            libsql::params![plan_id.to_string(), destination.to_string(), start.to_string()],
        )
        .await
        .map_err(|e| format!("days shift query failed: {e}"))?;
    let row = rows
        .next()
        .await
        .map_err(|e| format!("days shift row read failed: {e}"))?
        .ok_or("days shift query returned no row")?;
    let delta: Option<i64> = row.get(0).map_err(|e| format!("days shift delta: {e}"))?;
    let main_days: i64 = row.get(1).map_err(|e| format!("days shift count: {e}"))?;
    let delta = match delta {
        Some(d) if d != 0 => d,
        _ => return Ok((0, main_days)),
    };
    let moved = conn
        .execute(
            "UPDATE days SET date = date(date, ?1), updated_at = ?2 \
             WHERE plan_id = ?3 AND destination = ?4 AND date(date) IS NOT NULL",
            libsql::params![
                format!("{delta:+} days"),
                now_db.to_string(),
                plan_id.to_string(),
                destination.to_string()
            ],
        )
        .await
        .map_err(|e| format!("days shift failed: {e}"))?;
    Ok((moved, main_days))
}

/// (date, day_type) of one day row.
pub async fn date_and_type(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<(Option<String>, Option<String>), String> {
    let mut rows = conn
        .query(
            "SELECT date, day_type FROM days WHERE plan_id = ?1 AND destination = ?2 AND day_number = ?3",
            libsql::params![plan_id.to_string(), destination.to_string(), day],
        )
        .await
        .map_err(|e| format!("days date query failed: {e}"))?;
    match rows.next().await.map_err(|e| format!("days date row read failed: {e}"))? {
        Some(row) => Ok((
            row.get::<Option<String>>(0).map_err(|e| format!("days date decode failed: {e}"))?,
            row.get::<Option<String>>(1).map_err(|e| format!("days day_type decode failed: {e}"))?,
        )),
        None => Err(format!("day {day} does not exist for plan {plan_id} ({destination})")),
    }
}

/// Apply a `set-day-theme` write to the `days` row, always bumping `updated_at` to `now_db`:
/// - both `theme` and `theme_zh` present → set both
/// - only `theme` → set theme
/// - only `theme_zh` → set theme_zh
/// - neither → touch `updated_at` only (touchItinerary)
///
/// Bound params only; the SQL variant is chosen by which fields are `Some` (mirrors the prior
/// inline 4-way conditional exactly).
pub async fn set_theme(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
    theme: Option<&str>,
    theme_zh: Option<&str>,
    now_db: &str,
) -> Result<(), String> {
    match (theme, theme_zh) {
        (Some(t), Some(tz)) => {
            conn.execute(
                "UPDATE days SET theme = ?1, theme_zh = ?2, updated_at = ?3 \
                 WHERE plan_id = ?4 AND destination = ?5 AND day_number = ?6",
                libsql::params![
                    t.to_string(),
                    tz.to_string(),
                    now_db.to_string(),
                    plan_id.to_string(),
                    destination.to_string(),
                    day
                ],
            )
            .await
            .map_err(|e| format!("days UPDATE (theme+zh) failed: {e}"))?;
        }
        (Some(t), None) => {
            conn.execute(
                "UPDATE days SET theme = ?1, updated_at = ?2 \
                 WHERE plan_id = ?3 AND destination = ?4 AND day_number = ?5",
                libsql::params![
                    t.to_string(),
                    now_db.to_string(),
                    plan_id.to_string(),
                    destination.to_string(),
                    day
                ],
            )
            .await
            .map_err(|e| format!("days UPDATE (theme) failed: {e}"))?;
        }
        (None, Some(tz)) => {
            conn.execute(
                "UPDATE days SET theme_zh = ?1, updated_at = ?2 \
                 WHERE plan_id = ?3 AND destination = ?4 AND day_number = ?5",
                libsql::params![
                    tz.to_string(),
                    now_db.to_string(),
                    plan_id.to_string(),
                    destination.to_string(),
                    day
                ],
            )
            .await
            .map_err(|e| format!("days UPDATE (theme_zh) failed: {e}"))?;
        }
        (None, None) => {
            conn.execute(
                "UPDATE days SET updated_at = ?1 \
                 WHERE plan_id = ?2 AND destination = ?3 AND day_number = ?4",
                libsql::params![
                    now_db.to_string(),
                    plan_id.to_string(),
                    destination.to_string(),
                    day
                ],
            )
            .await
            .map_err(|e| format!("days UPDATE (touch) failed: {e}"))?;
        }
    }
    Ok(())
}

/// Insert a variant `days` row (status `draft`, `variant_of = main`) plus its four empty
/// `timesofday` sessions. Writes only; the caller owns the transaction and the audit triad.
pub async fn insert_variant_day(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
    date: &Option<String>,
    day_type: &Option<String>,
    main_day: i64,
    label: &str,
    label_zh: &str,
    now_db: &str,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO days (plan_id, destination, day_number, date, theme, day_type, status, \
                           updated_at, variant_of, variant_label, variant_label_zh) \
         VALUES (?1, ?2, ?3, ?4, NULL, ?5, 'draft', ?6, ?7, ?8, ?9)",
        libsql::params![
            plan_id.to_string(),
            destination.to_string(),
            day,
            date.clone(),
            day_type.clone(),
            now_db.to_string(),
            main_day,
            label.to_string(),
            label_zh.to_string()
        ],
    )
    .await
    .map_err(|e| format!("days INSERT failed: {e}"))?;
    insert_sessions(conn, plan_id, destination, day, now_db).await
}

/// The four empty `timesofday` rows of a new day.
async fn insert_sessions(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
    now_db: &str,
) -> Result<(), String> {
    for sess in ["morning", "noon", "afternoon", "evening"] {
        conn.execute(
            "INSERT INTO timesofday (plan_id, destination, day_number, session_type, focus, \
                                     transit_notes, booking_notes, updated_at) \
             VALUES (?1, ?2, ?3, ?4, NULL, NULL, NULL, ?5)",
            libsql::params![
                plan_id.to_string(),
                destination.to_string(),
                day,
                sess,
                now_db.to_string()
            ],
        )
        .await
        .map_err(|e| format!("timesofday INSERT failed: {e}"))?;
    }
    Ok(())
}

/// Insert an empty trip day (status `draft`) with its four sessions. `day` must be free.
/// Writes only; the caller owns the transaction and the audit triad.
pub async fn insert_main_day(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
    date: &str,
    day_type: &str,
    now_db: &str,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO days (plan_id, destination, day_number, date, theme, day_type, status, updated_at) \
         VALUES (?1, ?2, ?3, ?4, NULL, ?5, 'draft', ?6)",
        libsql::params![
            plan_id.to_string(),
            destination.to_string(),
            day,
            date.to_string(),
            day_type.to_string(),
            now_db.to_string()
        ],
    )
    .await
    .map_err(|e| format!("days INSERT failed: {e}"))?;
    insert_sessions(conn, plan_id, destination, day, now_db).await
}

/// One `days` row as the date commands need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayRow {
    pub day: i64,
    pub date: String,
    /// `None` = a trip day; otherwise the main day this is a variant of.
    pub variant_of: Option<i64>,
}

/// Every day of a destination, variants included, by day number.
pub async fn list(conn: &Connection, plan_id: &str, destination: &str) -> Result<Vec<DayRow>, String> {
    let mut rows = conn
        .query(
            "SELECT day_number, date, variant_of FROM days \
             WHERE plan_id = ?1 AND destination = ?2 ORDER BY day_number",
            libsql::params![plan_id.to_string(), destination.to_string()],
        )
        .await
        .map_err(|e| format!("days list query failed: {e}"))?;
    let g = |e: libsql::Error| format!("days list decode failed: {e}");
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(g)? {
        out.push(DayRow {
            day: row.get(0).map_err(g)?,
            date: row.get::<Option<String>>(1).map_err(g)?.unwrap_or_default(),
            variant_of: row.get(2).map_err(g)?,
        });
    }
    Ok(out)
}

/// Tables whose rows belong to a day through (plan_id, destination, day_number).
const DAY_TABLES: &[&str] = &[
    "days",
    "timesofday",
    "activities",
    "session_meals",
    "session_activities_zh",
    "day_route_segments",
    "day_route_segment_via",
    "day_landmarks",
    "day_weather_sessions",
];

/// Give days new numbers, with everything that hangs on them: all `(old, new)` pairs at
/// once, so a chain like 5->6, 6->7 cannot collide. Voucher and note links move too.
/// Map images are keyed by number outside this database; the caller purges them.
pub async fn renumber(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    moves: &[(i64, i64)],
) -> Result<(), String> {
    if moves.is_empty() {
        return Ok(());
    }
    let case = |column: &str| {
        let arms: String = moves.iter().map(|(old, new)| format!(" WHEN {old} THEN {new}")).collect();
        let olds: Vec<String> = moves.iter().map(|(old, _)| old.to_string()).collect();
        (format!("CASE {column}{arms} END"), olds.join(","))
    };
    let run = |sql: String, with_dest: bool| async move {
        let mut binds = vec![libsql::Value::Text(plan_id.to_string())];
        if with_dest {
            binds.push(libsql::Value::Text(destination.to_string()));
        }
        conn.execute(&sql, binds).await.map(|_| ()).map_err(|e| format!("day renumber failed: {e} [{sql}]"))
    };
    // Through negative numbers: a primary key never sees two days with one number.
    let (new, olds) = case("day_number");
    let scoped = "plan_id = ?1 AND destination = ?2";
    for (table, scope, with_dest) in DAY_TABLES
        .iter()
        .map(|t| (*t, scoped, true))
        .chain([("plan_document_days", "plan_id = ?1", false)])
    {
        run(format!("UPDATE {table} SET day_number = -({new}) WHERE {scope} AND day_number IN ({olds})"), with_dest)
            .await?;
        run(format!("UPDATE {table} SET day_number = -day_number WHERE {scope} AND day_number < 0"), with_dest)
            .await?;
    }
    let (new, olds) = case("variant_of");
    run(format!("UPDATE days SET variant_of = {new} WHERE {scoped} AND variant_of IN ({olds})"), true).await?;
    let (new, olds) = case("attached_day_number");
    run(
        format!(
            "UPDATE notes SET attached_day_number = {new} WHERE attached_plan_id = ?1 \
             AND (attached_destination = ?2 OR attached_destination IS NULL) AND attached_day_number IN ({olds})"
        ),
        true,
    )
    .await
}

/// Set the date and type of a trip day and of its variants.
pub async fn set_date_and_type(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    main_day: i64,
    date: &str,
    day_type: &str,
    now_db: &str,
) -> Result<(), String> {
    conn.execute(
        "UPDATE days SET date = ?1, day_type = ?2, updated_at = ?3 \
         WHERE plan_id = ?4 AND destination = ?5 AND (day_number = ?6 OR variant_of = ?6)",
        libsql::params![
            date.to_string(),
            day_type.to_string(),
            now_db.to_string(),
            plan_id.to_string(),
            destination.to_string(),
            main_day
        ],
    )
    .await
    .map_err(|e| format!("days date update failed: {e}"))?;
    Ok(())
}

/// What a day holds, one line each (`noon meal: ...`), for a person to read before it is
/// deleted. Empty for a blank day.
pub async fn contents(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<Vec<String>, String> {
    const W: &str = "plan_id = ?1 AND destination = ?2 AND day_number = ?3";
    let sql = format!(
        "SELECT 0 AS o, 0 AS s, 'theme' AS what, COALESCE(NULLIF(theme_zh, ''), theme) AS body FROM days WHERE {W} \
         UNION ALL SELECT 1, {slot}, session_type || ' focus', COALESCE(NULLIF(focus_zh, ''), focus) FROM timesofday WHERE {W} \
         UNION ALL SELECT 2, {slot}, session_type || ' transit note', COALESCE(NULLIF(transit_notes_zh, ''), transit_notes) FROM timesofday WHERE {W} \
         UNION ALL SELECT 3, {slot}, session_type || ' booking note', booking_notes FROM timesofday WHERE {W} \
         UNION ALL SELECT 4, {slot} * 100 + sort_order, session_type || ' activity', title FROM activities WHERE {W} \
         UNION ALL SELECT 5, {slot} * 100 + sort_order, session_type || ' meal', meal FROM session_meals WHERE {W} \
         UNION ALL SELECT 6, sort_order, 'route', from_place || ' -> ' || to_place FROM day_route_segments WHERE {W} \
         ORDER BY 1, 2",
        slot = "CASE session_type WHEN 'morning' THEN 0 WHEN 'noon' THEN 1 WHEN 'afternoon' THEN 2 ELSE 3 END",
    );
    labelled(conn, &sql, plan_id, destination, day).await
}

/// Why a day may not be deleted besides a trip record: booked activities, vouchers and
/// notes filed under it.
pub async fn commitments(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<Vec<String>, String> {
    labelled(
        conn,
        "SELECT 0, sort_order, 'booked activity', title || COALESCE(' (' || NULLIF(booking_ref, '') || ')', '') \
           FROM activities WHERE plan_id = ?1 AND destination = ?2 AND day_number = ?3 \
           AND (booking_status = 'booked' OR COALESCE(booking_ref, '') <> '') \
         UNION ALL SELECT 1, 0, 'document', doc_key FROM plan_document_days WHERE plan_id = ?1 AND day_number = ?3 \
         UNION ALL SELECT 2, 0, 'note', COALESCE(NULLIF(title, ''), substr(body, 1, 40), id) FROM notes \
           WHERE attached_plan_id = ?1 AND (attached_destination = ?2 OR attached_destination IS NULL) \
           AND attached_day_number = ?3 AND deleted_at IS NULL \
         ORDER BY 1, 2",
        plan_id,
        destination,
        day,
    )
    .await
}

async fn labelled(
    conn: &Connection,
    sql: &str,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<Vec<String>, String> {
    let mut rows = conn
        .query(sql, libsql::params![plan_id.to_string(), destination.to_string(), day])
        .await
        .map_err(|e| format!("day {day} contents query failed: {e}"))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(|e| e.to_string())? {
        let what: String = row.get(2).map_err(|e| e.to_string())?;
        let body: Option<String> = row.get(3).map_err(|e| e.to_string())?;
        if let Some(body) = body.filter(|b| !b.trim().is_empty()) {
            out.push(format!("{what}: {}", body.replace('\n', " / ")));
        }
    }
    Ok(out)
}

/// Delete one day row and every child row it owns (activity_tags first, `days` last).
/// Refuses first when the day holds any trip record — row statuses OR a written
/// session summary (spec X3; `Day` scope covers both).
pub async fn delete_day_content(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    day: i64,
) -> Result<(), String> {
    crate::repo::records::ensure_unrecorded(
        conn,
        plan_id,
        destination,
        crate::repo::records::RecordScope::Day { day },
    )
    .await?;
    conn.execute(
        "DELETE FROM activity_tags WHERE activity_id IN \
            (SELECT id FROM activities WHERE plan_id = ?1 AND destination = ?2 AND day_number = ?3)",
        libsql::params![plan_id.to_string(), destination.to_string(), day],
    )
    .await
    .map_err(|e| format!("activity_tags delete failed: {e}"))?;
    for tbl in [
        "activities",
        "session_meals",
        "session_activities_zh",
        "timesofday",
        "day_route_segment_via",
        "day_route_segments",
        "day_landmarks",
        "day_weather_sessions",
        "days",
    ] {
        conn.execute(
            &format!("DELETE FROM {tbl} WHERE plan_id = ?1 AND destination = ?2 AND day_number = ?3"),
            libsql::params![plan_id.to_string(), destination.to_string(), day],
        )
        .await
        .map_err(|e| format!("{tbl} delete failed: {e}"))?;
    }
    Ok(())
}
