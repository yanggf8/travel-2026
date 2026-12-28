//! `global_config` — single values that hold for every plan, one row per key.

use libsql::Connection;

pub async fn get(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    let mut rows = conn
        .query("SELECT value FROM global_config WHERE key = ?1", libsql::params![key.to_string()])
        .await
        .map_err(|e| format!("global_config query failed: {e}"))?;
    match rows.next().await.map_err(|e| e.to_string())? {
        Some(row) => Ok(Some(row.get::<String>(0).map_err(|e| e.to_string())?)),
        None => Ok(None),
    }
}

pub async fn set(conn: &Connection, key: &str, value: &str, now_db: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO global_config (key, value, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        libsql::params![key.to_string(), value.to_string(), now_db.to_string()],
    )
    .await
    .map_err(|e| format!("global_config upsert failed: {e}"))?;
    Ok(())
}
