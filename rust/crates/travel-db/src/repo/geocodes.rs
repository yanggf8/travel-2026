//! `route_place_geocodes` — the Nominatim result cache `snapshot-maps` reads
//! via `resolve_place`. Manual backfill lives here because Nominatim cannot
//! resolve every localized label (e.g. a Chinese place name in Japan); a
//! hand-verified coordinate entered through `set-place-geocode` must land in
//! the SAME row shape the renderer reads.

use libsql::Connection;

/// Upsert one manually verified coordinate under an existing query key. The
/// caller computes `query_key` with the exact `normalize_place`-based formula
/// `snapshot_maps::resolve_place` reads with, so the row is a guaranteed hit.
/// Replaces any previous entry (including a failure row) for that key.
pub async fn upsert_manual(
    conn: &Connection,
    query_key: &str,
    raw_place: &str,
    lat: f64,
    lon: f64,
    context: &str,
    fetched_at: &str,
) -> Result<u64, String> {
    conn.execute(
        "INSERT INTO route_place_geocodes \
         (query_key, raw_place, lat, lon, display_name, provider, confidence, review, fetched_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, 'manual', 'verified', 1, ?6) \
         ON CONFLICT(query_key) DO UPDATE SET \
         lat = excluded.lat, lon = excluded.lon, raw_place = excluded.raw_place, \
         display_name = excluded.display_name, provider = 'manual', \
         confidence = 'verified', failure_reason = NULL, \
         review = 1, fetched_at = excluded.fetched_at",
        libsql::params![
            query_key.to_string(),
            raw_place.to_string(),
            lat,
            lon,
            format!("{raw_place}, {context}"),
            fetched_at.to_string()
        ],
    )
    .await
    .map_err(|e| format!("route_place_geocodes manual upsert failed: {e}"))
}

/// The stored coordinate under a query key; `None` when there is no row or it holds a failure.
pub async fn coords(conn: &Connection, query_key: &str) -> Result<Option<(f64, f64)>, String> {
    let mut rows = conn
        .query(
            "SELECT lat, lon FROM route_place_geocodes \
             WHERE query_key = ?1 AND lat IS NOT NULL AND lon IS NOT NULL",
            libsql::params![query_key.to_string()],
        )
        .await
        .map_err(|e| format!("route_place_geocodes read failed: {e}"))?;
    let Some(r) = rows.next().await.map_err(|e| format!("route_place_geocodes row failed: {e}"))? else {
        return Ok(None);
    };
    let col = |i| r.get::<f64>(i).map_err(|e| format!("route_place_geocodes column {i}: {e}"));
    Ok(Some((col(0)?, col(1)?)))
}

/// First part of the display name when this position came from an automatic lookup that matched an
/// OSM area (way or relation), whose point is its middle. Hand-set pins never match.
pub async fn area_name(conn: &Connection, raw_place: &str, at: (f64, f64)) -> Result<Option<String>, String> {
    let mut rows = conn
        .query(
            "SELECT COALESCE(display_name, '') FROM route_place_geocodes \
             WHERE raw_place = ?1 COLLATE NOCASE AND provider = 'nominatim' \
             AND osm_type IN ('way', 'relation') AND lat = ?2 AND lon = ?3 LIMIT 1",
            libsql::params![raw_place.trim().to_string(), at.0, at.1],
        )
        .await
        .map_err(|e| format!("route_place_geocodes area read failed: {e}"))?;
    let Some(r) = rows.next().await.map_err(|e| format!("route_place_geocodes area row failed: {e}"))? else {
        return Ok(None);
    };
    let name: String = r.get(0).map_err(|e| format!("route_place_geocodes area column failed: {e}"))?;
    Ok(name.split(',').next().map(|n| n.trim().to_string()).filter(|n| !n.is_empty()))
}
