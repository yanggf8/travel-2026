//! `travel fit book` — write one agency order into its plan in a single command: the price paid,
//! both flights, the hotel and its map pin, the booked status, the agency note and the PDFs.
//! Everything is checked before the first write. Each part then goes through the command that
//! owns it (with its own audit rows), so after an interruption the same command is simply run
//! again. It ends with the parts the order left out and the plan text that still tells the old
//! story; it never rewrites that text.

use super::conditions::{self, Conditions};
use super::save::{self, Quote};
use super::{date, has, opt, positive, required};
use crate::compare_dates::locale;
use crate::{db, plan_resolver};
use libsql::Connection;
use std::collections::BTreeSet;
use travel_db::repo::{fit_sources, plan, plan_documents, plan_fit_offers, plan_text, process_statuses};

const VALUE_FLAGS: &[&str] = &[
    "--source", "--order", "--total", "--pax", "--booked-date", "--url", "--airline", "--out",
    "--back", "--hotel", "--address", "--phone", "--lat", "--lon", "--hotel-note", "--room-zh",
    "--room-en", "--note-zh", "--note-en", "--ticket", "--voucher", "--dest", "--plan-id",
    "--plan-path", "--travel-date", "--travel-start", "--travel-end",
];
const PROCESSES: &[&str] =
    &["process_3_4_packages", "process_3_transportation", "process_4_accommodation"];

/// `BR132 TPE/T2 08:20 KIX/T1 11:55`; the terminals may be left out.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Leg {
    number: String,
    from: String,
    from_terminal: Option<String>,
    dep: String,
    to: String,
    to_terminal: Option<String>,
    arr: String,
}

fn airport(raw: &str) -> Option<(String, Option<String>)> {
    let (code, terminal) = match raw.split_once('/') {
        Some((c, t)) if !t.is_empty() => (c, Some(t.to_string())),
        Some(_) => return None,
        None => (raw, None),
    };
    (code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()))
        .then(|| (code.to_string(), terminal))
}

fn clock(raw: &str) -> Option<String> {
    (raw.len() == 5).then(|| chrono::NaiveTime::parse_from_str(raw, "%H:%M").ok())??;
    Some(raw.to_string())
}

fn leg(flag: &str, raw: &str) -> Result<Leg, String> {
    let words: Vec<&str> = raw.split_whitespace().collect();
    let parsed = || {
        let [number, from, dep, to, arr] = words[..] else { return None };
        if flight_numbers(number).len() != 1 {
            return None;
        }
        let (from, from_terminal) = airport(from)?;
        let (to, to_terminal) = airport(to)?;
        Some(Leg {
            number: number.to_string(),
            from,
            from_terminal,
            dep: clock(dep)?,
            to,
            to_terminal,
            arr: clock(arr)?,
        })
    };
    parsed().ok_or_else(|| {
        format!("{flag} must be like \"BR132 TPE/T2 08:20 KIX/T1 11:55\" (got {raw:?})")
    })
}

impl Leg {
    /// As the comparison card shows it.
    fn card(&self) -> String {
        format!("{} {}-{}", self.number, self.dep, self.arr)
    }

    fn args(&self, direction: &str, day: &str, order: &Order) -> Vec<String> {
        let mut out = strings(&[
            direction, "--flight", &self.number, "--airline", &order.airline, "--airline-code",
            &self.number[..2], "--from", &self.from, "--dep", &self.dep, "--to", &self.to, "--arr",
            &self.arr, "--date", day, "--booked-date", &order.booked, "--source", &order.provenance(),
        ]);
        push(&mut out, "--dep-terminal", &self.from_terminal);
        push(&mut out, "--arr-terminal", &self.to_terminal);
        out
    }
}

/// `BR132`-like words in a text.
fn flight_numbers(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| {
            let b = w.as_bytes();
            (4..=6).contains(&b.len())
                && b[..2].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                && b[..2].iter().any(u8::is_ascii_uppercase)
                && b[2..].iter().all(u8::is_ascii_digit)
        })
        .map(str::to_string)
        .collect()
}

fn clock_times(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_digit() && c != ':').filter_map(clock).collect()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| v.to_string()).collect()
}

fn push(out: &mut Vec<String>, flag: &str, value: &Option<String>) {
    if let Some(v) = value {
        out.extend(strings(&[flag, v]));
    }
}

fn every(args: &[String], flag: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (i, _) in args.iter().enumerate().filter(|(_, a)| *a == flag) {
        out.push(opt(&args[i..], flag)?.ok_or_else(|| format!("{flag} requires a value"))?);
    }
    Ok(out)
}

struct Order {
    source: String,
    number: String,
    total: i64,
    booked: String,
    url: String,
    airline: String,
    out: Leg,
    back: Leg,
    hotel: String,
    tickets: Vec<String>,
    voucher: Option<String>,
}

impl Order {
    fn parse(args: &[String]) -> Result<Self, String> {
        let booked = match opt(args, "--booked-date")? {
            Some(d) => date(&d)?,
            None => chrono::Local::now().date_naive(),
        };
        if booked > chrono::Local::now().date_naive() {
            return Err(format!("--booked-date {booked} is in the future"));
        }
        let out = leg("--out", &required(args, "--out")?)?;
        let back = leg("--back", &required(args, "--back")?)?;
        if out.from != back.to {
            return Err(format!("the trip starts at {} but ends at {}", out.from, back.to));
        }
        if opt(args, "--lat")?.is_some() != opt(args, "--lon")?.is_some() {
            return Err("--lat and --lon must be given together".to_string());
        }
        let order = Order {
            source: required(args, "--source")?,
            number: required(args, "--order")?,
            total: positive(args, "--total")?.ok_or("--total is required (what the order cost, all travellers)")?,
            booked: booked.to_string(),
            url: required(args, "--url")?,
            airline: required(args, "--airline")?,
            out,
            back,
            hotel: required(args, "--hotel")?,
            tickets: every(args, "--ticket")?,
            voucher: opt(args, "--voucher")?,
        };
        for file in order.tickets.iter().chain(&order.voucher) {
            let bytes = std::fs::read(file).map_err(|e| format!("cannot read {file}: {e}"))?;
            if !bytes.starts_with(b"%PDF-") {
                return Err(format!("{file} is not a PDF"));
            }
        }
        Ok(order)
    }

    fn provenance(&self) -> String {
        format!("booking:{}_{}", self.source, self.number)
    }

    fn note(&self, pax: i64, extra: &Option<String>, zh: bool) -> String {
        let (total, extra) = (locale(self.total), extra.clone().unwrap_or_default());
        let text = if zh {
            let people = if pax == 2 { "兩人".to_string() } else { format!("{pax} 人") };
            format!("已訂已付款：{} 下單並付款，{people}總價 {total}。{extra}", self.booked)
        } else {
            format!("Booked and paid on {}: TWD {total} for {pax}. {extra}", self.booked)
        };
        text.trim_end().to_string()
    }

    /// Lines for what the order did not say, each with the way to add it.
    fn missing(&self, args: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        let legs = [&self.out, &self.back];
        if legs.iter().any(|l| l.from_terminal.is_none() || l.to_terminal.is_none()) {
            out.push("terminals: write the airport as TPE/T2".to_string());
        }
        for (flag, what) in [
            ("--address", "hotel address"),
            ("--phone", "hotel phone"),
            ("--room-zh", "room and its size"),
            ("--ticket", "e-ticket PDF"),
            ("--voucher", "hotel voucher PDF"),
        ] {
            if !has(args, flag) {
                out.push(format!("{what}: {flag}"));
            }
        }
        out
    }
}

/// Flight numbers and times of earlier quotes that this order does not use.
fn outdated(cards: &[plan_fit_offers::FitCard], order: &Order) -> BTreeSet<String> {
    let mut old: BTreeSet<String> = cards
        .iter()
        .flat_map(|c| [&c.flight_outbound, &c.flight_return])
        .flat_map(|t| flight_numbers(t).into_iter().chain(clock_times(t)))
        .collect();
    for l in [&order.out, &order.back] {
        for now in [&l.number, &l.dep, &l.arr] {
            old.remove(now);
        }
    }
    old
}

const NOT_BOOKED: &[&str] = &["尚未訂購", "尚未預訂", "還沒訂", "未訂未付", "not booked", "Not booked"];

/// The words of `text` that still tell the story before the order.
fn stale_words(text: &str, outdated: &BTreeSet<String>) -> Vec<String> {
    NOT_BOOKED
        .iter()
        .filter(|w| text.contains(**w))
        .map(|w| w.to_string())
        .chain(flight_numbers(text).into_iter().chain(clock_times(text)).filter(|w| outdated.contains(w)))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Refuse a state `mark-booked` would leave unbooked; return the processes to move first.
async fn to_populate(conn: &Connection, plan_id: &str, dest: &str) -> Result<Vec<&'static str>, String> {
    let mut out = Vec::new();
    for process in PROCESSES {
        match process_statuses::get(conn, plan_id, dest, process).await?.as_deref() {
            None | Some("selected" | "populated" | "booking" | "booked" | "confirmed") => {}
            Some("pending" | "researching" | "researched" | "selecting") => out.push(*process),
            Some(other) => {
                return Err(format!(
                    "{process} is {other}; reopen it with `travel set-process-status {process} pending` first"
                ))
            }
        }
    }
    Ok(out)
}

pub async fn run(args: &[String], plan_id: String) -> Result<(), String> {
    plan_resolver::reject_unknown_flags(args, VALUE_FLAGS, &["--dry-run"])?;
    let bare = crate::ota::common::positionals(args, VALUE_FLAGS);
    if !bare.is_empty() {
        return Err(format!("unexpected words: {bare:?} (quote a value that has spaces)"));
    }
    let order = Order::parse(args)?;
    let dry_run = has(args, "--dry-run");

    let conn = if dry_run { db::connect_read().await? } else { db::connect_write().await? };
    let dest = crate::cascade::common::resolve_active_destination(
        &conn, &plan_id, opt(args, "--dest")?.as_deref(),
    )
    .await?;
    let pax = Conditions::load(&conn, args, &[conditions::ADULTS]).await?.adults;
    let (start, end, days) = plan::date_anchor(&conn, &plan_id, &dest)
        .await?
        .ok_or_else(|| format!("{plan_id} has no dates; set them with `travel set-dates` first"))?;
    let nights = (date(&end)? - date(&start)?).num_days();
    if nights < 1 {
        return Err(format!("{plan_id} runs {start} to {end}: a package needs at least one night"));
    }
    if !fit_sources::list(&conn, Some(&dest)).await?.iter().any(|s| s.source_id == order.source) {
        return Err(format!(
            "'{}' is not a FIT agency of {dest}; add it with `travel fit set-source`", order.source
        ));
    }
    for day in [1, days] {
        if (!order.tickets.is_empty() || order.voucher.is_some())
            && !plan_documents::trip_day_exists(&conn, &plan_id, day).await?
        {
            return Err(format!("day {day} does not exist yet; run `travel scaffold-itinerary` first"));
        }
    }
    let populate = to_populate(&conn, &plan_id, &dest).await?;
    let earlier = plan_fit_offers::cards(&conn, &plan_id, &dest).await?;

    println!("FIT order {} {} for {plan_id} / {dest}", order.source, order.number);
    println!("  {start} to {end} | {pax} people | total TWD {} | paid {}", locale(order.total), order.booked);
    println!("  out  {} {}", order.airline, order.out.card());
    println!("  back {} {}", order.airline, order.back.card());
    println!("  hotel {}", order.hotel);
    println!("  PDFs {}", order.tickets.len() + usize::from(order.voucher.is_some()));
    if dry_run {
        print_list("Not in the order", &order.missing(args));
        println!("DRY RUN - nothing was saved");
        return Ok(());
    }
    println!("If this stops halfway, run the same command again.");

    let with_plan = |mut list: Vec<String>| {
        list.extend(strings(&["--dest", &dest, "--plan-id", &plan_id]));
        list
    };

    step(1, "price paid");
    let quote = Quote {
        source: order.source.clone(),
        product: String::new(),
        departure_date: start.clone(),
        return_date: end.clone(),
        nights,
        // Offers hold a whole-dollar price per person; the exact total is in the agency note.
        price_per_person: (order.total + pax / 2) / pax,
        airline: Some(order.airline.clone()),
        flight_outbound: Some(order.out.card()),
        flight_return: Some(order.back.card()),
        hotel_name: Some(order.hotel.clone()),
        seats_left: None,
        url: Some(order.url.clone()),
        capture: None,
        checked_at: None,
    };
    let id = save::store(&conn, &dest, vec![quote]).await?.remove(0);
    if !earlier.iter().any(|c| c.offer_id == id) {
        crate::set_fit_offer::run(&with_plan(strings(&[&id])), plan_id.clone()).await?;
    }
    // The agency's earlier quotes would sit beside the booked one under the same note.
    for old in earlier.iter().filter(|c| c.source_id == order.source && c.offer_id != id) {
        crate::set_fit_offer::run(&with_plan(strings(&[&old.offer_id, "--remove"])), plan_id.clone()).await?;
    }
    crate::set_fit_offer::run(&with_plan(strings(&[&id, "--booked"])), plan_id.clone()).await?;

    step(2, "agency note");
    let zh = order.note(pax, &opt(args, "--note-zh")?, true);
    let en = order.note(pax, &opt(args, "--note-en")?, false);
    let mut note = strings(&["--source", &order.source, "--recommend", "--zh", &zh, "--en", &en]);
    push(&mut note, "--room-zh", &opt(args, "--room-zh")?);
    push(&mut note, "--room-en", &opt(args, "--room-en")?);
    crate::set_fit_note::run(&with_plan(note), plan_id.clone()).await?;

    step(3, "flights");
    crate::set_flight::run(&with_plan(order.out.args("outbound", &start, &order)), plan_id.clone()).await?;
    crate::set_flight::run(&with_plan(order.back.args("return", &end, &order)), plan_id.clone()).await?;

    step(4, "hotel");
    let mut hotel = strings(&["--name", &order.hotel, "--check-in", &start, "--source", &order.provenance()]);
    push(&mut hotel, "--note", &opt(args, "--hotel-note")?);
    for flag in ["--address", "--phone", "--lat", "--lon"] {
        push(&mut hotel, flag, &opt(args, flag)?);
    }
    crate::set_hotel::run(&with_plan(hotel), plan_id.clone()).await?;

    step(5, "booked status");
    for process in populate {
        crate::set_process_status::run(&with_plan(strings(&[process, "populated"])), plan_id.clone()).await?;
    }
    crate::mark_booked::run(&with_plan(Vec::new()), plan_id.clone()).await?;

    step(6, "PDFs");
    let flights = format!("{}／{}", order.out.number, order.back.number);
    let last = days.to_string();
    for (i, file) in order.tickets.iter().enumerate() {
        let (key, nth) = match i {
            0 => ("eticket".to_string(), String::new()),
            _ => (format!("eticket-{}", i + 1), format!(" {}", i + 1)),
        };
        let label = format!("E-ticket{nth} ({} / {})", order.out.number, order.back.number);
        let label_zh = format!("電子機票{nth}（{flights}）");
        let sort = i.to_string();
        let doc = strings(&[
            &key, "--kind", "flight_eticket", "--label", &label, "--label-zh", &label_zh, "--file",
            file, "--day", "1", "--day", &last, "--sort", &sort,
        ]);
        crate::plan_documents::run_add(&with_plan(doc), plan_id.clone()).await?;
    }
    if let Some(file) = &order.voucher {
        let sort = order.tickets.len().to_string();
        let doc = strings(&[
            "hotel-voucher", "--kind", "hotel_voucher", "--label", "Hotel voucher", "--label-zh",
            "住宿券", "--file", file, "--day", "1", "--sort", &sort,
        ]);
        crate::plan_documents::run_add(&with_plan(doc), plan_id.clone()).await?;
    }

    println!("\n✅ Order {} is in the plan", order.number);
    print_list("Not in the order", &order.missing(args));
    let old = outdated(&earlier, &order);
    let left: Vec<String> = plan_text::list(&conn, &plan_id, &dest)
        .await?
        .iter()
        .filter_map(|t| {
            let words = stale_words(&t.text, &old);
            (!words.is_empty()).then(|| format!("{}: {}", t.place, words.join(", ")))
        })
        .collect();
    print_list("Text that still tells the old story (edit it yourself)", &left);
    println!("Next: check the first and last day against the flights, then snapshot-maps and verify-site");
    Ok(())
}

fn step(n: usize, what: &str) {
    println!("\n── {n}/6 {what}");
}

fn print_list(title: &str, lines: &[String]) {
    if lines.is_empty() {
        println!("{title}: none");
        return;
    }
    println!("{title}:");
    for line in lines {
        println!("  - {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Vec<String> {
        let mut out = strings(&[
            "--source", "settour", "--order", "18", "--total", "57271", "--url", "https://x.test",
            "--airline", "長榮航空", "--out", "BR132 TPE/T2 08:20 KIX/T1 11:55", "--back",
            "BR129 KIX 18:10 TPE 20:25", "--hotel", "H", "--booked-date", "2026-12-29",
        ]);
        out.extend(strings(extra));
        out
    }

    #[test]
    fn a_leg_with_and_without_terminals() {
        let l = leg("--out", "BR132 TPE/T2 08:20 KIX/T1 11:55").unwrap();
        assert_eq!((l.from.as_str(), l.from_terminal.as_deref()), ("TPE", Some("T2")));
        assert_eq!(l.card(), "BR132 08:20-11:55");
        assert_eq!(leg("--out", "7C1 TPE 08:20 KIX 11:55").ok(), None);
        assert_eq!(leg("--back", "IT211 KIX 18:10 TPE 20:25").unwrap().to_terminal, None);
        for bad in ["", "BR132 TPE 08:20 KIX", "BR132 TPE 8:20 KIX 11:55", "BR132 TPE 25:20 KIX 11:55",
                    "BR132 tpe 08:20 KIX 11:55", "BR132 TPE/ 08:20 KIX 11:55", "長榮 TPE 08:20 KIX 11:55"] {
            assert!(leg("--out", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_order_is_checked_before_anything_is_written() {
        assert_eq!(Order::parse(&args(&[])).ok().unwrap().provenance(), "booking:settour_18");
        for (extra, want) in [
            (["--lat", "35"], "--lon"),
            (["--voucher", "/nonexistent.pdf"], "cannot read"),
        ] {
            let err = Order::parse(&args(&extra)).err().unwrap();
            assert!(err.contains(want), "{err}");
        }
        let mut future = args(&[]);
        *future.last_mut().unwrap() = "2999-01-01".to_string();
        assert!(Order::parse(&future).err().unwrap().contains("future"));
    }

    #[test]
    fn the_note_carries_the_exact_total() {
        let order = Order::parse(&args(&[])).ok().unwrap();
        assert_eq!(
            order.note(2, &Some("機票不可退。".to_string()), true),
            "已訂已付款：2026-12-29 下單並付款，兩人總價 57,271。機票不可退。"
        );
        assert_eq!(order.note(3, &None, false), "Booked and paid on 2026-12-29: TWD 57,271 for 3.");
    }

    #[test]
    fn what_the_order_leaves_out_is_listed() {
        let order = Order::parse(&args(&["--phone", "075-1"])).ok().unwrap();
        let missing = order.missing(&args(&["--phone", "075-1"])).join("\n");
        assert!(missing.contains("terminals") && missing.contains("--voucher"), "{missing}");
        assert!(!missing.contains("--phone"), "{missing}");
    }

    #[test]
    fn old_flights_and_not_booked_wording_are_found() {
        let order = Order::parse(&args(&[])).ok().unwrap();
        let cards = [plan_fit_offers::FitCard {
            flight_outbound: "BR132 08:20-11:55".to_string(),
            flight_return: "BR131 12:55-15:05".to_string(),
            ..Default::default()
        }];
        let old = outdated(&cards, &order);
        assert_eq!(old.iter().map(String::as_str).collect::<Vec<_>>(), ["12:55", "15:05", "BR131"]);
        assert_eq!(stale_words("長榮12:55起飛（尚未訂購）", &old), ["12:55", "尚未訂購"]);
        assert!(stale_words("BR129 18:10，營業 11:00-15:00", &old).is_empty());
    }
}
