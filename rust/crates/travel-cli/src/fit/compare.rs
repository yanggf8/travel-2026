//! `travel fit compare` — saved quotes for a range of departure dates, cheapest first,
//! with leave days, and the registered agencies that have no quote there yet.

use super::conditions::{self, Conditions};
use super::{check_args, departure_range, opt, require_destination};
use crate::compare_dates::locale;
use crate::db;
use crate::leave::{self, HolidayCalendar};
use chrono::{Datelike, NaiveDate};
use std::collections::BTreeMap;
use travel_db::repo::fit_sources::{self, FitSource};
use travel_db::repo::offers::{self, FitQuote};

pub async fn run(args: &[String]) -> Result<(), String> {
    check_args(args, &["--start", "--end", "--dest", "--pax"], &[], 0)?;
    let (start, end) = departure_range(args)?;
    let dest = opt(args, "--dest")?;

    let conn = db::connect_read().await?;
    let conditions = Conditions::load(&conn, args, &[conditions::ADULTS]).await?;
    let pax = conditions.adults;
    if let Some(d) = &dest {
        require_destination(&conn, d).await?;
    }
    let sources = fit_sources::list(&conn, dest.as_deref()).await?;
    let (mut quotes, other_currency): (Vec<FitQuote>, Vec<FitQuote>) =
        offers::latest_fit_quotes(&conn, &start.to_string(), &end.to_string(), dest.as_deref())
            .await?
            .into_iter()
            .partition(|q| q.currency == "TWD");
    rank(&mut quotes);

    println!(
        "FIT quotes: {} | depart {start} to {end} | total for {pax} | {} quote(s)",
        dest.as_deref().unwrap_or("all destinations"),
        quotes.len()
    );
    println!(
        "Conditions: {} (saved quotes do not say which room they are for)",
        conditions.describe()
    );
    let mut calendars = BTreeMap::new();
    for (i, q) in quotes.iter().enumerate() {
        let leave = leave_days(&mut calendars, q).await?;
        println!();
        for line in card(i + 1, q, pax, leave, is_reference_only(&sources, q)) {
            println!("{line}");
        }
    }
    if !other_currency.is_empty() {
        println!("\nNot ranked, price not in TWD:");
        for q in &other_currency {
            println!("  {} | {} {}", q.offer_id, q.currency, locale(q.price_per_person));
        }
    }

    println!();
    if sources.is_empty() {
        println!("No agency is registered here; add them with `travel fit set-source`.");
        return Ok(());
    }
    let missing = without_quote(&sources, &quotes);
    if missing.is_empty() {
        println!("Every registered agency page has a quote in this range.");
    } else {
        println!("No quote in this range yet ({} of {}):", missing.len(), sources.len());
        for s in missing {
            println!("  {} | {} | {}", s.destination, s.label(), s.kind);
        }
    }
    Ok(())
}

/// Cheapest first; packages that cannot be booked go last.
fn rank(quotes: &mut [FitQuote]) {
    quotes.sort_by(|a, b| {
        (a.availability == "sold_out", a.price_per_person, &a.departure_date, &a.offer_id).cmp(&(
            b.availability == "sold_out",
            b.price_per_person,
            &b.departure_date,
            &b.offer_id,
        ))
    });
}

/// A quote for a registered product follows that product's flag. A product found on a
/// search or listing page follows the agency, when all its pages there are flagged.
fn is_reference_only(sources: &[FitSource], q: &FitQuote) -> bool {
    let agency: Vec<&FitSource> = sources
        .iter()
        .filter(|s| s.source_id == q.source_id && s.destination == q.destination)
        .collect();
    match agency.iter().find(|s| s.product_code == q.product_code) {
        Some(exact) => exact.reference_only,
        None => !agency.is_empty() && agency.iter().all(|s| s.reference_only),
    }
}

/// Registered pages with no quote: a product page needs one for its product, any other
/// page one from the agency.
fn without_quote<'a>(sources: &'a [FitSource], quotes: &[FitQuote]) -> Vec<&'a FitSource> {
    sources
        .iter()
        .filter(|s| {
            !quotes.iter().any(|q| {
                q.source_id == s.source_id
                    && q.destination == s.destination
                    && (s.product_code.is_empty() || q.product_code == s.product_code)
            })
        })
        .collect()
}

fn card(rank: usize, q: &FitQuote, pax: i64, leave: Option<usize>, reference: bool) -> Vec<String> {
    let or = |v: &str, none: &str| if v.is_empty() { none.to_string() } else { v.to_string() };
    let agency = if q.source_name.is_empty() { &q.source_id } else { &q.source_name };
    let seats = match (q.seats_left, q.availability.as_str()) {
        (Some(0), _) | (None, "sold_out") => "FULL".to_string(),
        (Some(n), _) => format!("{n} seats left"),
        (None, _) => "seats not recorded".to_string(),
    };
    let mut lines = vec![
        format!(
            "{rank}. TWD {} total ({} per person) | {} to {} | {} | {agency} {}{}",
            locale(q.price_per_person * pax),
            locale(q.price_per_person),
            with_weekday(&q.departure_date),
            with_weekday(&q.return_date),
            leave.map_or("leave days unknown (no return date)".to_string(), |n| format!("{n} leave day(s)")),
            q.product_code,
            if reference { " | REFERENCE PRICE ONLY" } else { "" }
        ),
        format!(
            "   {} | {} | out {} | back {}",
            q.destination,
            or(&q.airline, "airline not recorded"),
            or(&q.flight_outbound, "not recorded"),
            or(&q.flight_return, "not recorded")
        ),
        format!(
            "   {} | {seats} | checked {} UTC",
            or(&q.hotel_name, "hotel not recorded"),
            q.checked_at.get(..16).unwrap_or(&q.checked_at).replace('T', " ")
        ),
    ];
    if !q.url.is_empty() {
        lines.push(format!("   {}", q.url));
    }
    lines.push(format!("   offer id {}", q.offer_id));
    lines
}

fn with_weekday(value: &str) -> String {
    match super::date(value) {
        Ok(d) => format!("{value} {}", d.format("%a")),
        Err(_) if value.is_empty() => "?".to_string(),
        Err(_) => value.to_string(),
    }
}

/// Leave days from the Turso holiday table; `None` when the quote has no return date.
async fn leave_days(
    calendars: &mut BTreeMap<i32, HolidayCalendar>,
    q: &FitQuote,
) -> Result<Option<usize>, String> {
    if q.return_date.is_empty() {
        return Ok(None);
    }
    let mut total = 0;
    for (from, to) in split_by_year(super::date(&q.departure_date)?, super::date(&q.return_date)?) {
        if !calendars.contains_key(&from.year()) {
            calendars.insert(from.year(), db::load_holiday_calendar("taiwan", from.year()).await?);
        }
        total += leave::calculate_leave_days(
            &from.to_string(),
            &to.to_string(),
            &calendars[&from.year()],
        )?
        .leave_days;
    }
    Ok(Some(total))
}

/// A holiday calendar covers one year, so a New Year trip needs two.
fn split_by_year(from: NaiveDate, to: NaiveDate) -> Vec<(NaiveDate, NaiveDate)> {
    (from.year()..=to.year())
        .filter_map(|y| {
            Some((
                from.max(NaiveDate::from_ymd_opt(y, 1, 1)?),
                to.min(NaiveDate::from_ymd_opt(y, 12, 31)?),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote(source: &str, product: &str, price: i64) -> FitQuote {
        FitQuote {
            offer_id: format!("{source}_{product}_{price}"),
            source_id: source.to_string(),
            product_code: product.to_string(),
            destination: "zz".to_string(),
            departure_date: "2027-02-03".to_string(),
            return_date: "2027-02-07".to_string(),
            price_per_person: price,
            checked_at: "2026-12-27T14:42:45Z".to_string(),
            ..Default::default()
        }
    }

    fn source(id: &str, product: &str, reference_only: bool) -> FitSource {
        FitSource {
            source_id: id.to_string(),
            product_code: product.to_string(),
            destination: "zz".to_string(),
            reference_only,
            ..Default::default()
        }
    }

    #[test]
    fn cheapest_first_and_sold_out_last() {
        let mut full = quote("a", "1", 100);
        full.availability = "sold_out".to_string();
        let mut quotes = vec![full, quote("a", "2", 300), quote("b", "", 200)];
        rank(&mut quotes);
        assert_eq!(quotes.iter().map(|q| q.price_per_person).collect::<Vec<_>>(), [200, 300, 100]);
    }

    #[test]
    fn a_product_page_is_missing_until_its_own_product_is_quoted() {
        let sources = [source("a", "1", false), source("a", "2", false), source("b", "", false)];
        let missing = without_quote(&sources, &[quote("a", "1", 100), quote("b", "X", 100)]);
        assert_eq!(missing, [&sources[1]]);
    }

    #[test]
    fn reference_only_follows_the_product_then_the_agency() {
        let sources = [source("a", "1", true), source("a", "2", false), source("lion", "", true)];
        assert!(is_reference_only(&sources, &quote("a", "1", 1)));
        assert!(!is_reference_only(&sources, &quote("a", "2", 1)));
        assert!(!is_reference_only(&sources, &quote("a", "9", 1)));
        assert!(is_reference_only(&sources, &quote("lion", "9", 1)));
        assert!(!is_reference_only(&sources, &quote("other", "", 1)));
    }

    #[test]
    fn a_card_states_what_was_not_recorded() {
        let text = card(1, &quote("a", "P1", 29388), 2, Some(3), true).join("\n");
        for want in [
            "TWD 58,776 total (29,388 per person)", "2027-02-03 Wed to 2027-02-07 Sun",
            "3 leave day(s)", "REFERENCE PRICE ONLY", "hotel not recorded", "seats not recorded",
            "checked 2026-12-27 14:42 UTC",
        ] {
            assert!(text.contains(want), "{want} missing in:\n{text}");
        }
    }

    #[test]
    fn a_new_year_trip_uses_both_calendars() {
        let d = |s| super::super::date(s).unwrap();
        assert_eq!(
            split_by_year(d("2026-12-30"), d("2027-01-02")),
            [(d("2026-12-30"), d("2026-12-31")), (d("2027-01-01"), d("2027-01-02"))]
        );
        assert_eq!(split_by_year(d("2027-02-03"), d("2027-02-07")).len(), 1);
    }
}
