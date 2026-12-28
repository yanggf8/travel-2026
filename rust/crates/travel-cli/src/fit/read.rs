//! `travel fit read` — open every registered agency page for a range of departure
//! dates, wait for its prices, and store the page text in `captures`.
//!
//! Each page ends in exactly one stated result (read / not ready / dates do not match /
//! blocked / closed for maintenance / fill in by hand); none is skipped silently.

use super::browser::{Browser, Opened, EMPTY_PAGE_CHARS};
use super::conditions::{self, Conditions};
use super::{check_args, departure_range, has, night_list, opt, positive, require_destination, required};
use crate::db;
use crate::fit::sources::is_dated;
use crate::ota::run::{find_placeholders, resolve_url};
use chrono::{Datelike, Duration, NaiveDate};
use std::collections::BTreeMap;
use std::io::Write;
use travel_db::repo::captures;
use travel_db::repo::fit_sources::{self, FitSource};

/// Settour shows its price 25-60 s after the page opens.
pub const DEFAULT_WAIT_SECS: i64 = 90;

/// One page to open.
pub struct Page<'a> {
    pub source: &'a FitSource,
    pub url: String,
    /// Set when the URL carries the dates; `None` when one page covers every date.
    pub trip: Option<(NaiveDate, NaiveDate)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Read,
    NotReady,
    WrongDates,
    Blocked,
    Maintenance,
    ByHand,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Read => "read",
            Status::NotReady => "not ready",
            Status::WrongDates => "dates do not match",
            Status::Blocked => "blocked",
            Status::Maintenance => "closed for maintenance",
            Status::ByHand => "fill in by hand",
        }
    }
}

struct Outcome {
    status: Status,
    detail: String,
    capture_id: Option<String>,
}

pub async fn run(args: &[String]) -> Result<(), String> {
    check_args(
        args,
        &["--dest", "--start", "--end", "--nights", "--pax", "--source", "--airline", "--wait"],
        &["--dry-run"],
        0,
    )?;
    let wait = positive(args, "--wait")?.unwrap_or(DEFAULT_WAIT_SECS);
    let conn = db::connect_read().await?;
    let conditions = Conditions::load(&conn, args, &[conditions::ADULTS]).await?;
    let search = Search::parse(args, conditions.adults)?;
    let all = search.registered(&conn).await?;
    let (chosen, left_out): (Vec<&FitSource>, Vec<&FitSource>) =
        all.iter().partition(|s| search.wants(s));
    let mut pages = Vec::new();
    for source in chosen {
        pages.extend(search.pages(source)?);
    }
    let dest = &search.dest;
    println!("FIT pages: {} | {} page(s)", search.title(), pages.len());
    println!(
        "Conditions: {} (each page shows the agency's own flight and room; `fit options` applies \
         the room conditions)",
        conditions.describe()
    );
    if !left_out.is_empty() {
        println!(
            "Left out by --source: {}",
            left_out.iter().map(|s| s.label()).collect::<Vec<_>>().join(", ")
        );
    }
    if let Some(note) = search.airline_note(pages.iter().map(|p| p.source)) {
        println!("{note}");
    }

    let dry_run = has(args, "--dry-run");
    let mut browser = if dry_run { None } else { Some(Browser::new()?) };
    let mut counts: BTreeMap<Status, usize> = BTreeMap::new();
    for (i, page) in pages.iter().enumerate() {
        println!(
            "\n[{}/{}] {}{}{}",
            i + 1,
            pages.len(),
            page.source.label(),
            match page.trip {
                Some((d, r)) => format!(" | {d} to {r}"),
                None => String::new(),
            },
            if page.source.reference_only { " | reference price only" } else { "" }
        );
        println!("    url      {}", page.url);
        if let Some(browser) = browser.as_mut() {
            // Say which page is being waited for: one can take --wait seconds.
            let _ = std::io::stdout().flush();
            let outcome = read_page(browser, &conn, page, &search.departures, wait).await;
            *counts.entry(outcome.status).or_default() += 1;
            println!("    status   {} ({})", outcome.status.label(), outcome.detail);
            if let Some(id) = outcome.capture_id {
                println!("    text     ./bin/travel ota show-capture {id}");
            }
            let _ = std::io::stdout().flush();
        }
        if !page.source.note.is_empty() {
            println!("    note     {}", page.source.note);
        }
    }
    let Some(browser) = browser else { return Ok(()) };
    browser.release();

    println!(
        "\nResult: {}",
        counts.iter().map(|(s, n)| format!("{n} {}", s.label())).collect::<Vec<_>>().join(", ")
    );
    println!(
        "Next: read each text, then save the quotes: ./bin/travel fit save --dest {dest} --tsv <path|->\n\
         TSV header (tab-separated, '-' = not shown): {}",
        super::save::COLUMNS.join(" ")
    );
    if !counts.contains_key(&Status::Read) {
        return Err("no page was read".to_string());
    }
    Ok(())
}

/// Which pages to open: destination, departures, trip lengths and filters from the
/// command line.
pub struct Search {
    pub dest: String,
    pub departures: Vec<NaiveDate>,
    pub nights: Vec<i64>,
    pub adults: i64,
    /// IATA code, '' for every airline.
    pub airline: String,
    only: Option<Vec<String>>,
}

impl Search {
    pub fn parse(args: &[String], adults: i64) -> Result<Self, String> {
        let (start, end) = departure_range(args)?;
        Ok(Search {
            dest: required(args, "--dest")?,
            departures: start.iter_days().take_while(|d| *d <= end).collect(),
            nights: night_list(&required(args, "--nights")?)?,
            adults,
            airline: opt(args, "--airline")?.unwrap_or_default().to_uppercase(),
            only: opt(args, "--source")?
                .map(|s| s.split(',').map(|p| p.trim().to_string()).collect()),
        })
    }

    pub fn title(&self) -> String {
        format!(
            "{} | depart {} to {} | {} nights | {}",
            self.dest,
            self.departures[0],
            self.departures[self.departures.len() - 1],
            self.nights.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" and "),
            if self.airline.is_empty() {
                "all airlines".to_string()
            } else {
                format!("airline {} only", self.airline)
            }
        )
    }

    /// The destination's registered pages; an error when there is none or `--source` names
    /// an agency without one.
    pub async fn registered(&self, conn: &libsql::Connection) -> Result<Vec<FitSource>, String> {
        let dest = &self.dest;
        require_destination(conn, dest).await?;
        let all = fit_sources::list(conn, Some(dest)).await?;
        if all.is_empty() {
            return Err(format!(
                "no FIT source registered for {dest}; add them with `travel fit set-source`"
            ));
        }
        if let Some(bad) =
            self.only.iter().flatten().find(|id| !all.iter().any(|s| s.source_id == **id))
        {
            return Err(format!("--source {bad} has no FIT source for {dest}; see `travel fit sources`"));
        }
        Ok(all)
    }

    pub fn wants(&self, source: &FitSource) -> bool {
        self.only.as_ref().is_none_or(|ids| ids.contains(&source.source_id))
    }

    /// Names the agencies whose URL cannot carry `--airline`.
    pub fn airline_note<'a>(&self, sources: impl Iterator<Item = &'a FitSource>) -> Option<String> {
        if self.airline.is_empty() {
            return None;
        }
        let mut deaf: Vec<String> =
            sources.filter(|s| !s.url_template.contains("{airline}")).map(|s| s.label()).collect();
        deaf.dedup();
        (!deaf.is_empty()).then(|| {
            format!("--airline has no effect here (no {{airline}} in the URL): {}", deaf.join(", "))
        })
    }

    /// One page per departure and trip length when the URL carries dates, else one page.
    pub fn pages<'a>(&self, source: &'a FitSource) -> Result<Vec<Page<'a>>, String> {
        let page = |depart: NaiveDate, nights: i64, dated: bool| -> Result<Page<'a>, String> {
            let ret = depart + Duration::days(nights);
            let params: BTreeMap<String, String> = [
                ("depart", depart.to_string()),
                ("return", ret.to_string()),
                ("depart_ymd", depart.format("%Y%m%d").to_string()),
                ("return_ymd", ret.format("%Y%m%d").to_string()),
                ("nights", nights.to_string()),
                ("pax", self.adults.to_string()),
                ("product", source.product_code.clone()),
                ("airline", self.airline.clone()),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
            Ok(Page {
                source,
                url: resolve_url(&source.url_template, &params)
                    .map_err(|e| format!("{}: {e}", source.label()))?,
                trip: dated.then_some((depart, ret)),
            })
        };
        if !is_dated(&source.url_template) {
            return Ok(vec![page(self.departures[0], self.nights[0], false)?]);
        }
        self.departures
            .iter()
            .flat_map(|d| self.nights.iter().map(move |n| (*d, *n)))
            .map(|(d, n)| page(d, n, true))
            .collect()
    }
}

async fn read_page(
    browser: &mut Browser,
    conn: &libsql::Connection,
    page: &Page<'_>,
    departures: &[NaiveDate],
    wait: i64,
) -> Outcome {
    let blocked = |detail: String| Outcome { status: Status::Blocked, detail, capture_id: None };
    if page.source.kind == "form" {
        return Outcome {
            status: Status::ByHand,
            detail: "not opened: this page takes its dates in a form; fill it with \
                     gwebcdb-bridge form-fill / form-click"
                .to_string(),
            capture_id: None,
        };
    }
    let not_ready = match browser.open_and_wait(&page.url, &page.source.ready_text, wait) {
        Ok(Opened::Ready) => None,
        Ok(Opened::Maintenance(why)) => {
            return Outcome {
                status: Status::Maintenance,
                detail: why.to_string(),
                capture_id: None,
            };
        }
        Ok(Opened::NotReady { chars, .. }) if chars < EMPTY_PAGE_CHARS => {
            return blocked(format!("only {chars} characters of text after {wait}s"));
        }
        Ok(Opened::NotReady { why, .. }) => Some(why),
        Err(e) => return blocked(e),
    };
    let capture_id = match browser.capture(&page.source.source_id) {
        Ok(id) => id,
        Err(e) => return blocked(e),
    };
    let text = match captures::get(conn, &capture_id).await {
        Ok(Some(c)) => c.raw_text,
        Ok(None) => return blocked(format!("capture {capture_id} is not in Turso")),
        Err(e) => return blocked(format!("capture {capture_id} could not be read back: {e}")),
    };
    let (status, detail) = match not_ready {
        None => judge_dates(page, &text, departures),
        Some(why) => (Status::NotReady, why),
    };
    Outcome { status, detail, capture_id: Some(capture_id) }
}

/// Does the page show the dates that were asked for? Sites answer a dated URL with other
/// dates (ezTravel, 2026-12-27), so the page text decides, not the URL.
pub fn judge_dates(page: &Page<'_>, text: &str, departures: &[NaiveDate]) -> (Status, String) {
    if let Some((depart, ret)) = page.trip {
        let mut wanted = vec![depart];
        if find_placeholders(&page.source.url_template).iter().any(|p| p.starts_with("return")) {
            wanted.push(ret);
        }
        let missing: Vec<String> =
            wanted.iter().filter(|d| !shows_date(text, **d)).map(|d| d.to_string()).collect();
        return if missing.is_empty() {
            (Status::Read, "the page shows the requested dates".to_string())
        } else {
            (Status::WrongDates, format!("the page does not show {}", missing.join(" or ")))
        };
    }
    if page.source.kind == "list" {
        return (Status::Read, "listing page: dates not checked".to_string());
    }
    let join = |v: &[NaiveDate]| v.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", ");
    let (on, off): (Vec<NaiveDate>, Vec<NaiveDate>) =
        departures.iter().partition(|d| shows_date(text, **d));
    if on.is_empty() {
        (Status::WrongDates, format!("no departure on {}", join(&off)))
    } else if off.is_empty() {
        (Status::Read, format!("shows {}", join(&on)))
    } else {
        (Status::Read, format!("shows {}; not {}", join(&on), join(&off)))
    }
}

/// `date` written in any form the agencies use: 2027/2/3, 2027-02-03, 2027.02.03,
/// 2027年2月3日, 20270203, 2月3日 or 02/03. A bare 2/3 does not count: it is also a
/// rating or a page number.
fn shows_date(text: &str, date: NaiveDate) -> bool {
    let (y, m, d) = (date.year(), date.month(), date.day());
    let mut with_year = vec![
        format!("{y}{m:02}{d:02}"),
        format!("{y}年{m}月{d}日"),
        format!("{y}年{m:02}月{d:02}日"),
    ];
    for sep in ['/', '-', '.'] {
        with_year.push(format!("{y}{sep}{m}{sep}{d}"));
        with_year.push(format!("{y}{sep}{m:02}{sep}{d:02}"));
    }
    let without_year =
        [format!("{m}月{d}日"), format!("{m:02}月{d:02}日"), format!("{m:02}/{d:02}")];
    // A neighbouring digit makes it another number (12月3日, 2027/2/30); a separator in
    // front of a form without a year means the page gave the year, and a different one.
    let found = |form: &str, not_before: &[char]| {
        text.match_indices(form).any(|(at, _)| {
            let before = text[..at].chars().next_back();
            let after = text[at + form.len()..].chars().next();
            !before.is_some_and(|c| c.is_ascii_digit() || not_before.contains(&c))
                && !after.is_some_and(|c| c.is_ascii_digit())
        })
    };
    with_year.iter().any(|f| found(f, &[])) || without_year.iter().any(|f| found(f, &['/', '年']))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        super::super::date(s).unwrap()
    }

    fn search(days: &[NaiveDate], nights: &[i64], airline: &str) -> Search {
        Search {
            dest: "zz".to_string(),
            departures: days.to_vec(),
            nights: nights.to_vec(),
            adults: 2,
            airline: airline.to_string(),
            only: None,
        }
    }

    fn source(kind: &str, url: &str) -> FitSource {
        FitSource {
            source_id: "zz".to_string(),
            product_code: "A1".to_string(),
            kind: kind.to_string(),
            url_template: url.to_string(),
            ready_text: "TWD".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn a_product_page_is_opened_once_and_a_dated_url_once_per_departure() {
        let days = [d("2027-02-27"), d("2027-02-28")];
        let product = source("product", "https://x.test/{product}");
        let pages = search(&days, &[4, 5], "").pages(&product).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].url, "https://x.test/A1");
        assert_eq!(pages[0].trip, None);

        let dated =
            source("search", "https://x.test/?d={depart_ymd},{return_ymd}&in={depart}&n={pax}&a={airline}");
        let pages = search(&days, &[4, 5], "").pages(&dated).unwrap();
        assert_eq!(pages.len(), 4);
        assert_eq!(pages[2].url, "https://x.test/?d=20270228,20270304&in=2027-02-28&n=2&a=");
        assert_eq!(pages[3].trip, Some((d("2027-02-28"), d("2027-03-05"))));

        let only_br = search(&days, &[4], "BR");
        assert!(only_br.pages(&dated).unwrap()[0].url.ends_with("&a=BR"));
        assert_eq!(only_br.airline_note([&dated].into_iter()), None);
        assert!(only_br.airline_note([&product].into_iter()).unwrap().contains("zz A1"));
    }

    #[test]
    fn dates_are_found_in_every_form_the_agencies_use() {
        for text in [
            "2027/2/3\n星期三", "去程：2027/02/03(三)", "2027-02-03", "2027.02.03", "20270203",
            "2027年2月3日", "去程 2月3日週三", "02/03 (三)", "2027/01/30-2027/02/03",
        ] {
            assert!(shows_date(text, d("2027-02-03")), "{text}");
        }
    }

    #[test]
    fn other_dates_and_numbers_do_not_pass_for_the_requested_date() {
        for text in [
            "2027/2/30", "2026/02/03", "2026-02-03", "2026年2月3日", "12月3日", "2/3 則評鑑",
            "12/02/03", "120270203", "1月10日週日",
        ] {
            assert!(!shows_date(text, d("2027-02-03")), "{text}");
        }
    }

    #[test]
    fn a_page_with_other_dates_is_not_reported_as_read() {
        let days = [d("2027-03-03")];
        let dated = source("search", "https://x.test/?a={depart}&b={return}");
        let page = &search(&days, &[4], "").pages(&dated).unwrap()[0];
        let (status, detail) = judge_dates(page, "1月10日週日 … 1月14日週四", &days);
        assert_eq!(status, Status::WrongDates);
        assert!(detail.contains("2027-03-03") && detail.contains("2027-03-07"), "{detail}");
        assert_eq!(judge_dates(page, "2027/03/03 2027/03/07", &days).0, Status::Read);
        // Only half of the trip matches.
        assert_eq!(judge_dates(page, "2027/03/03 2027/03/08", &days).0, Status::WrongDates);
    }

    #[test]
    fn a_product_page_names_the_departures_it_has_and_lacks() {
        let days = [d("2027-02-03"), d("2027-02-09")];
        let product = source("product", "https://x.test/{product}");
        let page = &search(&days, &[4], "").pages(&product).unwrap()[0];
        let (status, detail) = judge_dates(page, "2027/2/3\n可售：2", &days);
        assert_eq!(status, Status::Read);
        assert_eq!(detail, "shows 2027-02-03; not 2027-02-09");
        assert_eq!(judge_dates(page, "2027/5/5", &days).0, Status::WrongDates);
    }
}
