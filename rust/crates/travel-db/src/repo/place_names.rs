//! `place_names_zh` — the Chinese display name of a route stop label, per
//! destination. Read by the dashboard's ZH page and by `verify-site`.

use libsql::{params, Connection};
use std::collections::HashMap;

pub async fn upsert(conn: &Connection, destination: &str, place: &str, name_zh: &str) -> Result<u64, String> {
    conn.execute(
        "INSERT INTO place_names_zh (destination, place, name_zh) VALUES (?1, ?2, ?3) \
         ON CONFLICT(destination, place) DO UPDATE SET name_zh = excluded.name_zh",
        params![destination.to_string(), place.to_string(), name_zh.to_string()],
    )
    .await
    .map_err(|e| format!("place_names_zh upsert failed: {e}"))
}

pub async fn delete(conn: &Connection, destination: &str, place: &str) -> Result<u64, String> {
    conn.execute(
        "DELETE FROM place_names_zh WHERE destination = ?1 AND place = ?2",
        params![destination.to_string(), place.to_string()],
    )
    .await
    .map_err(|e| format!("place_names_zh delete failed: {e}"))
}

/// place label → Chinese name for one destination.
pub async fn load(conn: &Connection, destination: &str) -> Result<HashMap<String, String>, String> {
    let mut rows = conn
        .query(
            "SELECT place, name_zh FROM place_names_zh WHERE destination = ?1",
            params![destination.to_string()],
        )
        .await
        .map_err(|e| format!("place_names_zh query failed: {e}"))?;
    let mut out = HashMap::new();
    while let Some(r) = rows.next().await.map_err(|e| format!("place_names_zh read failed: {e}"))? {
        let col = |i| r.get::<String>(i).map_err(|e| format!("place_names_zh column failed: {e}"));
        out.insert(col(0)?, col(1)?);
    }
    Ok(out)
}
