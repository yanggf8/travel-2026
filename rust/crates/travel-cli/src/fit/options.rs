//! `travel fit options` — on the agencies whose pages it can drive, list the direct flights,
//! the hotels and the rooms for every departure and trip length, choose one combination, and
//! print the total the agency itself then shows.
//!
//! It clicks only the buttons named in `BUTTONS`; none of them leads to an order. List rows
//! are printed as the page words them. Nothing is saved: the last page of each combination is
//! captured, and the agent reads it and uses `fit save`.

use super::browser::{js_list, js_str, Browser, Opened, LOADING_TEXTS, MAINTENANCE_PAGES, NO_DIALOGS};
use super::conditions::{Conditions, ALL};
use super::read::{judge_dates, Page, Search, Status, DEFAULT_WAIT_SECS};
use super::rooms::{judge, Fit};
use super::{check_args, opt, positive};
use crate::compare_dates::locale;
use crate::db;
use regex::Regex;
use std::io::Write;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use travel_db::repo::captures;
use travel_db::repo::fit_sources::FitSource;

const DEFAULT_ROWS: i64 = 10;
/// A list or a price after a click; the first page has its own `--wait`.
const STEP_SECS: u64 = 40;
/// How long the shown total may take to follow the last choice.
const TOTAL_SECS: u64 = 15;

/// Every button text this command may click.
const BUTTONS: &[&str] = &[
    "更改航班", "更改飯店", "更改房型", "更換", "更換房型", "選擇", "不換飯店", "不換房型", "確定更換",
    "更換航班", "更換飯店", "查看此飯店房型", "展開更多", "確認更換",
];
/// List prices are rounded per person, the shown total is not.
const ROUNDING: i64 = 10;
const LION: &str = "liontravel";

/// What a list's amounts mean.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Basis {
    /// Flight + hotel price per person.
    PerPerson,
    /// Difference per person from the total shown before the list.
    PersonDiff,
    /// Difference for the party from the total shown before the list.
    PartyDiff,
}

impl Basis {
    fn total(self, amount: i64, before: i64, adults: i64) -> i64 {
        match self {
            Basis::PerPerson => amount * adults,
            Basis::PersonDiff => before + amount * adults,
            Basis::PartyDiff => before + amount,
        }
    }

    fn explain(self) -> &'static str {
        match self {
            Basis::PerPerson => "page price per person x party",
            Basis::PersonDiff => "page total + difference per person x party",
            Basis::PartyDiff => "page total + difference for the party",
        }
    }
}

struct Site {
    source_id: &'static str,
    /// JS: the party total shown on the main page, or null.
    total_js: &'static str,
    /// The block of the main page that names the chosen flights, hotel and room.
    /// Empty = the whole page.
    chosen: &'static str,
    flight_rows: &'static str,
    /// How a direct flight is marked, as a whole field of the row.
    direct: &'static str,
    flight_basis: Basis,
    hotel_rows: &'static str,
    hotel_basis: Basis,
    /// Group element with the room's name, and the rate rows in it.
    room_group: &'static str,
    room_rows: &'static str,
}

const SITES: &[Site] = &[
    Site {
        source_id: "settour",
        // 機加酒未稅總價 stands on the same page, and `body` has no spaces: the next number
        // (3期) follows directly.
        total_js: "(body.match(/(?:^|[^稅])總價\\$(\\d{1,3}(?:,\\d{3})+)/)||[])[1]",
        chosen: ".product-item",
        flight_rows: "article.product-item",
        direct: "直",
        flight_basis: Basis::PerPerson,
        hotel_rows: "article.product-item",
        hotel_basis: Basis::PerPerson,
        room_group: ".room-item",
        room_rows: ".room-item article.product-item",
    },
    Site {
        source_id: "startravel",
        total_js: "(all('.price').map(e=>e.innerText.replace(/\\s+/g,'')).join(' ').match(/總金額(\\d{1,3}(?:,\\d{3})+)/)||[])[1]",
        chosen: ".details-panel-container",
        flight_rows: ".ticket-container .ticket-item",
        direct: "直飛",
        flight_basis: Basis::PersonDiff,
        hotel_rows: ".wrap-item-hotel .item",
        hotel_basis: Basis::PartyDiff,
        room_group: ".item-hotel-option",
        room_rows: ".item-hotel-option .item-room-option",
    },
    Site {
        // A product page; one row of its flight list is an outbound with its return.
        source_id: LION,
        total_js: "(body.match(/總金額\\(含稅\\)TWD(\\d{1,3}(?:,\\d{3})+)/)||[])[1]",
        chosen: "",
        flight_rows: ".products-container .single-product",
        direct: "",
        flight_basis: Basis::PersonDiff,
        hotel_rows: ".single-hotel",
        hotel_basis: Basis::PartyDiff,
        room_group: "",
        room_rows: ".single-hotel .single-room",
    },
];

/// What the caller asked to be chosen; empty = cheapest direct flight / the agency's hotel.
struct Want {
    out: String,
    back: String,
    hotel: Vec<String>,
    rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    index: usize,
    text: String,
    amount: Option<i64>,
}

struct Choice {
    total: i64,
    out: String,
    back: String,
    hotel: String,
    room: String,
    warnings: Vec<String>,
}

pub async fn run(args: &[String]) -> Result<(), String> {
    check_args(
        args,
        &[
            "--dest", "--start", "--end", "--nights", "--pax", "--bed", "--smoking", "--breakfast",
            "--source", "--airline", "--out", "--back", "--hotel", "--rows", "--wait",
        ],
        &[],
        0,
    )?;
    let wait = positive(args, "--wait")?.unwrap_or(DEFAULT_WAIT_SECS);
    let want = Want {
        out: opt(args, "--out")?.unwrap_or_default(),
        back: opt(args, "--back")?.unwrap_or_default(),
        hotel: opt(args, "--hotel")?
            .map(|h| h.split(',').map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect())
            .unwrap_or_default(),
        rows: positive(args, "--rows")?.unwrap_or(DEFAULT_ROWS) as usize,
    };
    let conn = db::connect_read().await?;
    let conditions = Conditions::load(&conn, args, ALL).await?;
    let search = Search::parse(args, conditions.adults)?;
    let all = search.registered(&conn).await?;
    let (driven, by_reading): (Vec<&FitSource>, Vec<&FitSource>) = all
        .iter()
        .filter(|s| search.wants(s))
        .partition(|s| (s.kind == "search" || s.source_id == LION) && site(&s.source_id).is_some());
    if driven.is_empty() {
        let known: Vec<&str> = SITES.iter().map(|s| s.source_id).collect();
        return Err(format!(
            "no agency here that `fit options` can drive (it knows {}; all but {LION} must be --kind search); \
             use `travel fit read`",
            known.join(", ")
        ));
    }
    let mut pages = Vec::new();
    for source in &driven {
        pages.extend(search.pages(source)?);
    }

    println!("FIT options: {} | {} search(es)", search.title(), pages.len());
    println!("Conditions: {}", conditions.describe());
    let or = |s: &str, other: &str| if s.is_empty() { other.to_string() } else { s.to_string() };
    println!(
        "Choosing: out {} | back {} | hotel {}",
        or(&want.out, "cheapest direct"),
        or(&want.back, "cheapest direct"),
        or(&want.hotel.join(" or "), "the agency's own (room conditions NOT applied; give --hotel)")
    );
    if !by_reading.is_empty() {
        println!(
            "Not driven, use `fit read`: {}",
            by_reading.iter().map(|s| s.label()).collect::<Vec<_>>().join(", ")
        );
    }
    if let Some(note) = search.airline_note(driven.iter().copied()) {
        println!("{note}");
    }

    let mut browser = Browser::new()?;
    let mut done: Vec<(&Page, Result<Choice, String>)> = Vec::new();
    for (i, page) in pages.iter().enumerate() {
        let (depart, ret) = page.trip.ok_or("a search page without dates")?;
        println!("\n[{}/{}] {} | {depart} to {ret}", i + 1, pages.len(), page.source.label());
        println!("    url      {}", page.url);
        let _ = std::io::stdout().flush();
        let mut driver = Driver {
            browser: &mut browser,
            site: site(&page.source.source_id).ok_or("unknown site")?,
            adults: conditions.adults,
            rows: want.rows,
        };
        let outcome = driver.choose(&conn, page, &search, &conditions, &want, wait).await;
        match &outcome {
            Ok(c) => {
                println!("    total    TWD {} for {} (shown by the agency)", locale(c.total), search.adults);
                for w in &c.warnings {
                    println!("    WARNING  {w}");
                }
            }
            Err(e) => println!("    no total {e}"),
        }
        let _ = std::io::stdout().flush();
        done.push((page, outcome));
    }
    browser.release();

    for line in comparison(&done, &want, search.adults) {
        println!("{line}");
    }
    if done.iter().all(|(_, r)| r.is_err()) {
        return Err("no combination got a total".to_string());
    }
    Ok(())
}

fn site(source_id: &str) -> Option<&'static Site> {
    SITES.iter().find(|s| s.source_id == source_id)
}

fn comparison(done: &[(&Page, Result<Choice, String>)], want: &Want, adults: i64) -> Vec<String> {
    let mut out = vec![
        String::new(),
        format!("Comparison: party total for {adults} as the agency shows it, tax included, cheapest first"),
    ];
    let dates = |p: &Page| match p.trip {
        Some((d, r)) => format!("{d} to {r} ({} nights)", (r - d).num_days()),
        None => String::new(),
    };
    let mut ok: Vec<(&Page, &Choice)> =
        done.iter().filter_map(|(p, r)| r.as_ref().ok().map(|c| (*p, c))).collect();
    ok.sort_by_key(|(p, c)| (c.total, p.trip));
    for (p, c) in ok {
        out.push(format!("  TWD {} | {} | {}", locale(c.total), dates(p), p.source.label()));
        out.push(format!("      out {} | back {}", c.out, c.back));
        out.push(format!("      {} | {}", c.hotel, c.room));
        out.extend(c.warnings.iter().map(|w| format!("      WARNING {w}")));
    }
    for (p, r) in done {
        if let Err(e) = r {
            out.push(format!("  no total | {} | {} | {e}", dates(p), p.source.label()));
        }
    }
    let mut open = Vec::new();
    for (value, what) in [(&want.out, "--out"), (&want.back, "--back")] {
        if value.is_empty() {
            open.push(what);
        }
    }
    if want.hotel.is_empty() {
        open.push("--hotel");
    }
    if !open.is_empty() {
        out.push(format!("  Not like for like: {} not given, so these can differ per line.", open.join(", ")));
    }
    out
}

/// JS: `turn(n)` shows page n of Lion's flight list and waits until all its rows are drawn;
/// needs `rows` and `rowText`.
const TURN_PAGE: &str = "const turn=async n=>{const g=vm.pager();\
    const full=n<g.PageCount?g.PageSize:g.TotalItemCount-(g.PageCount-1)*g.PageSize;\
    const was=g.PageNumber===n?null:rows()[0]&&rowText(rows()[0]);if(was!==null)vm.ChangePage(n);\
    for(let i=0;i<50;i++){await new Promise(f=>setTimeout(f,200));const r=rows();\
    if(vm.pager().PageNumber===n&&r.length===full&&rowText(r[0])!==was)return true}return false};";

struct Driver<'a> {
    browser: &'a mut Browser,
    site: &'static Site,
    adults: i64,
    rows: usize,
}

impl Driver<'_> {
    async fn choose(
        &mut self,
        conn: &libsql::Connection,
        page: &Page<'_>,
        search: &Search,
        conditions: &Conditions,
        want: &Want,
        wait: i64,
    ) -> Result<Choice, String> {
        match self.browser.open_and_wait(&page.url, &page.source.ready_text, wait)? {
            Opened::Ready => {}
            Opened::Maintenance(why) => return Err(format!("{}: {why}", Status::Maintenance.label())),
            Opened::NotReady { why, .. } => return Err(format!("not ready: {why}")),
        }
        let settour = self.site.source_id == "settour";
        let before = self.total()?;
        println!("    opened   TWD {} for {} with the agency's own choice", locale(before), self.adults);

        let basis = self.site.flight_basis;
        let lion = self.site.source_id == LION;
        // Both legs as the page words them, and the row that carries the price.
        let (out, back, priced) = if lion {
            let pair = self.pick_pair(before, want)?;
            let (out, back) = legs(&pair.text).ok_or("the flight row does not have two legs")?;
            (out, back, pair)
        } else {
            // The return list depends on the outbound chosen.
            if settour {
                self.press("button", "更改航班", 0)?;
            } else {
                self.press("aside .ticket-item a", "更換", 0)?;
            }
            let out = self.pick_flight("out", before, basis, &want.out)?;
            self.click_row(&out)?;
            let back = self.pick_flight("back", before, basis, &want.back)?;
            self.click_row(&back)?;
            (out.text, back.text.clone(), back)
        };
        self.back_to_main()?;
        let mut expected = basis.total(amount_of(&priced)?, before, self.adults);
        let mut warnings = Vec::new();
        let mut total = self.settled_total(expected)?;
        let mut hotel = "the agency's own hotel".to_string();
        let mut room = "room conditions not applied".to_string();

        // Hotel and room.
        let (mut hotel_name, mut room_name) = (None, None);
        if settour {
            self.press("button", "更改飯店", 0)?;
        } else if lion {
            self.press("button", "更換飯店", 0)?;
        }
        let list = self.list(self.site.hotel_rows, false)?;
        if want.hotel.is_empty() {
            self.print_rows("hotels", &list, total, self.site.hotel_basis, None);
            if settour {
                // Leaves the list with the hotel unchanged.
                self.press("button", "不換飯店", 0)?;
                self.back_to_main()?;
            } else if lion {
                self.press(".confirm-button", "確認更換", 0)?;
                self.back_to_main()?;
            }
        } else {
            let row = one_hotel(&list, &want.hotel)?;
            let name = want.hotel.iter().find(|n| has_name(&row.text, n)).cloned().unwrap_or_default();
            println!("    hotels   {} listed; chosen: {}", list.len(), shown(&row.text));
            self.open_rooms(&row)?;
            let mut rooms = self.list(self.site.room_rows, !lion)?;
            for r in rooms.iter_mut().filter(|r| r.amount.is_none() && has_field(&r.text, "已選")) {
                r.amount = Some(0); // the room the page already has
            }
            let (picked, unstated) = best_room(&rooms, conditions)?;
            self.print_rooms(&rooms, total, conditions, &picked);
            if !unstated.is_empty() {
                warnings.push(format!("the room row does not state: {}", unstated.join(", ")));
            }
            expected = self.site.hotel_basis.total(amount_of(&picked)?, total, self.adults);
            if !has_field(&picked.text, "已選") {
                self.click_row(&picked)?;
            }
            if lion {
                // The rates fold away; the hotel's own row then names the room.
                let title = hotel_title(&picked.text);
                let taken = format!(
                    "all('.single-hotel').some(e=>flat(e).includes('已選擇')&&flat(e).includes({}))",
                    js_str(&title)
                );
                self.wait_for(&taken, "the chosen room")?;
                self.press(".confirm-button", "確認更換", 0)?;
                room_name = Some(title);
            }
            self.back_to_main()?;
            hotel = hotel_title(&row.text);
            room = shown(&picked.text);
            hotel_name = Some(name);
        }
        // The page must show what was chosen, or the total is for something else.
        let mut wanted: Vec<String> = [&out, &back].iter().flat_map(|leg| times(leg)).collect();
        wanted.extend(hotel_name);
        wanted.extend(room_name);
        let started = Instant::now();
        loop {
            let chosen = match self.site.chosen {
                "" => self.eval("flat(document.body)")?,
                block => self.eval(&format!("all({}).map(flat).join(' | ')", js_str(block)))?,
            };
            let Some(gone) = wanted.iter().find(|w| !has_name(&chosen, w)) else { break };
            // Lion empties the page for some seconds while it reprices.
            if started.elapsed().as_secs() >= TOTAL_SECS {
                return Err(format!("the page does not show the chosen {gone}, so its total was not used"));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        // The total read before that may be the one of the previous choice.
        total = self.settled_total(expected)?;
        if (total - expected).abs() > ROUNDING {
            warnings.push(format!(
                "the list prices add up to TWD {} (computed), the page shows TWD {}",
                locale(expected),
                locale(total)
            ));
        }
        let notices = self.eval("'notice '+[...new Set(window.__fitNotices)].join(' / ')")?;
        if let Some(n) = notices.lines().find_map(|l| l.strip_prefix("notice ")).filter(|n| !n.trim().is_empty()) {
            println!("    notice   {}", n.trim());
        }
        let id = self.browser.capture(self.site.source_id)?;
        println!("    text     ./bin/travel ota show-capture {id}");
        let text = captures::get(conn, &id)
            .await?
            .ok_or_else(|| format!("capture {id} is not in Turso"))?
            .raw_text;
        let (status, detail) = judge_dates(page, &text, &search.departures);
        if status != Status::Read {
            return Err(format!("{}: {detail}", status.label()));
        }
        Ok(Choice {
            total,
            out: flight_line(&out),
            back: flight_line(&back),
            hotel,
            room,
            warnings,
        })
    }

    fn pick_flight(&mut self, way: &str, before: i64, basis: Basis, words: &str) -> Result<Row, String> {
        let all = self.list(self.site.flight_rows, false)?;
        let direct: Vec<Row> = all.iter().filter(|r| has_field(&r.text, self.site.direct)).cloned().collect();
        let picked = cheapest(direct.iter().filter(|r| has_words(&r.text, words))).cloned();
        let label = format!("flights {way}, direct ({} with a stop left out)", all.len() - direct.len());
        self.print_rows(&label, &direct, before, basis, picked.as_ref());
        picked.ok_or_else(|| {
            if words.is_empty() {
                format!("no direct flight {way}")
            } else {
                format!("no direct flight {way} with \"{words}\"")
            }
        })
    }

    /// Lion: the cheapest direct outbound + return pair with the wanted words on each leg.
    fn pick_pair(&mut self, before: i64, want: &Want) -> Result<Row, String> {
        self.press("button", "更換航班", 0)?;
        let idle = "all('.products-container .single-product').length>0&&vm.ShowLoading()===false";
        self.wait_for(idle, "the flight list")?;
        // 直飛(含中停) also keeps flights with a stop but no change of plane.
        let clicked = self.eval(
            "(()=>{const c=document.querySelector('input[name=Trans][value=\"0\"]');if(!c)return 'none';\
             if(!c.checked)c.click();return 'direct only'})()",
        )?;
        if !clicked.contains("direct only") {
            return Err("no direct flights".to_string());
        }
        std::thread::sleep(Duration::from_secs(2));
        self.wait_for(idle, "the direct flights")?;
        // The row index carries its page: page * 100 + position. Five digits would come back
        // masked by gwebcdb, and the row with them.
        let out = self.eval(&format!(
            "(async()=>{{const rows=()=>all({sel});const out=[];{TURN_PAGE}\
             const last=vm.pager().PageCount;for(let p=1;p<=last;p++){{if(!await turn(p))return 'stuck on page '+p;\
             rows().forEach((e,i)=>out.push('row\\t'+(p*100+i)+'\\t'+rowText(e)))}}\
             if(out.length!==vm.pager().TotalItemCount)return 'read '+out.length+' of '+vm.pager().TotalItemCount;\
             return 'count '+out.length+'\\n'+out.join('\\n')}})()",
            sel = js_str(self.site.flight_rows),
        ))?;
        let (all, odd): (Vec<Row>, Vec<Row>) =
            parse_rows(&out).into_iter().partition(|r| legs(&r.text).is_some());
        let count = out.lines().find_map(|l| l.strip_prefix("count ")?.trim().parse::<usize>().ok());
        if count != Some(all.len() + odd.len()) || all.is_empty() {
            let said = out.lines().last().unwrap_or("");
            return Err(format!("the flight list was not read whole ({} rows): {}", all.len() + odd.len(), shown(said)));
        }
        let fits = |r: &&Row| {
            legs(&r.text).is_some_and(|(o, b)| has_words(&o, &want.out) && has_words(&b, &want.back))
        };
        let picked = cheapest(all.iter().filter(fits)).cloned();
        let label = format!("flight pairs out + back, direct ({} landing the next day left out)", odd.len());
        self.print_rows(&label, &all, before, self.site.flight_basis, picked.as_ref());
        let picked = picked.ok_or_else(|| {
            format!("no direct pair out \"{}\" back \"{}\" among {}", want.out, want.back, all.len())
        })?;
        let out = self.eval(&format!(
            "(async()=>{{const rows=()=>all({sel});{TURN_PAGE}\
             if(!await turn({page}))return 'page not reached';const e=rows()[{at}];\
             if(!e||rowText(e)!=={text})return 'changed';\
             const b=[...e.querySelectorAll('*')].filter(x=>vis(x)&&flat(x)==='選擇').pop();\
             if(!b)return 'no button';setTimeout(()=>b.click(),100);return 'clicked'}})()",
            sel = js_str(self.site.flight_rows),
            page = picked.index / 100,
            at = picked.index % 100,
            text = js_str(&picked.text),
        ))?;
        if !out.contains("clicked") {
            return Err(format!("the flights could not be chosen ({}): {}", out.trim(), shown(&picked.text)));
        }
        Ok(picked)
    }

    /// From a hotel row to the list of its rooms.
    fn open_rooms(&mut self, row: &Row) -> Result<(), String> {
        self.click_row(row)?;
        if self.site.source_id == "settour" {
            // 不換飯店 (the hotel is already chosen) leads to the main page instead.
            self.wait_for("location.pathname!=='/hotelSelect'", "the rooms")?;
            if self.eval("location.pathname")?.trim() != "/roomSelect" {
                self.back_to_main()?;
                self.press("button", "更改房型", 0)?;
            }
        } else if self.site.source_id == LION {
            self.wait_for("all('.single-hotel .single-room').length>0", "the rooms")?;
            // Only the first two rates are open; a hotel with no more has no such button.
            let more = "all('.single-hotel *').filter(e=>flat(e)==='展開更多').pop()";
            self.eval(&format!("(()=>{{const b={more};if(b)b.click();return 'open'}})()"))?;
            std::thread::sleep(Duration::from_secs(2));
        }
        Ok(())
    }

    /// Until the main page is back with a total. StarTravel asks to confirm first.
    fn back_to_main(&mut self) -> Result<(), String> {
        if self.site.source_id == "startravel" {
            let ready = "all('a.btn-cta:not(.btn-disabled)').some(e=>flat(e)==='確定更換')";
            self.wait_for(ready, "確定更換")?;
            self.press("a.btn-cta:not(.btn-disabled)", "確定更換", 0)?;
            return self.wait_for("all('.wrap-item-hotel .item').length>0", "the hotel list");
        }
        let main = if self.site.source_id == LION { "/detail/" } else { "/product/" };
        self.wait_for(&format!("location.pathname.startsWith('{main}')"), "the product page")
    }

    fn total(&mut self) -> Result<i64, String> {
        // Lion takes the total away again for a moment while it reprices.
        for _ in 0..5 {
            self.wait_for(&format!("!!({})", self.site.total_js), "the total")?;
            let out = self.eval(&format!("'total '+({})", self.site.total_js))?;
            let total = out
                .lines()
                .find_map(|l| l.trim().strip_prefix("total "))
                .and_then(|n| n.replace(',', "").parse().ok());
            if let Some(total) = total {
                return Ok(total);
            }
        }
        Err("the total could not be read".to_string())
    }

    /// The page's total once it equals `expected`, or whatever it still shows after a while.
    fn settled_total(&mut self, expected: i64) -> Result<i64, String> {
        let started = Instant::now();
        loop {
            let total = self.total()?;
            if (total - expected).abs() <= ROUNDING || started.elapsed().as_secs() >= TOTAL_SECS {
                return Ok(total);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Every row of a list, after scrolling to its end. `grouped`: put the room's name first.
    fn list(&mut self, rows: &str, grouped: bool) -> Result<Vec<Row>, String> {
        let sel = js_str(rows);
        // Rows of the previous list can still be there for a moment.
        self.wait_for(
            &format!("(r=>r.length>0&&rowText(r[0])!==window.__fitFirst)(all({sel}))"),
            "a new list",
        )?;
        loop {
            let done = self.eval(&format!(
                "(async()=>{{const t=Date.now();let last=-1,same=0;while(Date.now()-t<16000&&same<6){{\
                 const r=all({sel});if(r.length===last)same++;else{{same=0;last=r.length}}\
                 if(r.length)r[r.length-1].scrollIntoView();window.scrollBy(0,400);\
                 window.dispatchEvent(new Event('scroll'));await new Promise(f=>setTimeout(f,500))}}\
                 return same<6?'more':'end'}})()"
            ))?;
            if done.contains("end") {
                break;
            }
        }
        // A room's name is the group's text above its first rate; the rates' own terms
        // (不可取消) must not end up on their neighbours.
        let group = js_str(if grouped { self.site.room_group } else { "" });
        let out = self.eval(&format!(
            "(()=>{{const g={group};const r=all({sel});window.__fitRows=r;\
             window.__fitTexts=r.map(rowText);window.__fitFirst=window.__fitTexts[0];\
             const lines=e=>e.innerText.split('\\n').map(x=>x.trim()).filter(x=>x);\
             const name=e=>{{const b=e.closest(g);const l=lines(b);\
             const end=l.indexOf(lines(r.find(x=>b.contains(x)))[0]);\
             return l.slice(0,end).filter(x=>!/^\\d+$|^照片/.test(x)).join(' | ')+' | '}};\
             return r.map((e,i)=>'row\\t'+i+'\\t'+(g?name(e):'')+window.__fitTexts[i]).join('\\n')}})()"
        ))?;
        let list = parse_rows(&out);
        if list.is_empty() {
            return Err("the list has no rows".to_string());
        }
        Ok(list)
    }

    /// Choose a row of the list read last, unless the page changed under it.
    fn click_row(&mut self, row: &Row) -> Result<(), String> {
        let out = self.eval(&format!(
            "(()=>{{const e=(window.__fitRows||[])[{i}];\
             if(!e||!e.isConnected||rowText(e)!==window.__fitTexts[{i}])return 'changed';\
             const find=t=>[...e.querySelectorAll('*')].filter(x=>vis(x)&&flat(x)===t).pop();\
             const b=find('更換房型')||find('查看此飯店房型')||find('選擇')||find('不換飯店')||find('不換房型');\
             if(!b)return 'no button';b.click();return 'clicked'}})()",
            i = row.index
        ))?;
        if out.contains("clicked") {
            return Ok(());
        }
        Err(format!("the row could not be chosen ({}): {}", out.trim(), shown(&row.text)))
    }

    /// Click the `nth` visible element of `selector` whose whole text is `text`.
    fn press(&mut self, selector: &str, text: &str, nth: usize) -> Result<(), String> {
        debug_assert!(BUTTONS.contains(&text));
        let find = format!("all({}).filter(e=>flat(e)==={})[{nth}]", js_str(selector), js_str(text));
        self.wait_for(&format!("!!({find})"), text)?;
        self.eval(&format!("(()=>{{({find}).click();return 'clicked'}})()")).map(|_| ())
    }

    fn wait_for(&mut self, condition: &str, what: &str) -> Result<(), String> {
        let paths: Vec<&str> = MAINTENANCE_PAGES.iter().map(|(p, _)| *p).collect();
        let js = format!(
            "(()=>{{const m={}.findIndex(p=>location.pathname.includes(p));if(m>=0)return 'maintenance '+m;\
             return !{}.some(l=>body.includes(l))&&({condition})?'yes':'no'}})()",
            js_list(&paths),
            js_list(LOADING_TEXTS)
        );
        let started = Instant::now();
        loop {
            let out = self.eval(&js)?;
            let word = out.lines().last().unwrap_or("").trim();
            if word == "yes" {
                return Ok(());
            }
            if let Some(i) = word.strip_prefix("maintenance ").and_then(|i| i.parse::<usize>().ok()) {
                let why = MAINTENANCE_PAGES.get(i).map_or("", |(_, why)| why);
                return Err(format!("{}: {why}", Status::Maintenance.label()));
            }
            if started.elapsed().as_secs() >= STEP_SECS {
                return Err(format!("{what} did not appear in {STEP_SECS}s"));
            }
            std::thread::sleep(Duration::from_millis(700));
        }
    }

    /// Evaluate one expression with the helpers every step uses.
    fn eval(&mut self, expression: &str) -> Result<String, String> {
        self.browser.eval(&format!(
            "(()=>{{{NO_DIALOGS}const vis=e=>!!e.offsetParent;\
             const flat=e=>e.innerText.replace(/\\s*\\n\\s*/g,' | ').replace(/\\s+/g,' ').trim();\
             const all=s=>[...document.querySelectorAll(s)].filter(vis);const rowText=flat;\
             const body=(document.body?document.body.innerText:'').replace(/\\s+/g,'');return {expression}}})()"
        ))
    }

    fn print_rows(&self, label: &str, list: &[Row], before: i64, basis: Basis, picked: Option<&Row>) {
        println!(
            "    {label}: {}{} | TWD = computed total for {} ({})",
            list.len(),
            if list.len() > self.rows { format!(", cheapest {} shown (--rows)", self.rows) } else { String::new() },
            self.adults,
            basis.explain()
        );
        let mut sorted: Vec<&Row> = list.iter().collect();
        sorted.sort_by_key(|r| (r.amount.is_none(), r.amount, r.index));
        for (i, r) in sorted.into_iter().enumerate() {
            let is_picked = picked.is_some_and(|p| p.index == r.index);
            if i < self.rows || is_picked {
                println!("{}", self.row_line(r, before, basis, is_picked, ""));
            }
        }
    }

    fn print_rooms(&self, rooms: &[Row], before: i64, want: &Conditions, picked: &Row) {
        println!("    rooms: {} rate(s) | TWD = computed total for {}", rooms.len(), self.adults);
        let mut sorted: Vec<&Row> = rooms.iter().collect();
        sorted.sort_by_key(|r| (r.amount.is_none(), r.amount, r.index));
        let mut hidden = 0;
        for r in sorted {
            let note = match judge(want, &r.text) {
                Fit::Yes => String::new(),
                Fit::No => {
                    hidden += 1;
                    continue;
                }
                Fit::Unstated(u) => format!(" [not stated: {}]", u.join(", ")),
            };
            println!("{}", self.row_line(r, before, self.site.hotel_basis, r.index == picked.index, &note));
        }
        if hidden > 0 {
            println!("        {hidden} rate(s) that do not meet the conditions not shown (--bed/--smoking/--breakfast any)");
        }
    }

    fn row_line(&self, r: &Row, before: i64, basis: Basis, picked: bool, note: &str) -> String {
        let total = match r.amount {
            Some(a) => format!("TWD {}", locale(basis.total(a, before, self.adults))),
            None => "no price".to_string(),
        };
        format!("      {} {total} | {}{note}", if picked { ">" } else { " " }, shown(&r.text))
    }
}

fn parse_rows(out: &str) -> Vec<Row> {
    out.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            if parts.next()? != "row" {
                return None;
            }
            let index = parts.next()?.parse().ok()?;
            let text = parts.next()?.trim().to_string();
            Some(Row { index, amount: amount(&text), text })
        })
        .collect()
}

/// The last amount in a row: `$22,700起`, `NT$+1,926元`, `-2,257元`, `NT$+0元`.
fn amount(text: &str) -> Option<i64> {
    static AMOUNT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\$\s*([+-]?\d{1,3}(?:,\d{3})*)|([+-]\d{1,3}(?:,\d{3})*)\s*元").expect("amount regex")
    });
    let found = AMOUNT.captures_iter(text).last()?;
    found.get(1).or(found.get(2))?.as_str().replace(',', "").replace('+', "").parse().ok()
}

fn amount_of(row: &Row) -> Result<i64, String> {
    row.amount.ok_or_else(|| format!("no price on the row: {}", shown(&row.text)))
}

fn cheapest<'a>(rows: impl Iterator<Item = &'a Row>) -> Option<&'a Row> {
    rows.filter(|r| r.amount.is_some()).min_by_key(|r| (r.amount, r.index))
}

/// Letters and digits only, so spacing, case and punctuation do not matter.
fn plain(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn has_name(text: &str, name: &str) -> bool {
    plain(text).contains(&plain(name))
}

fn has_field(text: &str, field: &str) -> bool {
    text.split('|').any(|f| f.trim() == field)
}

fn has_words(text: &str, words: &str) -> bool {
    words.split_whitespace().all(|w| text.contains(w))
}

fn one_hotel(list: &[Row], names: &[String]) -> Result<Row, String> {
    let hits: Vec<&Row> = list.iter().filter(|r| names.iter().any(|n| has_name(&r.text, n))).collect();
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!("no hotel \"{}\" among {} listed", names.join(" or "), list.len())),
        many => Err(format!(
            "\"{}\" matches {} hotels, give more of the name: {}",
            names.join(" or "),
            many.len(),
            many.iter().map(|r| hotel_title(&r.text)).collect::<Vec<_>>().join("; ")
        )),
    }
}

/// The cheapest rate that states every condition, else the cheapest that contradicts none,
/// with what it leaves unstated.
fn best_room(rooms: &[Row], want: &Conditions) -> Result<(Row, Vec<&'static str>), String> {
    let stated = |r: &&Row| judge(want, &r.text) == Fit::Yes;
    if let Some(r) = cheapest(rooms.iter().filter(stated)) {
        return Ok((r.clone(), Vec::new()));
    }
    let open = cheapest(rooms.iter().filter(|r| judge(want, &r.text) != Fit::No));
    match open.map(|r| (r, judge(want, &r.text))) {
        Some((r, Fit::Unstated(u))) => Ok((r.clone(), u)),
        _ => Err(format!(
            "none of the {} room rates meets the conditions; cheapest: {}",
            rooms.len(),
            cheapest(rooms.iter()).map(|r| shown(&r.text)).unwrap_or_default()
        )),
    }
}

/// The first field of a hotel row that is not a review score (`很棒4.7`, `1009份評鑑`).
fn hotel_title(text: &str) -> String {
    static SCORE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d\.\d$|評鑑$").expect("score regex"));
    let mut fields = text.split('|').map(str::trim);
    fields.find(|f| !SCORE.is_match(f)).unwrap_or("").to_string()
}

/// A row without its buttons and fold-out links.
fn shown(text: &str) -> String {
    text.split('|')
        .map(str::trim)
        .filter(|f| !BUTTONS.contains(f) && !f.ends_with('▼') && *f != "顯示詳細資訊")
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Departure and arrival time of a flight row.
fn times(text: &str) -> Vec<String> {
    text.split('|')
        .map(str::trim)
        .filter(|f| f.len() == 5 && f.as_bytes()[2] == b':')
        .take(2)
        .map(str::to_string)
        .collect()
}

/// A Lion flight row as two legs, each with the airline the row names:
/// `08:20 | .. | 11:55 | .. | 18:10 | .. | 20:25 | .. | 長榮航空 | +$7,052 | ..`
fn legs(text: &str) -> Option<(String, String)> {
    let fields: Vec<&str> = text.split('|').map(str::trim).collect();
    let at: Vec<usize> = (0..fields.len()).filter(|i| times(fields[*i]).len() == 1).collect();
    let [_, _, back, landing] = at.as_slice() else { return None };
    // After the last airport and its code; 全日空 has no 航空 in its name.
    let end = landing + 3;
    let airline = fields.get(end)?;
    let leg = |part: &[&str]| format!("{airline} | {}", part.join(" | "));
    Some((leg(&fields[..*back]), leg(&fields[*back..end])))
}

/// `長榮航空 08:20-11:55 TPE-KIX`
fn flight_line(text: &str) -> String {
    let fields: Vec<&str> = text.split('|').map(str::trim).collect();
    let code = |f: &&&str| f.len() == 3 && f.bytes().all(|b| b.is_ascii_uppercase());
    let codes: Vec<&str> = fields.iter().filter(code).take(2).copied().collect();
    let airline = fields.iter().find(|f| f.contains("航空")).copied().unwrap_or(fields[0]);
    format!("{airline} {} {}", times(text).join("-"), codes.join("-"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTOUR_OUT: &str = "長榮航空 | 08:20 | TPE | 2h35m | 直 | 11:55 | KIX | 經濟艙 | 機加酒每人 | $22,700起 | 選擇";
    const STAR_OUT: &str = "長榮航空 | TPE | 桃園國際機場 | 08:20 | 2h35m | 直飛 | KIX | 關西國際機場 | 11:55 | NT$+1,862元 | 選擇";

    fn rows(texts: &[&str]) -> Vec<Row> {
        let out: Vec<String> = texts.iter().enumerate().map(|(i, t)| format!("row\t{i}\t{t}")).collect();
        parse_rows(&format!("attaching to 5 tabs…\n{}\n", out.join("\n")))
    }

    #[test]
    fn amounts_and_flights_are_read_from_real_rows() {
        for (row, want) in [
            (SETTOUR_OUT, Some(22700)),
            (STAR_OUT, Some(1862)),
            ("梅小路旅館 | 含稅及附加費 | NT$-2,257元 | 選擇", Some(-2257)),
            ("不含早餐 | 尚餘30間房 | 含稅及附加費 | +6,435元 | 選擇", Some(6435)),
            ("NT$+0元", Some(0)),
            // gwebcdb masks long digit runs.
            ("$****", None),
        ] {
            assert_eq!(amount(row), want, "{row}");
        }
        assert_eq!(flight_line(SETTOUR_OUT), "長榮航空 08:20-11:55 TPE-KIX");
        assert_eq!(flight_line(STAR_OUT), "長榮航空 08:20-11:55 TPE-KIX");
        assert!(has_field(STAR_OUT, "直飛") && !has_field("轉機1次 | 直飛巴士", "直飛"));
        assert!(has_words(SETTOUR_OUT, "長榮 08:20") && !has_words(SETTOUR_OUT, "長榮 13:30"));
    }

    #[test]
    fn a_lion_row_is_an_outbound_with_its_return() {
        let row = "08:20 | 桃園機場 | TPE | 2h35m | 11:55 | 大阪關西機場 | KIX | 18:10 | 大阪關西機場 | KIX | 3h15m | 20:25 | 桃園機場 | TPE | 長榮航空 | +$7,052 | 每位差價(含稅) | 航班資訊 | 選擇";
        let (out, back) = legs(row).unwrap();
        assert_eq!(flight_line(&out), "長榮航空 08:20-11:55 TPE-KIX");
        assert_eq!(flight_line(&back), "長榮航空 18:10-20:25 KIX-TPE");
        assert!(has_words(&out, "長榮 08:20") && !has_words(&out, "18:10"));
        assert!(has_words(&back, "長榮 18:10") && !has_words(&back, "08:20"));
        assert_eq!(amount(row), Some(7052));
        assert_eq!(legs("Smart雙人房 | +$448 | 選擇"), None);
        // Read on the real page 2026-12-29: 56,278 + 3,024 was shown as 59,298.
        assert!((Basis::PartyDiff.total(3024, 56278, 2) - 59298).abs() <= ROUNDING);
    }

    #[test]
    fn totals_follow_what_each_list_counts() {
        // Read on the real pages 2026-12-28: each shown total was reached this way.
        assert_eq!(Basis::PersonDiff.total(1862, 42931, 2), 46655);
        assert_eq!(Basis::PartyDiff.total(2257, 40674, 2), 42931);
        assert_eq!(Basis::PerPerson.total(26772, 0, 2), 53544); // shown as 53,543
    }

    #[test]
    fn a_hotel_name_must_match_exactly_one_row() {
        let list = rows(&[
            "京都烏丸五條京王普雷利亞酒店 | 酒店 | $+5,934元",
            "Keio Prelia Shijo | 酒店 | $+6,000元",
            "Comfort Hotel Kyoto Horikawagojo | $+1,926元",
        ]);
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(one_hotel(&list, &names(&["普拉利亞", "普雷利亞"])).unwrap().index, 0);
        assert_eq!(one_hotel(&list, &names(&["comfort hotel  kyoto"])).unwrap().index, 2);
        assert!(one_hotel(&list, &names(&["酒店"])).unwrap_err().contains("matches 2 hotels"));
        assert_eq!(hotel_title("很棒4.7 | 1009份評鑑 | 京王普拉利亞 | Keio"), "京王普拉利亞");
        assert!(one_hotel(&list, &names(&["Granvia"])).unwrap_err().contains("among 3"));
    }

    #[test]
    fn the_cheapest_room_that_meets_the_conditions_is_chosen() {
        let want = Conditions {
            adults: 2,
            bed: "one-large".into(),
            smoking: "non-smoking".into(),
            breakfast: "none".into(),
            ..Default::default()
        };
        let list = rows(&[
            "2 張單人床 | 非吸煙客房 | 不含餐食 | $25,000",
            "1 張標準雙人床 | 不含餐食 | $25,100",
            "1 張標準雙人床 | 非吸煙客房 | 不含餐食 | $25,804",
            "1 張標準雙人床 | 非吸煙客房 | 不含餐食 | $25,517",
        ]);
        assert_eq!(best_room(&list, &want).unwrap().0.index, 3);
        let (row, unstated) = best_room(&list[..2], &want).unwrap();
        assert_eq!((row.index, unstated), (1, vec!["smoking"]));
        assert!(best_room(&list[..1], &want).unwrap_err().contains("none of the 1"));
    }

    #[test]
    fn no_order_button_is_ever_named() {
        for text in BUTTONS {
            assert!(!["結帳", "訂購", "預訂", "付款"].iter().any(|w| text.contains(w)), "{text}");
        }
    }
}
