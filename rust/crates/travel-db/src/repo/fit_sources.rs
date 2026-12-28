//! `fit_sources` — which agency pages `travel fit read` opens for a destination:
//! one row per source + destination + product code ('' when the page is not one
//! fixed product). Edited by `travel fit set-source`; the `catalog_runs` audit row
//! stays in `travel-cli`.

use libsql::Connection;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FitSource {
    pub source_id: String,
    pub destination: String,
    /// '' for a date search, a listing page or a form.
    pub product_code: String,
    /// product | search | list | form (validated by the CLI).
    pub kind: String,
    pub url_template: String,
    /// Text that is on the page only once the prices have loaded ('' for a form).
    pub ready_text: String,
    pub reference_only: bool,
    pub note: String,
    /// `ota_sources.name`, '' when the source is not catalogued. Ignored by `upsert`.
    pub source_name: String,
}

impl FitSource {
    /// `besttour 喜鴻假期 OKA05MM270113AL`
    pub fn label(&self) -> String {
        [&self.source_id, &self.source_name, &self.product_code]
            .into_iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Every registered page, optionally for one destination.
pub async fn list(conn: &Connection, destination: Option<&str>) -> Result<Vec<FitSource>, String> {
    let mut rows = conn
        .query(
            "SELECT f.source_id, f.destination, f.product_code, f.kind, f.url_template, \
                    f.ready_text, f.reference_only, f.note, COALESCE(s.name, '') \
             FROM fit_sources f LEFT JOIN ota_sources s ON s.source_id = f.source_id \
             WHERE ?1 IS NULL OR f.destination = ?1 \
             ORDER BY f.destination, f.source_id, f.product_code",
            libsql::params![destination.map(str::to_string)],
        )
        .await
        .map_err(|e| format!("fit_sources query failed: {e}"))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().await.map_err(|e| e.to_string())? {
        let text = |i: i32| r.get::<String>(i).map_err(|e| format!("fit_sources column {i}: {e}"));
        out.push(FitSource {
            source_id: text(0)?,
            destination: text(1)?,
            product_code: text(2)?,
            kind: text(3)?,
            url_template: text(4)?,
            ready_text: text(5)?,
            reference_only: r.get::<i64>(6).map_err(|e| format!("fit_sources column 6: {e}"))? == 1,
            note: text(7)?,
            source_name: text(8)?,
        });
    }
    Ok(out)
}

pub async fn upsert(conn: &Connection, row: &FitSource, now_db: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO fit_sources \
            (source_id, destination, product_code, kind, url_template, ready_text, \
             reference_only, note, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
         ON CONFLICT(source_id, destination, product_code) DO UPDATE SET \
            kind = excluded.kind, url_template = excluded.url_template, \
            ready_text = excluded.ready_text, reference_only = excluded.reference_only, \
            note = excluded.note, updated_at = excluded.updated_at",
        libsql::params![
            row.source_id.clone(),
            row.destination.clone(),
            row.product_code.clone(),
            row.kind.clone(),
            row.url_template.clone(),
            row.ready_text.clone(),
            i64::from(row.reference_only),
            row.note.clone(),
            now_db.to_string()
        ],
    )
    .await
    .map_err(|e| format!("fit_sources upsert failed: {e}"))?;
    Ok(())
}

/// Returns rows deleted.
pub async fn delete(
    conn: &Connection,
    source_id: &str,
    destination: &str,
    product_code: &str,
) -> Result<u64, String> {
    conn.execute(
        "DELETE FROM fit_sources WHERE source_id = ?1 AND destination = ?2 AND product_code = ?3",
        libsql::params![source_id.to_string(), destination.to_string(), product_code.to_string()],
    )
    .await
    .map_err(|e| format!("fit_sources delete failed: {e}"))
}
