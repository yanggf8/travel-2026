//! Every piece of text the dashboard shows for a plan, with where it sits — read-only, for
//! finding wording that a change left behind.

use libsql::Connection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanText {
    /// e.g. `day 6 noon focus_zh`, `FIT note settour`, `plan name`.
    pub place: String,
    pub text: String,
}

impl PlanText {
    /// The day the text sits on; `None` for plan-wide text.
    pub fn day(&self) -> Option<i64> {
        self.place.strip_prefix("day ")?.split(' ').next()?.parse().ok()
    }
}

const SQL: &str = "\
SELECT 'plan name', display_name FROM plan_destinations WHERE plan_id = ?1 AND slug = ?2 \
UNION ALL SELECT 'day ' || day_number || ' theme', theme FROM days WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' theme_zh', theme_zh FROM days WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' ' || session_type || ' focus', focus FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' ' || session_type || ' focus_zh', focus_zh FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' ' || session_type || ' transit', transit_notes FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' ' || session_type || ' transit_zh', transit_notes_zh FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' ' || session_type || ' booking', booking_notes FROM timesofday WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' ' || session_type || ' activity_zh', activity FROM session_activities_zh WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' ' || session_type || ' meal', meal FROM session_meals WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' ' || session_type || ' activity', title FROM activities WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' ' || session_type || ' activity notes', notes FROM activities WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' route ' || sort_order, notes FROM day_route_segments WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' route ' || sort_order || ' from', from_place FROM day_route_segments WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'day ' || day_number || ' route ' || sort_order || ' to', to_place FROM day_route_segments WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'FIT note ' || COALESCE(NULLIF(source_id, ''), '(comparison)') || ' zh', body_zh FROM plan_fit_notes WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'FIT note ' || COALESCE(NULLIF(source_id, ''), '(comparison)') || ' en', body_en FROM plan_fit_notes WHERE plan_id = ?1 AND destination = ?2 \
UNION ALL SELECT 'hotel notes', notes FROM hotels WHERE plan_id = ?1 AND destination = ?2";

/// Non-empty texts only.
pub async fn list(conn: &Connection, plan_id: &str, destination: &str) -> Result<Vec<PlanText>, String> {
    let mut rows = conn
        .query(SQL, libsql::params![plan_id.to_string(), destination.to_string()])
        .await
        .map_err(|e| format!("plan text query failed: {e}"))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().await.map_err(|e| format!("plan text row failed: {e}"))? {
        let text = r.get::<Option<String>>(1).map_err(|e| format!("plan text column failed: {e}"))?;
        if let Some(text) = text.filter(|t| !t.trim().is_empty()) {
            let place = r.get(0).map_err(|e| format!("plan text place failed: {e}"))?;
            out.push(PlanText { place, text });
        }
    }
    Ok(out)
}

/// `(title, lat, lon)` of every activity that carries its own pin.
pub async fn pinned_activities(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
) -> Result<Vec<(String, f64, f64)>, String> {
    let mut rows = conn
        .query(
            "SELECT title, lat, lon FROM activities WHERE plan_id = ?1 AND destination = ?2 \
             AND lat IS NOT NULL AND lon IS NOT NULL ORDER BY day_number, sort_order",
            libsql::params![plan_id.to_string(), destination.to_string()],
        )
        .await
        .map_err(|e| format!("pinned activities query failed: {e}"))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().await.map_err(|e| format!("pinned activities row failed: {e}"))? {
        let bad = |e| format!("pinned activities column failed: {e}");
        out.push((r.get(0).map_err(bad)?, r.get(1).map_err(bad)?, r.get(2).map_err(bad)?));
    }
    Ok(out)
}
