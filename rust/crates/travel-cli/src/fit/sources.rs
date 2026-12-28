//! `travel fit set-source` / `travel fit sources` — the list of agency pages for a
//! destination (`fit_sources`).

use super::{check_args, has, opt, require_destination, required};
use crate::cascade::common::{begin_immediate, finish_tx, now_db_datetime};
use crate::catalog_audit::record_catalog_run;
use crate::db;
use crate::ota::common::table_exists;
use crate::ota::run::find_placeholders;
use travel_db::repo::fit_sources::{self, FitSource};

/// What a URL template may ask for. `_ymd` is YYYYMMDD, the other dates YYYY-MM-DD;
/// `airline` is empty unless `--airline` is given.
pub const PLACEHOLDERS: &[&str] =
    &["depart", "return", "depart_ymd", "return_ymd", "nights", "pax", "product", "airline"];

/// The template asks for a departure date, so each date is its own page.
pub fn is_dated(template: &str) -> bool {
    find_placeholders(template).iter().any(|p| p.starts_with("depart"))
}

fn validate(row: &FitSource) -> Result<(), String> {
    if !row.url_template.starts_with("https://") && !row.url_template.starts_with("http://") {
        return Err(format!("--url must start with https:// (got {:?})", row.url_template));
    }
    if let Some(bad) = find_placeholders(&row.url_template)
        .iter()
        .find(|p| !PLACEHOLDERS.contains(&p.as_str()))
    {
        return Err(format!(
            "--url has unknown placeholder {{{bad}}}; known: {}",
            PLACEHOLDERS.join(", ")
        ));
    }
    match row.kind.as_str() {
        "product" if row.product_code.is_empty() => {
            return Err("--kind product needs --product <code>".to_string());
        }
        "search" if !is_dated(&row.url_template) => {
            return Err(
                "--kind search needs {depart} or {depart_ymd} in --url; a page whose dates are \
                 typed in by hand is --kind form"
                    .to_string(),
            );
        }
        "product" | "search" | "list" | "form" => {}
        other => return Err(format!("--kind must be product, search, list or form (got {other})")),
    }
    if row.kind != "form" && row.ready_text.is_empty() {
        return Err(
            "--ready <text> is required: text that is on the page only once its prices have loaded"
                .to_string(),
        );
    }
    Ok(())
}

pub async fn run_set(args: &[String]) -> Result<(), String> {
    check_args(
        args,
        &["--dest", "--product", "--kind", "--url", "--ready", "--note"],
        &["--reference-only", "--not-reference-only", "--remove"],
        1,
    )?;
    let source_id = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .ok_or("fit set-source takes <source_id> first")?;
    let dest = required(args, "--dest")?;
    let product = opt(args, "--product")?.unwrap_or_default();
    if has(args, "--reference-only") && has(args, "--not-reference-only") {
        return Err("--reference-only and --not-reference-only exclude each other".to_string());
    }

    let conn = db::connect_write().await?;
    let existing = fit_sources::list(&conn, Some(&dest))
        .await?
        .into_iter()
        .find(|r| r.source_id == source_id && r.product_code == product);
    let what = [source_id.as_str(), dest.as_str(), product.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/");

    let row = if has(args, "--remove") {
        if existing.is_none() {
            return Err(format!("no FIT source {what}; see `travel fit sources`"));
        }
        None
    } else {
        if !table_exists(&conn, "ota_sources", "source_id", &source_id).await? {
            return Err(format!(
                "source '{source_id}' is not in ota_sources; add it first: \
                 travel set-ota-source {source_id} --name <agency name> --status active"
            ));
        }
        require_destination(&conn, &dest).await?;
        // A flag left out keeps the stored value.
        let mut row = existing.unwrap_or(FitSource {
            source_id: source_id.clone(),
            destination: dest.clone(),
            product_code: product.clone(),
            ..Default::default()
        });
        for (flag, field) in [
            ("--kind", &mut row.kind),
            ("--url", &mut row.url_template),
            ("--ready", &mut row.ready_text),
            ("--note", &mut row.note),
        ] {
            if let Some(v) = opt(args, flag)? {
                *field = v;
            }
        }
        if has(args, "--reference-only") {
            row.reference_only = true;
        } else if has(args, "--not-reference-only") {
            row.reference_only = false;
        }
        validate(&row)?;
        Some(row)
    };

    begin_immediate(&conn, "fit set-source").await?;
    let outcome = async {
        let action = match &row {
            Some(row) => {
                fit_sources::upsert(&conn, row, &now_db_datetime()).await?;
                "saved"
            }
            None => {
                fit_sources::delete(&conn, &source_id, &dest, &product).await?;
                "removed"
            }
        };
        record_catalog_run(&conn, "fit set-source", &format!("{what} {action}")).await?;
        Ok(action)
    }
    .await;
    let action = finish_tx(&conn, "fit set-source", outcome).await?;
    println!("FIT source {action}: {what}");
    Ok(())
}

pub async fn run_list(args: &[String]) -> Result<(), String> {
    check_args(args, &["--dest"], &[], 0)?;
    let dest = opt(args, "--dest")?;
    let conn = db::connect_read().await?;
    let rows = fit_sources::list(&conn, dest.as_deref()).await?;
    println!("FIT sources: {}", rows.len());
    for r in &rows {
        println!(
            "{} | {} | {}{}",
            r.destination,
            r.label(),
            r.kind,
            if r.reference_only { " | reference price only" } else { "" }
        );
        println!("    url    {}", r.url_template);
        if !r.ready_text.is_empty() {
            println!("    ready  {}", r.ready_text);
        }
        if !r.note.is_empty() {
            println!("    note   {}", r.note);
        }
    }
    if rows.is_empty() {
        println!("  (none; add one with `travel fit set-source`)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: &str, product: &str, url: &str, ready: &str) -> FitSource {
        FitSource {
            kind: kind.to_string(),
            product_code: product.to_string(),
            url_template: url.to_string(),
            ready_text: ready.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn validate_accepts_each_kind() {
        for r in [
            row("product", "A1", "https://x.test/{product}", "TWD"),
            row("search", "", "https://x.test/?d={depart_ymd},{return_ymd}", "TWD"),
            row("list", "", "https://x.test/list", "TWD"),
            row("form", "", "https://x.test/form", ""),
        ] {
            assert_eq!(validate(&r), Ok(()), "{r:?}");
        }
    }

    #[test]
    fn validate_rejects_rows_the_reader_could_not_use() {
        for (r, want) in [
            (row("product", "", "https://x.test/", "TWD"), "--product"),
            (row("search", "", "https://x.test/", "TWD"), "{depart}"),
            (row("list", "", "https://x.test/", ""), "--ready"),
            (row("list", "", "https://x.test/{city}", "TWD"), "{city}"),
            (row("list", "", "x.test", "TWD"), "https://"),
            (row("", "", "https://x.test/", "TWD"), "--kind"),
        ] {
            let err = validate(&r).expect_err("must be rejected");
            assert!(err.contains(want), "{err}");
        }
    }
}
