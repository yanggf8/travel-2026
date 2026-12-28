//! `place_hours` — opening hours and closing days of a shop or sight, one row per place,
//! shared by every plan. A meal finds its row through the name after its `map:` marker, an
//! activity through its title. Global reference data edited by `travel set-place-hours`;
//! the `catalog_runs` audit row stays in `travel-cli`.

use libsql::Connection;

/// '' in `hours`, `closed_weekdays` and `closed_holidays` means unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaceHours {
    pub place: String,
    /// `11:00-15:00` or `11:00-14:00,17:00-21:00`.
    pub hours: String,
    /// `Wed,Thu`, or `none` when it closes on no fixed weekday.
    pub closed_weekdays: String,
    /// `closed` or `open` on public holidays.
    pub closed_holidays: String,
    pub source: String,
    pub checked_on: String,
    pub note: String,
}

pub async fn list(conn: &Connection) -> Result<Vec<PlaceHours>, String> {
    let mut rows = conn
        .query(
            "SELECT place, hours, closed_weekdays, closed_holidays, source, checked_on, note \
             FROM place_hours ORDER BY place",
            (),
        )
        .await
        .map_err(|e| format!("place_hours query failed: {e}"))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().await.map_err(|e| e.to_string())? {
        let text = |i: i32| r.get::<String>(i).map_err(|e| format!("place_hours column {i}: {e}"));
        out.push(PlaceHours {
            place: text(0)?,
            hours: text(1)?,
            closed_weekdays: text(2)?,
            closed_holidays: text(3)?,
            source: text(4)?,
            checked_on: text(5)?,
            note: text(6)?,
        });
    }
    Ok(out)
}

pub async fn upsert(conn: &Connection, row: &PlaceHours, now_db: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO place_hours \
            (place, hours, closed_weekdays, closed_holidays, source, checked_on, note, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT(place) DO UPDATE SET hours = excluded.hours, \
            closed_weekdays = excluded.closed_weekdays, closed_holidays = excluded.closed_holidays, \
            source = excluded.source, checked_on = excluded.checked_on, note = excluded.note, \
            updated_at = excluded.updated_at",
        libsql::params![
            row.place.clone(),
            row.hours.clone(),
            row.closed_weekdays.clone(),
            row.closed_holidays.clone(),
            row.source.clone(),
            row.checked_on.clone(),
            row.note.clone(),
            now_db.to_string()
        ],
    )
    .await
    .map_err(|e| format!("place_hours upsert failed: {e}"))?;
    Ok(())
}

/// Returns rows deleted.
pub async fn delete(conn: &Connection, place: &str) -> Result<u64, String> {
    conn.execute("DELETE FROM place_hours WHERE place = ?1", libsql::params![place.to_string()])
        .await
        .map_err(|e| format!("place_hours delete failed: {e}"))
}
