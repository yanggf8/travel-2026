//! `holidays` — official calendars per country. Taiwan's file has a row for every day of the
//! year, Japan's only the holidays, so a holiday is always `is_holiday = 2` WITH a name.

use libsql::Connection;

/// Country key in `holidays` for a destination, from its currency (the same test that
/// separates domestic trips). `None` when no calendar is known for it.
pub async fn country_of(conn: &Connection, destination: &str) -> Result<Option<&'static str>, String> {
    let mut rows = conn
        .query(
            "SELECT currency FROM destination_config WHERE slug = ?1",
            libsql::params![destination.to_string()],
        )
        .await
        .map_err(|e| format!("destination_config query failed: {e}"))?;
    let currency: String = match rows.next().await.map_err(|e| e.to_string())? {
        Some(row) => row.get(0).map_err(|e| e.to_string())?,
        None => return Ok(None),
    };
    Ok(match currency.as_str() {
        "JPY" => Some("japan"),
        "TWD" => Some("taiwan"),
        _ => None,
    })
}

/// (date, name) of the public holidays of one year; `None` when that year is not loaded.
pub async fn named(
    conn: &Connection,
    country: &str,
    year: i32,
) -> Result<Option<Vec<(String, String)>>, String> {
    let mut rows = conn
        .query(
            "SELECT date, name, is_holiday FROM holidays \
             WHERE country = ?1 AND date >= ?2 AND date <= ?3 ORDER BY date",
            libsql::params![country.to_string(), format!("{year}-01-01"), format!("{year}-12-31")],
        )
        .await
        .map_err(|e| format!("holidays query failed: {e}"))?;
    let (mut loaded, mut out) = (false, Vec::new());
    while let Some(r) = rows.next().await.map_err(|e| e.to_string())? {
        loaded = true;
        let name: Option<String> = r.get(1).map_err(|e| e.to_string())?;
        let flag: i64 = r.get(2).map_err(|e| e.to_string())?;
        if let Some(name) = name.filter(|n| flag == 2 && !n.is_empty()) {
            out.push((r.get(0).map_err(|e| e.to_string())?, name));
        }
    }
    Ok(loaded.then_some(out))
}
