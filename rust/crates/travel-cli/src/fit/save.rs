//! `travel fit save` — store the quotes the agent read, one TSV line each, straight into
//! `offers` (no job, no claim token). All lines are checked first and written together.

use super::{check_args, date, require_destination, required};
use crate::cascade::common::{begin_immediate, finish_tx};
use crate::catalog_audit::record_catalog_run;
use crate::db;
use crate::ota::common::{self, now_iso, offer_row_id};
use libsql::Connection;
use std::collections::{HashMap, HashSet};
use travel_db::repo::offers::{self, OfferRow, QuoteExtras};
use travel_db::repo::{captures, fit_sources};

/// TSV columns; the first four must be filled on every line, and `url` or `capture`.
pub const COLUMNS: &[&str] = &[
    "source",
    "departure_date",
    "return_date",
    "price_per_person",
    "product",
    "airline",
    "flight_outbound",
    "flight_return",
    "hotel_name",
    "seats_left",
    "url",
    "capture",
    "checked_at",
];
const REQUIRED: &[&str] = &["source", "departure_date", "return_date", "price_per_person"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Quote {
    pub(super) source: String,
    pub(super) product: String,
    pub(super) departure_date: String,
    pub(super) return_date: String,
    pub(super) nights: i64,
    pub(super) price_per_person: i64,
    pub(super) airline: Option<String>,
    pub(super) flight_outbound: Option<String>,
    pub(super) flight_return: Option<String>,
    pub(super) hotel_name: Option<String>,
    pub(super) seats_left: Option<i64>,
    pub(super) url: Option<String>,
    pub(super) capture: Option<String>,
    pub(super) checked_at: Option<String>,
}

fn parse_tsv(raw: &str) -> Result<Vec<Quote>, String> {
    let mut lines = raw
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l))
        .filter(|(_, l)| !l.trim().is_empty());
    let (_, header) = lines.next().ok_or("the TSV is empty")?;
    let headers: Vec<&str> = header.split('\t').map(str::trim).collect();
    for (i, h) in headers.iter().enumerate() {
        if !COLUMNS.contains(h) {
            return Err(format!("unknown TSV column '{h}'; known: {}", COLUMNS.join(", ")));
        }
        if headers[..i].contains(h) {
            return Err(format!("TSV column '{h}' appears twice"));
        }
    }
    if let Some(missing) = REQUIRED.iter().find(|c| !headers.contains(c)) {
        return Err(format!("the TSV header must include '{missing}'"));
    }

    let mut out = Vec::new();
    for (no, line) in lines {
        let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
        if cells.len() != headers.len() {
            return Err(format!(
                "line {no}: {} fields but the header has {}",
                cells.len(),
                headers.len()
            ));
        }
        let row: HashMap<&str, &str> = headers.iter().copied().zip(cells).collect();
        let cell = |name: &str| {
            row.get(name).filter(|v| !v.is_empty() && **v != "-").map(|v| v.to_string())
        };
        let need = |name: &str| cell(name).ok_or_else(|| format!("line {no}: {name} is empty"));
        let at = |e: String| format!("line {no}: {e}");

        let departure_date = need("departure_date")?;
        let return_date = need("return_date")?;
        let nights =
            (date(&return_date).map_err(at)? - date(&departure_date).map_err(at)?).num_days();
        if nights < 1 {
            return Err(format!(
                "line {no}: return_date {return_date} is not after departure_date {departure_date}"
            ));
        }
        let price = need("price_per_person")?;
        let price_per_person = match price.replace(',', "").parse::<i64>() {
            Ok(n) if n > 0 => n,
            _ => return Err(format!("line {no}: price_per_person {price:?} is not a TWD amount")),
        };
        let seats_left = match cell("seats_left") {
            None => None,
            Some(s) => Some(s.parse::<i64>().ok().filter(|n| *n >= 0).ok_or_else(|| {
                format!("line {no}: seats_left {s:?} must be a number (0 = full or waitlist)")
            })?),
        };
        let checked_at = cell("checked_at");
        if let Some(t) = &checked_at {
            common::validate_iso_z(t).map_err(at)?;
        }
        let quote = Quote {
            source: need("source")?,
            product: cell("product").unwrap_or_default(),
            departure_date,
            return_date,
            nights,
            price_per_person,
            airline: cell("airline"),
            flight_outbound: cell("flight_outbound"),
            flight_return: cell("flight_return"),
            hotel_name: cell("hotel_name"),
            seats_left,
            url: cell("url"),
            capture: cell("capture"),
            checked_at,
        };
        if quote.url.is_none() && quote.capture.is_none() {
            return Err(format!("line {no}: needs a url or a capture"));
        }
        out.push(quote);
    }
    if out.is_empty() {
        return Err("the TSV has a header but no quote".to_string());
    }
    Ok(out)
}

fn to_offer(quote: &Quote, dest: &str, checked_at: &str) -> (OfferRow, QuoteExtras) {
    let product = if quote.product.is_empty() { "search" } else { &quote.product };
    let key = offer_row_id(&quote.source, product, Some(&quote.departure_date), Some(quote.nights));
    let mut row = OfferRow {
        offer_key: Some(key.clone()),
        source_id: quote.source.clone(),
        offer_type: "package".to_string(),
        price_per_person: Some(quote.price_per_person),
        currency: Some("TWD".to_string()),
        destination: Some(dest.to_string()),
        departure_date: Some(quote.departure_date.clone()),
        return_date: Some(quote.return_date.clone()),
        nights: Some(quote.nights),
        availability: quote
            .seats_left
            .map(|n| if n == 0 { "sold_out" } else { "available" }.to_string()),
        hotel_name: quote.hotel_name.clone(),
        airline: quote.airline.clone(),
        flight_outbound: quote.flight_outbound.clone(),
        flight_return: quote.flight_return.clone(),
        scraped_at: checked_at.to_string(),
        capture_id: quote.capture.clone(),
        source_file: quote.capture.as_ref().map(|c| format!("capture:{c}")),
        parser_method: Some("agent_parse".to_string()),
        ..Default::default()
    };
    // One id per content: `set-fit-offer` and the dashboard join offers on id alone, so
    // a new price under the old id would show the package twice.
    row.id = format!("{key}_{}", &offers::dedup_key(&row)[..10]);
    let extras = QuoteExtras {
        product_code: (!quote.product.is_empty()).then(|| quote.product.clone()),
        seats_left: quote.seats_left,
        url: quote.url.clone(),
    };
    (row, extras)
}

pub async fn run(args: &[String]) -> Result<(), String> {
    check_args(args, &["--dest", "--tsv"], &[], 0)?;
    let dest = required(args, "--dest")?;
    let path = required(args, "--tsv")?;
    let raw = if path == "-" {
        std::io::read_to_string(std::io::stdin()).map_err(|e| format!("failed to read stdin: {e}"))?
    } else {
        std::fs::read_to_string(&path).map_err(|e| format!("failed to read {path}: {e}"))?
    };
    let quotes = parse_tsv(&raw)?;

    let conn = db::connect_write().await?;
    store(&conn, &dest, quotes).await?;
    Ok(())
}

/// Check and write the quotes together; prints one line each and returns their offer ids.
pub(super) async fn store(
    conn: &Connection,
    dest: &str,
    mut quotes: Vec<Quote>,
) -> Result<Vec<String>, String> {
    require_destination(conn, dest).await?;
    let registered = fit_sources::list(conn, Some(dest)).await?;
    let now = now_iso();
    let mut identities = HashSet::new();
    for q in &mut quotes {
        if !registered.iter().any(|s| s.source_id == q.source) {
            return Err(format!(
                "source '{}' has no FIT source for {dest}; add it with `travel fit set-source` \
                 so the comparison can track it",
                q.source
            ));
        }
        if let Some(id) = &q.capture {
            let capture = captures::get(conn, id)
                .await?
                .ok_or_else(|| format!("capture '{id}' not found"))?;
            if capture.source_id != q.source {
                return Err(format!(
                    "capture '{id}' is a {} page, not {}",
                    capture.source_id, q.source
                ));
            }
            q.url = q.url.take().or(capture.url);
            q.checked_at = q.checked_at.take().or(Some(capture.captured_at));
        }
        let checked = q.checked_at.get_or_insert_with(|| now.clone());
        if *checked > now {
            return Err(format!("checked_at {checked} is in the future (now {now})"));
        }
        let text = |v: &Option<String>| v.clone().unwrap_or_default();
        let identity = offers::quote_identity([
            &q.source,
            &q.product,
            dest,
            &q.departure_date,
            &q.return_date,
            &text(&q.hotel_name),
            &text(&q.flight_outbound),
            &text(&q.flight_return),
        ]);
        if !identities.insert(identity) {
            return Err(format!(
                "two lines describe the same {} {} trip {} to {}; fill hotel_name or the flights \
                 to tell them apart",
                q.source, q.product, q.departure_date, q.return_date
            ));
        }
    }

    begin_immediate(conn, "fit save").await?;
    let outcome = async {
        let mut lines = Vec::new();
        let mut ids = Vec::new();
        let mut new = 0;
        for q in &quotes {
            let (row, extras) = to_offer(q, dest, q.checked_at.as_deref().unwrap_or(&now));
            let inserted = offers::save_quote(conn, &row, &extras).await?.inserted == 1;
            new += usize::from(inserted);
            ids.push(row.id.clone());
            // An unchanged quote keeps the id it was first stored under.
            lines.push(format!(
                "{} | {} to {} | TWD {} per person | {}",
                row.id,
                q.departure_date,
                q.return_date,
                q.price_per_person,
                if inserted { "new" } else { "same as before, check time updated" }
            ));
        }
        let summary = format!("{dest}: {} quote(s), {new} new", quotes.len());
        record_catalog_run(conn, "fit save", &summary).await?;
        Ok((lines, ids, summary))
    }
    .await;
    let (lines, ids, summary) = finish_tx(conn, "fit save", outcome).await?;
    for line in lines {
        println!("{line}");
    }
    println!("Saved {summary}");
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "source\tproduct\tdeparture_date\treturn_date\tprice_per_person\tseats_left\turl";

    fn one(line: &str) -> Result<Quote, String> {
        parse_tsv(&format!("{HEAD}\n{line}\n")).map(|mut v| v.remove(0))
    }

    #[test]
    fn parses_a_quote() {
        let q = one("zz\tA1\t2027-02-03\t2027-02-07\t29,388\t2\thttps://x.test").unwrap();
        assert_eq!((q.nights, q.price_per_person, q.seats_left), (4, 29388, Some(2)));
        assert_eq!(q.hotel_name, None);
        let q = one("zz\t-\t2027-02-03\t2027-02-07\t29388\t-\thttps://x.test").unwrap();
        assert_eq!((q.product.as_str(), q.seats_left), ("", None));
    }

    #[test]
    fn rejects_bad_lines_with_their_line_number() {
        for (line, want) in [
            ("zz\tA1\t2027-02-03\t2027-02-03\t29388\t2\tu", "not after"),
            ("zz\tA1\t2027-02-30\t2027-03-03\t29388\t2\tu", "invalid date"),
            ("zz\tA1\t2027-02-03\t2027-02-07\t0\t2\tu", "price_per_person"),
            ("zz\tA1\t2027-02-03\t2027-02-07\t29388\t滿團\tu", "seats_left"),
            ("zz\tA1\t2027-02-03\t2027-02-07\t29388\t2\t-", "url or a capture"),
            ("zz\tA1\t2027-02-03\t2027-02-07\t29388\t2", "6 fields"),
        ] {
            let err = one(line).expect_err(line);
            assert!(err.contains(want) && err.contains("line 2"), "{err}");
        }
        assert!(parse_tsv("source\tprice\nzz\t1").unwrap_err().contains("unknown TSV column"));
        assert!(parse_tsv(HEAD).unwrap_err().contains("no quote"));
    }

    #[test]
    fn a_new_price_gets_a_new_offer_id_and_more_seats_do_not() {
        let q = one("zz\tA1\t2027-02-03\t2027-02-07\t29388\t2\tu").unwrap();
        let id = |q: &Quote| to_offer(q, "zz_dest", "2026-12-27T00:00:00Z").0.id;
        assert!(id(&q).starts_with("zz_A1_20270203_4n_"), "{}", id(&q));
        assert_ne!(id(&q), id(&Quote { price_per_person: 28000, ..q.clone() }));
        assert_eq!(id(&q), id(&Quote { seats_left: Some(1), ..q.clone() }));
        assert_ne!(id(&q), id(&Quote { seats_left: Some(0), ..q.clone() }), "sold out is news");
    }
}
