//! Changing trip dates with days added or dropped, and the closing-day / public-holiday check,
//! end to end against real Turso. The fixture is shaped like a five-day Kyoto trip. Its year is
//! 2027 plus a multiple of 400, so weekdays are those of 2027 and no real holiday row is
//! touched. Skips when creds are absent.

mod common;

use common::{
    bin, db_exec, db_exec_teardown, is_credless, nanos, seed_plan, teardown_plan,
    teardown_trip_bookings, Guard,
};
use std::process::Command;
use std::sync::OnceLock;

#[derive(Clone)]
struct Fixture {
    n: u128,
    plan: String,
    dest: String,
    year: u128,
}

impl Fixture {
    /// `None` = no creds. `slot` keeps the tests of this file on different years.
    fn new(slot: u128) -> Option<Self> {
        static READY: OnceLock<bool> = OnceLock::new();
        let ready = READY.get_or_init(|| {
            let out = Command::new(bin()).args(["db", "migrate"]).output().expect("run migrate");
            let err = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() && is_credless(&err) {
                eprintln!("skipping (no creds): {}", err.trim());
                return false;
            }
            assert!(out.status.success(), "migrate failed: {err}");
            true
        });
        if !ready {
            return None;
        }
        let n = nanos();
        Some(Fixture {
            n,
            plan: format!("zz-test-{n}"),
            dest: format!("zz_test_{n}"),
            year: 2027 + 400 * (1 + slot * 6 + n / 1000 % 6),
        })
    }

    fn day(&self, md: &str) -> String {
        format!("{}-{md}", self.year)
    }

    fn place(&self, name: &str) -> String {
        format!("{name} zz{}", self.n)
    }

    fn sql(&self, sql: &str) {
        let sql = sql.replace("{P}", &format!("'{}', '{}'", self.plan, self.dest));
        db_exec(&sql).unwrap_or_else(|| panic!("no creds for {sql}"));
    }

    /// 2/12 to 2/16, five days with four sessions each.
    fn seed(&self) {
        seed_plan(&self.plan, &self.dest, 0);
        let mut sql = format!(
            "INSERT INTO destination_config (slug, display_name, timezone, currency) \
             VALUES ('{}', 'ZZ', 'Asia/Tokyo', 'JPY'); \
             INSERT INTO date_anchors (plan_id, destination, start_date, end_date, days) \
             VALUES ({{P}}, '{}', '{}', 5);",
            self.dest,
            self.day("02-12"),
            self.day("02-16")
        );
        for d in 1..=5 {
            let kind = ["arrival", "full", "full", "full", "departure"][d - 1];
            sql.push_str(&format!(
                "INSERT INTO days (plan_id, destination, day_number, date, theme, day_type, status) \
                 VALUES ({{P}}, {d}, '{}', 'theme {d}', '{kind}', 'draft');",
                self.day(&format!("02-{}", 11 + d))
            ));
            for s in ["morning", "noon", "afternoon", "evening"] {
                sql.push_str(&format!(
                    "INSERT INTO timesofday (plan_id, destination, day_number, session_type) \
                     VALUES ({{P}}, {d}, '{s}');"
                ));
            }
        }
        self.sql(&sql);
    }

    fn meal(&self, day: i64, text: &str) {
        self.sql(&format!(
            "INSERT INTO session_meals (plan_id, destination, day_number, session_type, sort_order, meal) \
             VALUES ({{P}}, {day}, 'noon', \
               (SELECT COUNT(*) FROM session_meals WHERE plan_id = '{}' AND day_number = {day}), '{text}');",
            self.plan
        ));
    }

    fn activity(&self, day: i64, title: &str, extra: &str) {
        let (cols, vals) = extra.split_once('=').map_or((String::new(), String::new()), |(c, v)| {
            (format!(", {c}"), format!(", '{v}'"))
        });
        self.sql(&format!(
            "INSERT INTO activities (plan_id, destination, day_number, session_type, sort_order, id, title{cols}) \
             VALUES ({{P}}, {day}, 'afternoon', 0, 'zz{}_{day}', '{title}'{vals});",
            self.n
        ));
    }

    fn teardown(&self) {
        let _ = db_exec_teardown(&format!(
            "DELETE FROM place_hours WHERE place LIKE '% zz{n}'; \
             DELETE FROM holidays WHERE country = 'japan' AND date LIKE '{y}-%'; \
             DELETE FROM destination_config WHERE slug = '{d}'; \
             DELETE FROM plan_document_days WHERE plan_id = '{p}'; \
             DELETE FROM catalog_runs WHERE command_summary LIKE '% zz{n} %' OR command_summary LIKE 'japan {y}..%'",
            n = self.n,
            y = self.year,
            d = self.dest,
            p = self.plan
        ));
        teardown_trip_bookings(&self.plan);
        teardown_plan(&self.plan, &self.dest);
    }

    fn run(&self, args: &[&str]) -> (bool, String, String) {
        let out = Command::new(bin())
            .args(args)
            .env_remove("TRAVEL_PLAN_ID")
            .env("TRAVEL_MAPS_DRY_DELETE", "1")
            .output()
            .expect("run travel");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn set_dates(&self, start: &str, end: &str, extra: &[&str]) -> (bool, String, String) {
        let (s, e) = (self.day(start), self.day(end));
        let mut args = vec!["set-dates", &s, &e, "--plan-id", &self.plan];
        args.extend(extra);
        self.run(&args)
    }

    fn place_hours(&self, name: &str, flags: &[&str]) {
        let place = self.place(name);
        let mut args = vec!["set-place-hours", &place];
        args.extend(flags);
        let (ok, out, err) = self.run(&args);
        assert!(ok, "{out}{err}");
    }

    /// `day date day_type theme variant_of sessions` for every day.
    fn days(&self) -> Vec<String> {
        let raw = db_exec(&format!(
            "SELECT group_concat(line, ';') AS v FROM (SELECT d.day_number || ' ' || substr(d.date, 6) || ' ' || \
               d.day_type || ' ' || COALESCE(d.theme, '-') || ' ' || COALESCE(d.variant_of, '-') || ' ' || \
               (SELECT COUNT(*) FROM timesofday t WHERE t.plan_id = d.plan_id AND t.day_number = d.day_number) AS line \
             FROM days d WHERE d.plan_id = '{}' ORDER BY d.day_number)",
            self.plan
        ))
        .expect("read days");
        let text = raw.raw().to_string();
        let from = text.find("1 0").unwrap_or_else(|| panic!("no day 1 in {text}"));
        text[from..].lines().next().unwrap().trim_matches(|c| "\"'} ]".contains(c)).split(';').map(String::from).collect()
    }

    fn count(&self, table: &str, cond: &str) -> String {
        db_exec(&format!("SELECT 'n=' || COUNT(*) AS n FROM {table} WHERE plan_id = '{}' AND {cond}", self.plan))
            .expect("count")
            .raw()
            .to_string()
    }
}

fn guard(f: &Fixture) -> Guard<impl FnMut()> {
    let f = f.clone();
    Guard::new(move || f.teardown())
}

/// The part of `out` under the heading of one day, up to the next blank line.
fn under<'a>(out: &'a str, heading: &str) -> &'a str {
    let at = out.find(heading).unwrap_or_else(|| panic!("no {heading:?} in {out}"));
    let rest = &out[at..];
    &rest[..rest.find("\n\n").unwrap_or(rest.len())]
}

#[test]
fn five_days_to_six_with_closing_days_and_the_holiday() {
    let Some(f) = Fixture::new(0) else { return };
    let _g = guard(&f);
    f.seed();

    // The Cabinet Office file as published: Shift_JIS, CRLF, holidays only.
    let csv = std::env::temp_dir().join(format!("zz_holidays_{}.csv", f.n));
    let text = format!(
        "国民の祝日・休日月日,国民の祝日・休日名称\r\n1955/1/1,元日\r\n{y}/2/11,建国記念の日\r\n{y}/2/23,天皇誕生日\r\n",
        y = f.year
    );
    std::fs::write(csv.with_extension("utf8"), text).unwrap();
    let sjis = Command::new("iconv")
        .args(["-f", "UTF-8", "-t", "CP932"])
        .arg(csv.with_extension("utf8"))
        .output()
        .expect("iconv");
    std::fs::write(&csv, sjis.stdout).unwrap();
    let url = format!("file://{}", csv.display());
    let (ok, out, err) = f.run(&["db", "fetch", "holidays", &url]);
    let _ = (std::fs::remove_file(&csv), std::fs::remove_file(csv.with_extension("utf8")));
    assert!(ok, "{out}{err}");
    assert!(out.contains("Stored 2 Japanese public holidays") && out.contains("(木) 建国記念の日"), "{out}");

    f.place_hours("Closed Holidays", &["--hours", "11:00-15:00", "--closed", "none", "--holidays", "closed"]);
    f.place_hours("Unknown Holidays", &["--hours", "11:00-15:00", "--closed", "none"]);
    f.place_hours("Closed Wednesdays", &["--hours", "09:00-18:00", "--closed", "Wed", "--holidays", "open"]);
    f.place_hours("Sight", &["--hours", "09:00-18:00", "--closed", "none", "--holidays", "open"]);
    for day in 1..=5 {
        f.meal(day, &format!("主選：午餐｜closed holidays　zz{}：本日週五有開｜map:{}", f.n, f.place("closed holidays")));
        f.meal(
            day,
            &format!(
                "主選：麵｜map:{}, 備選：飯｜map:{}",
                f.place("Unknown Holidays"),
                f.place("Closed Wednesdays")
            ),
        );
    }
    f.meal(2, "主選：無紀錄｜map:zz nowhere");
    f.activity(3, &format!("景點｜{}", f.place("Sight")), "notes=2/14晚上點燈");

    let (ok, out, err) = f.set_dates("02-09", "02-14", &["longer"]);
    assert!(ok, "{out}{err}");
    assert_eq!(
        f.days(),
        [
            "1 02-09 arrival theme 1 - 4",
            "2 02-10 full theme 2 - 4",
            "3 02-11 full theme 3 - 4",
            "4 02-12 full theme 4 - 4",
            "5 02-13 full - - 4",
            "6 02-14 departure theme 5 - 4",
        ]
    );
    assert!(out.contains("Added day 5") && out.contains("Day 5 is now day 6"), "{out}");
    assert!(out.contains("2/14") && out.contains("本日週五") && out.contains("WRONG WEEKDAY NOW"), "{out}");
    assert!(out.contains("建国記念の日"), "{out}");
    // One audited run, naming the change.
    assert!(f.count("operation_runs", "command_type = 'set-dates' AND version_after = 1").contains("n=1"));
    assert!(!f.count("plan_event_data", "key = 'days_added' AND value = '5'").contains("n=0"));

    let (_, out, err) = f.run(&["check-hours", "--plan-id", &f.plan]);
    let thu = under(&out, &format!("Day 3 · {} Thu", f.day("02-11")));
    let row = |text: &str, place: &str| {
        text.lines().find(|l| l.contains(place)).unwrap_or_else(|| panic!("{place} not in {text}")).to_string()
    };
    assert!(thu.contains("PUBLIC HOLIDAY 建国記念の日"), "{out}{err}");
    assert!(row(thu, "closed holidays").contains("CLOSED"), "{thu}");
    assert!(row(thu, "Unknown Holidays").contains("HOLIDAY?") && row(thu, "Unknown Holidays").contains("(main)"), "{thu}");
    assert!(row(thu, "Closed Wednesdays").contains("open") && row(thu, "Closed Wednesdays").contains("(backup)"), "{thu}");
    assert!(row(thu, "景點").trim_start().starts_with("open"), "{thu}");
    let wed = under(&out, &format!("Day 2 · {} Wed", f.day("02-10")));
    assert!(!wed.contains("PUBLIC HOLIDAY") && row(wed, "Closed Wednesdays").contains("CLOSED"), "{wed}");
    assert!(row(wed, "closed holidays").trim_start().starts_with("open"), "{wed}");
    assert!(row(wed, "zz nowhere").contains("no data"), "{wed}");
    // Closed on Wednesdays means one day out of the five it is planned on.
    let closed = out.lines().filter(|l| l.contains("Closed Wednesdays") && l.contains("CLOSED")).count();
    assert_eq!(closed, 1, "{out}");
}

#[test]
fn a_shorter_trip_writes_nothing_until_the_days_are_named() {
    let Some(f) = Fixture::new(1) else { return };
    let _g = guard(&f);
    f.seed();
    f.activity(3, "Byodo-in", "");
    // Day 6 is a variant of day 3, day 7 of day 4.
    f.sql(&format!(
        "INSERT INTO days (plan_id, destination, day_number, date, theme, day_type, status, variant_of) VALUES \
         ({{P}}, 6, '{}', 'rain 3', 'full', 'draft', 3), ({{P}}, 7, '{}', 'rain 4', 'full', 'draft', 4);",
        f.day("02-14"),
        f.day("02-15")
    ));
    let before = f.days();

    let (ok, out, err) = f.set_dates("02-12", "02-15", &[]);
    assert!(!ok, "{out}");
    assert!(err.contains("--drop-days") && out.contains("Byodo-in") && out.contains("(variant of day 3)"), "{out}{err}");
    assert_eq!(f.days(), before);
    assert!(f.count("operation_runs", "1 = 1").contains("n=0"));

    // Too many, a variant, and a day that is not there.
    for days in ["2,3", "6", "9"] {
        let (ok, out, _) = f.set_dates("02-12", "02-15", &["--drop-days", days]);
        assert!(!ok, "--drop-days {days}: {out}");
    }
    assert_eq!(f.days(), before);

    let (ok, out, err) = f.set_dates("02-12", "02-15", &["--drop-days", "3"]);
    assert!(ok, "{out}{err}");
    assert_eq!(
        f.days(),
        [
            "1 02-12 arrival theme 1 - 4",
            "2 02-13 full theme 2 - 4",
            "3 02-14 full theme 4 - 4",
            "4 02-15 departure theme 5 - 4",
            "5 02-14 full rain 4 3 0",
        ]
    );
    assert!(out.contains("Deleted:") && out.contains("Byodo-in"), "{out}");
    assert!(f.count("activities", "1 = 1").contains("n=0"));
    // A day back in at a chosen place.
    let (ok, out, err) = f.set_dates("02-12", "02-16", &["--add-at", "2"]);
    assert!(ok, "{out}{err}");
    assert_eq!(f.days()[1], "2 02-13 full - - 4");
    assert_eq!(f.days()[5], "6 02-15 full rain 4 4 0");
}

#[test]
fn booked_documented_and_recorded_days_are_not_dropped() {
    let Some(f) = Fixture::new(2) else { return };
    let _g = guard(&f);
    f.seed();
    f.activity(2, "Booked tour", "booking_status=booked");
    f.activity(3, "Walked", "record_status=done");
    f.sql(&format!("INSERT INTO plan_document_days (plan_id, doc_key, day_number) VALUES ('{}', 'zz-voucher', 4);", f.plan));
    let before = f.days();
    for (day, why) in [("2", "Booked tour"), ("3", "cannot be dropped"), ("4", "zz-voucher")] {
        let (ok, out, err) = f.set_dates("02-12", "02-15", &["--drop-days", day]);
        assert!(!ok && err.contains(why), "day {day}: {out}{err}");
    }
    // Adding a day before a recorded one would give it another number.
    let (ok, _, err) = f.set_dates("02-12", "02-17", &["--add-at", "2"]);
    assert!(!ok && err.contains("day 3 would become day 4"), "{err}");
    assert_eq!(f.days(), before);
    // The voucher follows its day; the recorded day keeps its number.
    let (ok, out, err) = f.set_dates("02-12", "02-17", &["--add-at", "4"]);
    assert!(ok, "{out}{err}");
    assert!(f.count("plan_document_days", "day_number = 5").contains("n=1"));
}
