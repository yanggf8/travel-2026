//! Real-Turso test for `travel fit book` and the hotel's map pin: one order goes into a seeded
//! plan, a second run changes nothing it should not, and a bad order writes nothing.
//! Skips when creds are absent. PDFs are never uploaded (TRAVEL_DOCUMENTS_DRY_R2).

mod common;

use common::{
    bin, db_exec, db_exec_teardown, nanos, seed_plan, teardown_plan, teardown_trip_bookings, Guard,
};
use std::process::Command;

/// Two tests writing the shared DB at once get SQLITE_BUSY, so they take turns.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Fixture {
    plan: String,
    dest: String,
    agency: String,
    old_offer: String,
    pdf: String,
}

impl Fixture {
    fn seed(&self) {
        let Fixture { plan, dest, agency, old_offer, pdf } = self;
        seed_plan(plan, dest, 0);
        let mut sql = format!(
            "INSERT INTO destination_config (slug, display_name, timezone, currency) \
               VALUES ('{dest}', '{dest}', 'Asia/Tokyo', 'JPY'); \
             INSERT INTO ota_sources (source_id, name, status) VALUES ('{agency}', 'ZZ Agency', 'active'); \
             INSERT INTO fit_sources (source_id, destination, product_code, kind, url_template, ready_text, \
               reference_only, note) VALUES ('{agency}', '{dest}', '', 'search', 'https://zz.test', 'x', 0, ''); \
             INSERT INTO date_anchors (plan_id, destination, start_date, end_date, days) \
               VALUES ('{plan}', '{dest}', '2101-02-09', '2101-02-11', 3); \
             INSERT INTO offers (id, source_id, type, price_per_person, currency, destination, departure_date, \
               return_date, nights, scraped_at, hotel_name, flight_outbound, flight_return) VALUES \
               ('{old_offer}', '{agency}', 'package', 20000, 'TWD', '{dest}', '2101-02-09', '2101-02-11', 2, \
               '2026-01-01T00:00:00Z', 'ZZ', 'BR132 08:20-11:55', 'BR131 12:55-15:05'); \
             INSERT INTO plan_fit_offers (plan_id, destination, offer_id, sort_order, booked) \
               VALUES ('{plan}', '{dest}', '{old_offer}', 0, 0); \
             INSERT INTO timesofday (plan_id, destination, day_number, session_type, focus_zh) \
               VALUES ('{plan}', '{dest}', 3, 'noon', '12:55起飛（尚未訂購）'); \
             INSERT INTO activities (id, plan_id, destination, day_number, session_type, sort_order, title, \
               booking_required, is_fixed_time, priority, source, lat, lon) VALUES \
               ('{plan}-a', '{plan}', '{dest}', 1, 'afternoon', 0, '京王測試旅館五條 入住｜check-in', 0, 0, \
               'want', 'user', 34.5, 135.5);"
        );
        for (n, kind) in [(1, "arrival"), (2, "full"), (3, "departure")] {
            sql.push_str(&format!(
                "INSERT INTO days (plan_id, destination, day_number, date, day_type, status) \
                 VALUES ('{plan}', '{dest}', {n}, '2101-02-{:02}', '{kind}', 'draft');",
                8 + n
            ));
        }
        for p in ["process_3_4_packages", "process_3_transportation", "process_4_accommodation"] {
            sql.push_str(&format!(
                "INSERT INTO process_statuses (plan_id, destination, process_id, status) \
                 VALUES ('{plan}', '{dest}', '{p}', 'pending');"
            ));
        }
        db_exec(&sql).expect("seed");
        std::fs::write(pdf, b"%PDF-1.4\n%%EOF\n").expect("pdf");
    }

    fn teardown(&self) {
        let Fixture { plan, dest, agency, pdf, .. } = self;
        let _ = std::fs::remove_file(pdf);
        teardown_trip_bookings(&plan.replace('-', "_"));
        let _ = db_exec_teardown(&format!(
            "DELETE FROM offers WHERE destination = '{dest}'; \
             DELETE FROM fit_sources WHERE destination = '{dest}'; \
             DELETE FROM ota_sources WHERE source_id = '{agency}'; \
             DELETE FROM route_place_geocodes WHERE instr(query_key, '{dest}') > 0; \
             DELETE FROM destination_config WHERE slug = '{dest}'; \
             DELETE FROM catalog_runs WHERE command_summary LIKE '{dest}%'"
        ));
        teardown_plan(plan, dest);
    }

    fn run(&self, args: &[&str]) -> (bool, String) {
        let out = Command::new(bin())
            .args(args)
            .args(["--plan-id", &self.plan])
            .env("TRAVEL_DOCUMENTS_DRY_R2", "1")
            .env_remove("TRAVEL_PLAN_ID")
            .output()
            .expect("run travel");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    }

    fn book(&self, extra: &[&str]) -> (bool, String) {
        let mut args = vec![
            "fit", "book", "--source", &self.agency, "--order", "77", "--total", "57271", "--pax", "2",
            "--booked-date", "2026-01-02", "--url", "https://zz.test/p", "--airline", "長榮航空",
            "--out", "BR132 TPE/T2 08:20 KIX/T1 11:55", "--back", "BR129 KIX/T1 18:10 TPE/T2 20:25",
            "--hotel", "京王測試旅館五條 ZZ Test Hotel", "--room-zh", "特大床", "--ticket", &self.pdf,
        ];
        args.extend(extra);
        self.run(&args)
    }

    fn one(&self, sql: &str) -> String {
        let sql = sql.replace("{p}", &self.plan).replace("{d}", &self.dest);
        db_exec(&sql).and_then(|r| r.scalar()).unwrap_or_else(|| panic!("no value for {sql}"))
    }
}

fn fixture() -> Option<Fixture> {
    db_exec("SELECT 1 AS n")?;
    let tag = nanos();
    Some(Fixture {
        plan: format!("zztest-book-{tag}"),
        dest: format!("zz_test_{tag}_book"),
        agency: format!("zztest{tag}"),
        old_offer: format!("zz_test_{tag}_old"),
        pdf: std::env::temp_dir().join(format!("zz-book-{tag}.pdf")).to_str().unwrap().to_string(),
    })
}

#[test]
fn one_order_is_written_once_and_can_be_run_again() {
    let _lock = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let Some(f) = fixture() else { return };
    let f = std::sync::Arc::new(f);
    let _g = Guard::new({
        let f = f.clone();
        move || f.teardown()
    });
    f.seed();
    let version = "SELECT version AS v FROM plans WHERE plan_id = '{p}'";

    // Refused orders and the preview write nothing.
    let (ok, out) = f.book(&["--dry-run"]);
    assert!(ok && out.contains("DRY RUN") && out.contains("--voucher"), "{out}");
    let (ok, out) = f.book(&["--voucher", "/nonexistent.pdf"]);
    assert!(!ok && out.contains("cannot read"), "{out}");
    assert_eq!(f.one(version), "0");

    for round in 1..=2 {
        let (ok, out) = f.book(&[]);
        assert!(ok, "round {round}: {out}");
        assert!(out.contains("Order 77 is in the plan"), "{out}");
        // The leftovers are named, not rewritten.
        assert!(out.contains("day 3 noon focus_zh: "), "{out}");
        assert!(out.contains("尚未訂購"), "{out}");
        if round == 1 {
            assert!(out.contains("Map pin: kept from"), "{out}");
            assert!(out.contains("12:55"), "{out}");
        }

        assert_eq!(f.one("SELECT COUNT(*) AS n FROM plan_fit_offers WHERE plan_id = '{p}'"), "1");
        assert_eq!(
            f.one("SELECT o.price_per_person || ' ' || o.flight_return || ' ' || p.booked AS v \
                   FROM plan_fit_offers p JOIN offers o ON o.id = p.offer_id WHERE p.plan_id = '{p}'"),
            "28636 BR129 18:10-20:25 1"
        );
        assert_eq!(
            f.one("SELECT flight_number || departure_terminal || departure_time || flight_date AS v \
                   FROM flight_legs WHERE plan_id = '{p}' AND direction = 'return'"),
            "BR129T118:102101-02-11"
        );
        assert_eq!(
            f.one("SELECT COUNT(*) AS n FROM process_statuses WHERE plan_id = '{p}' AND status = 'booked'"),
            "3"
        );
        assert_eq!(
            f.one("SELECT COUNT(*) AS n FROM plan_document_days WHERE plan_id = '{p}' AND doc_key = 'eticket'"),
            "2"
        );
        assert!(f.one("SELECT body_zh AS v FROM plan_fit_notes WHERE plan_id = '{p}'").contains("兩人總價 57,271"));
        assert_eq!(
            f.one("SELECT populated_from AS v FROM hotels WHERE plan_id = '{p}'"),
            format!("booking:{}_77", f.agency)
        );
        assert_eq!(
            f.one("SELECT lat || ',' || lon AS v FROM route_place_geocodes WHERE instr(query_key, '{d}') > 0"),
            "34.5,135.5"
        );
    }
}

#[test]
fn set_hotel_moves_the_pin_only_to_the_same_hotel() {
    let _lock = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let Some(f) = fixture() else { return };
    let f = std::sync::Arc::new(f);
    let _g = Guard::new({
        let f = f.clone();
        move || f.teardown()
    });
    f.seed();
    let pins = "SELECT COUNT(*) AS n FROM route_place_geocodes WHERE instr(query_key, '{d}') > 0";

    let (ok, out) = f.run(&["set-hotel", "--name", "Harbour View Hotel Test", "--lat", "35.1", "--lon", "135.2"]);
    assert!(ok && out.contains("set from --lat/--lon"), "{out}");
    let (ok, out) = f.run(&["set-hotel", "--name", "海景測試 Harbour View Hotel Test"]);
    assert!(ok && out.contains("kept from \"Harbour View Hotel Test\""), "{out}");
    assert_eq!(f.one(pins), "2");

    let (ok, out) = f.run(&["set-hotel", "--name", "Mountain Lodge Elsewhere"]);
    assert!(ok && out.contains("no map pin") && out.contains("set-place-geocode"), "{out}");
    assert_eq!(f.one(pins), "2");
    let (ok, out) = f.run(&["set-hotel", "--lat", "35.1"]);
    assert!(!ok && out.contains("together"), "{out}");
}
