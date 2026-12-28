//! `travel fit` end to end against real Turso, with stub gwebcdb commands in place of the
//! browser. Skips when creds are absent.

mod common;

use common::{bin, db_exec, db_exec_teardown, is_credless, nanos, Guard};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// One run's fixtures: its own agencies, destination and (far-future) year.
#[derive(Clone)]
struct Fixture {
    id: String,
    dest: String,
    year: u128,
    stubs: PathBuf,
}

impl Fixture {
    /// `None` = no creds.
    fn new() -> Option<Self> {
        // Once per test binary: the tests run in parallel and each needs the schema.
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
            id: format!("zztest{n}"),
            dest: format!("zz_test_{n}"),
            year: 2100 + n / 1000 % 7000,
            stubs: std::env::temp_dir().join(format!("fit_search_{n}")),
        })
    }

    fn agency(&self, suffix: &str) -> String {
        format!("{}{suffix}", self.id)
    }

    fn seed(&self, agencies: &[&str]) {
        let mut sql = format!(
            "INSERT INTO destination_config (slug, display_name, timezone, currency) \
             VALUES ('{}', 'ZZ', 'Asia/Tokyo', 'JPY');",
            self.dest
        );
        for a in agencies {
            let id = self.agency(a);
            sql.push_str(&format!(
                "INSERT INTO ota_sources (source_id, name, status) VALUES ('{id}', 'Agency {a}', 'active');"
            ));
        }
        db_exec(&sql).expect("seed");
    }

    fn capture(&self, name: &str, agency: &str, text: &str) -> String {
        let id = format!("{}_{name}", self.id);
        db_exec(&format!(
            "INSERT INTO captures (capture_id, source_id, url, captured_at, raw_text) VALUES \
             ('{id}', '{}', 'https://zz.test/{name}', '2026-01-02T03:04:05Z', '{text}')",
            self.agency(agency)
        ))
        .expect("seed capture");
        id
    }

    fn teardown(&self) {
        let (id, dest, year) = (&self.id, &self.dest, self.year);
        let _ = db_exec_teardown(&format!(
            "DELETE FROM fit_sources WHERE destination = '{dest}'; \
             DELETE FROM offers WHERE destination = '{dest}'; \
             DELETE FROM captures WHERE source_id LIKE '{id}%'; \
             DELETE FROM ota_sources WHERE source_id LIKE '{id}%'; \
             DELETE FROM destination_config WHERE slug = '{dest}'; \
             DELETE FROM holidays WHERE date LIKE '{year}-%' AND name = '{id}'; \
             DELETE FROM catalog_runs WHERE command_summary LIKE '{id}%' OR command_summary LIKE '{dest}%'"
        ));
        let _ = std::fs::remove_dir_all(&self.stubs);
    }

    fn run(&self, args: &[&str], stdin: Option<&str>) -> (bool, String, String) {
        let path = format!("{}:{}", self.stubs.display(), std::env::var("PATH").unwrap());
        let mut child = Command::new(bin())
            .args(args)
            .env("PATH", path)
            .env("STUB_DIR", &self.stubs)
            .env("STUB_ID", &self.id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run travel");
        child.stdin.take().unwrap().write_all(stdin.unwrap_or("").as_bytes()).ok();
        let out = child.wait_with_output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn ok(&self, args: &[&str], stdin: Option<&str>) -> String {
        let (ok, out, err) = self.run(args, stdin);
        assert!(ok, "travel {args:?} failed\nstdout: {out}\nstderr: {err}");
        out
    }

    fn set_source(&self, agency: &str, extra: &[&str]) {
        let id = self.agency(agency);
        let mut args = vec!["fit", "set-source", &id, "--dest", &self.dest];
        args.extend(extra);
        self.ok(&args, None);
    }
}

fn stub(dir: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The block of output for one page, from its `[n/m]` line to the next blank line.
fn block<'a>(out: &'a str, agency: &str) -> &'a str {
    out.split("\n\n")
        .find(|b| b.starts_with('[') && b.lines().next().unwrap().contains(agency))
        .unwrap_or_else(|| panic!("no page block for {agency} in:\n{out}"))
}

#[test]
fn read_states_a_result_for_every_registered_page() {
    let Some(f) = Fixture::new() else { return };
    let _g = Guard::new({
        let f = f.clone();
        move || f.teardown()
    });
    f.seed(&["ok", "late", "loading", "closed", "other", "wall", "form"]);
    let y = f.year;
    let product = f.capture("ok", "ok", &format!("{y}/2/3 TWD29,388 {y}/2/10 TWD19,888"));
    f.capture("late", "late", "searching");
    f.capture("loading", "loading", "TWD");
    f.capture("other", "other", "1月10日 1月14日 TWD12,893");

    // The stub page is the last path segment of the URL that was opened last.
    stub(
        &f.stubs,
        "gwebcdb-bridge",
        r#"case "$1" in
  navigate) echo "$GWEBCDB_AGENT_ID $2" >> "$STUB_DIR/opened"; echo "$2" | sed 's/.*test.//;s/?.*//' > "$STUB_DIR/page";;
  eval) case "$2" in *innerText*) case $(cat "$STUB_DIR/page") in
      ok|other) echo "ready 900";; late) echo "waiting 900";; loading) echo "loading 900";; closed) echo "maintenance 0";; wall) echo "waiting 12";; esac;; esac;;
esac"#,
    );
    stub(
        &f.stubs,
        "gwebcdb-ota",
        r#"[ -n "$TURSO_URL" ] && [ -n "$TURSO_TOKEN" ] || { echo "no database credentials" >&2; exit 1; }
printf 'capture_id\t%s_%s\nsource_id\t%s\n' "$STUB_ID" "$(cat "$STUB_DIR/page")" "$3""#,
    );
    stub(&f.stubs, "gwebcdb-registry", r#"echo "$@" >> "$STUB_DIR/registry""#);

    f.set_source("ok", &["--kind", "product", "--product", "P1", "--url", "https://zz.test/ok", "--ready", "TWD"]);
    let dated = |page: &str| format!("https://zz.test/{page}?d={{depart_ymd}},{{return_ymd}}");
    for (agency, note) in [("late", "slow"), ("loading", "x"), ("closed", "x"), ("other", "x"), ("wall", "x")] {
        f.set_source(agency, &["--kind", "search", "--url", &dated(agency), "--ready", "TWD", "--note", note]);
    }
    f.set_source("form", &["--kind", "form", "--url", "https://zz.test/form"]);

    let (start, end) = (format!("{y}-02-03"), format!("{y}-02-04"));
    let args = [
        "fit", "read", "--dest", &f.dest, "--start", &start, "--end", &end, "--nights", "4", "--wait", "1",
        // The stored conditions are the owner's, so tests always say the party size.
        "--pax", "2",
    ];
    let mut dry = args.to_vec();
    dry.push("--dry-run");
    let out = f.ok(&dry, None);
    assert!(out.contains(&format!("https://zz.test/late?d={y}0204,{y}0208")), "{out}");
    assert!(!out.contains("status") && !f.stubs.join("opened").exists(), "dry run opens nothing: {out}");

    let out = f.ok(&args, None);
    // One product page + five dated pages for two departures + the form.
    assert!(out.contains("12 page(s)") && out.contains("all airlines"), "{out}");
    let ok = block(&out, &f.agency("ok"));
    assert!(ok.contains(&format!("status   read (shows {y}-02-03; not {y}-02-04)")), "{ok}");
    assert!(ok.contains(&format!("show-capture {product}")), "{ok}");
    let late = block(&out, &f.agency("late"));
    assert!(late.contains("status   not ready") && late.contains("note     slow"), "{late}");
    let loading = block(&out, &f.agency("loading"));
    assert!(loading.contains("status   not ready (the page still says it is loading"), "{loading}");
    let closed = block(&out, &f.agency("closed"));
    assert!(closed.contains("status   closed for maintenance") && closed.contains("23:30-24:00"), "{closed}");
    assert!(block(&out, &f.agency("other")).contains("status   dates do not match"), "{out}");
    assert!(block(&out, &f.agency("wall")).contains("status   blocked"), "{out}");
    assert!(block(&out, &f.agency("form")).contains("status   fill in by hand"), "{out}");
    assert!(
        out.contains("Result: 1 read, 4 not ready, 2 dates do not match, 2 blocked, 2 closed for maintenance, 1 fill in by hand"),
        "{out}"
    );
    let opened = std::fs::read_to_string(f.stubs.join("opened")).unwrap();
    assert_eq!(opened.lines().count(), 11, "the form is not opened: {opened}");
    assert_eq!(std::fs::read_to_string(f.stubs.join("registry")).unwrap().trim(), "release");

    // Narrowing to one agency names the ones left out, and nothing read is an error.
    let only = f.agency("wall");
    let mut narrowed = args.to_vec();
    narrowed.extend(["--source", &only]);
    let (ok, out, err) = f.run(&narrowed, None);
    assert!(!ok && err.contains("no page was read"), "{err}");
    let left = out.lines().find(|l| l.starts_with("Left out by --source")).expect("left-out line");
    for a in ["ok", "late", "other", "form"] {
        assert!(left.contains(&f.agency(a)), "{left}");
    }
}

#[test]
fn save_and_compare_quotes() {
    let Some(f) = Fixture::new() else { return };
    let _g = Guard::new({
        let f = f.clone();
        move || f.teardown()
    });
    f.seed(&["a", "ref", "none"]);
    let y = f.year;
    // A holiday on every weekday of the trip but the first, whatever weekdays those are.
    let holidays: Vec<String> = (4..=7)
        .map(|d| format!("('{y}-02-{d:02}', 'taiwan', '{}', 2, {y}, 'zz', 'zz', 'zz')", f.id))
        .collect();
    db_exec(&format!(
        "INSERT INTO holidays (date, country, name, is_holiday, year, source_url, source_label, fetched_at) VALUES {}",
        holidays.join(", ")
    ))
    .expect("seed holidays");
    f.set_source("a", &["--kind", "product", "--product", "P1", "--url", "https://zz.test/a", "--ready", "TWD"]);
    f.set_source("ref", &["--kind", "list", "--url", "https://zz.test/r", "--ready", "TWD", "--reference-only"]);
    f.set_source("none", &["--kind", "form", "--url", "https://zz.test/n"]);
    let cap = f.capture("a", "a", "TWD");

    let (a, reference) = (f.agency("a"), f.agency("ref"));
    let head = "source\tproduct\tdeparture_date\treturn_date\tprice_per_person\tairline\tflight_outbound\tflight_return\thotel_name\tseats_left\turl\tcapture";
    let first = format!(
        "{head}\n\
         {a}\tP1\t{y}-02-03\t{y}-02-07\t29,388\tZZ Air\tZZ1 15:20-17:50\tZZ2 13:35-14:20\tZZ Inn\t2\t-\t{cap}\n\
         {reference}\tR9\t{y}-02-03\t{y}-02-07\t20000\t-\t-\t-\t-\t-\thttps://zz.test/r9\t-\n"
    );
    let save = ["fit", "save", "--dest", &f.dest, "--tsv", "-"];
    let out = f.ok(&save, Some(&first));
    assert!(out.contains("2 quote(s), 2 new"), "{out}");
    let id = out.lines().next().unwrap().split(" | ").next().unwrap().to_string();

    let (start, end) = (format!("{y}-02-01"), format!("{y}-02-28"));
    let compare = ["fit", "compare", "--start", &start, "--end", &end, "--dest", &f.dest, "--pax", "3"];
    let out = f.ok(&compare, None);
    let (cheap, dear) = (out.find("TWD 60,000 total").unwrap(), out.find("TWD 88,164 total").unwrap());
    assert!(cheap < dear, "cheapest first: {out}");
    assert_eq!(out.matches("REFERENCE PRICE ONLY").count(), 1, "{out}");
    for want in [
        "ZZ1 15:20-17:50", "ZZ2 13:35-14:20", "ZZ Inn", "2 seats left", "checked 2026-01-02 03:04 UTC",
        "https://zz.test/a", &id, "seats not recorded", "No quote in this range yet (1 of 3)",
        &f.agency("none"),
    ] {
        assert!(out.contains(want), "{want} missing in:\n{out}");
    }
    let weekday = db_exec(&format!("SELECT strftime('%w', '{y}-02-03') AS d")).unwrap().scalar().unwrap();
    let leave = if weekday == "0" || weekday == "6" { 0 } else { 1 };
    assert!(out.contains(&format!("{leave} leave day(s)")), "{out}");

    // The same price again only moves the check time and the seats; a new price replaces it.
    let again = format!("{head}\n{a}\tP1\t{y}-02-03\t{y}-02-07\t29388\tZZ Air\tZZ1 15:20-17:50\tZZ2 13:35-14:20\tZZ Inn\t1\thttps://zz.test/a\t-\n");
    let out = f.ok(&save, Some(&again));
    assert!(out.contains("1 quote(s), 0 new") && out.contains(&id), "{out}");
    let out = f.ok(&compare, None);
    assert!(out.contains("1 seats left") && !out.contains("checked 2026-01-02"), "{out}");

    // An older check may not overwrite a newer one.
    let (ok, _, err) = f.run(&save, Some(&first));
    assert!(!ok && err.contains("already checked"), "{err}");

    let cheaper = again.replace("29388", "27000").replace("\t1\thttps", "\t0\thttps");
    std::thread::sleep(std::time::Duration::from_secs(1));
    f.ok(&save, Some(&cheaper));
    let out = f.ok(&compare, None);
    assert!(out.contains("TWD 81,000 total") && !out.contains("88,164"), "{out}");
    assert!(out.contains("FULL"), "{out}");

    // Nothing of a bad file is written.
    let bad = format!("{first}{a}\tP1\t{y}-02-03\t{y}-02-07\t1\t-\t-\t-\t-\t-\t-\tno_such_capture\n");
    let (ok, _, err) = f.run(&save, Some(&bad.replace("20000", "19999")));
    assert!(!ok && err.contains("no_such_capture"), "{err}");
    assert!(!f.ok(&compare, None).contains("59,997"));

    // An agency that is not registered for the destination is refused.
    let stray = first.replace(&reference, "zz_unregistered");
    let (ok, _, err) = f.run(&save, Some(&stray));
    assert!(!ok && err.contains("set-source"), "{err}");
}

#[test]
fn set_source_keeps_what_is_not_given_and_removes() {
    let Some(f) = Fixture::new() else { return };
    let _g = Guard::new({
        let f = f.clone();
        move || f.teardown()
    });
    f.seed(&["a"]);
    let id = f.agency("a");
    f.set_source("a", &["--kind", "list", "--url", "https://zz.test/a", "--ready", "TWD"]);
    f.set_source("a", &["--reference-only"]);
    let out = f.ok(&["fit", "sources", "--dest", &f.dest], None);
    assert!(out.contains("https://zz.test/a") && out.contains("reference price only"), "{out}");

    let (ok, _, err) = f.run(&["fit", "set-source", "zz_nobody", "--dest", &f.dest], None);
    assert!(!ok && err.contains("set-ota-source"), "{err}");
    let (ok, _, err) = f.run(&["fit", "set-source", &id, "--dest", "zz_nowhere"], None);
    assert!(!ok && err.contains("destination_config"), "{err}");

    f.set_source("a", &["--remove"]);
    assert!(f.ok(&["fit", "sources", "--dest", &f.dest], None).contains("FIT sources: 0"));
    let runs = db_exec(&format!(
        "SELECT count(*) AS n FROM catalog_runs WHERE command_summary LIKE '{id}/%'"
    ))
    .unwrap()
    .scalar();
    assert_eq!(runs.as_deref(), Some("3"), "each change is audited");
}

#[test]
fn options_refuses_what_it_cannot_do() {
    let Some(f) = Fixture::new() else { return };
    let _g = Guard::new({
        let f = f.clone();
        move || f.teardown()
    });
    f.seed(&["a"]);
    f.set_source("a", &["--kind", "list", "--url", "https://zz.test/a", "--ready", "TWD"]);
    let base = [
        "fit", "options", "--dest", &f.dest, "--start", "2027-02-08", "--end", "2027-02-10", "--nights", "4,5",
        "--pax", "2", "--smoking", "any", "--breakfast", "any", "--bed",
    ];
    let with = |bed: &'static str| [&base[..], &[bed]].concat();
    let (ok, _, err) = f.run(&with("huge"), None);
    assert!(!ok && err.contains("--bed must be one-large"), "{err}");
    let (ok, _, err) = f.run(&with("one-large"), None);
    assert!(!ok && err.contains("no agency here that `fit options` can drive"), "{err}");
    let (ok, _, err) = f.run(&["fit", "set-conditions"], None);
    assert!(!ok && err.contains("at least one of"), "{err}");
}
