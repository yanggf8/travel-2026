//! Real-Turso test: `travel status` prints the plan's FIT comparison (it used to
//! print nothing, so the offers could only be found through a write command).

use std::process::Command;

mod common;
use common::{bin, db_exec, is_credless, nanos, seed_plan, teardown_offers, teardown_plan, Guard};

#[test]
fn status_prints_the_fit_comparison() {
    if db_exec("SELECT 1 AS n").is_none() {
        return;
    }
    let tag = nanos();
    let plan = format!("zztest-sfit-{tag}");
    let dest = format!("zztest_sfit_{tag}");
    let offer = format!("zz_test_{tag}_sf");
    let source = format!("zzsf{tag}");
    let _g = Guard::new({
        let (plan, dest, offer) = (plan.clone(), dest.clone(), offer.clone());
        move || {
            teardown_offers(&[&offer]);
            teardown_plan(&plan, &dest);
        }
    });
    seed_plan(&plan, &dest, 10);
    db_exec(&format!(
        "INSERT INTO offers (id, source_id, type, name, price_per_person, currency, destination, \
            departure_date, return_date, nights, scraped_at, hotel_name) VALUES \
         ('{offer}', '{source}', 'package', 'ZZ PKG', 20000, 'TWD', '{dest}', '2026-11-12', \
            '2026-11-16', 4, '2026-09-30T00:00:00Z', 'ZZ HOTEL')"
    ))
    .expect("seed offer");
    db_exec(&format!(
        "INSERT INTO plan_fit_offers (plan_id, destination, offer_id, sort_order, booked) \
         VALUES ('{plan}', '{dest}', '{offer}', 0, 0)"
    ))
    .expect("seed FIT list");
    db_exec(&format!(
        "INSERT INTO plan_fit_notes (plan_id, destination, source_id, recommended, body_zh, body_en, room_zh, room_en) \
         VALUES ('{plan}', '{dest}', '{source}', 1, '理由文字', '', '25㎡', ''), \
                ('{plan}', '{dest}', '', 0, '比較段落', '', '', '')"
    ))
    .expect("seed FIT notes");

    for extra in [&[][..], &["--full"][..]] {
        let out = Command::new(bin())
            .arg("status")
            .args(extra)
            .args(["--plan-id", &plan])
            .env_remove("TRAVEL_PLAN_ID")
            .output()
            .expect("run travel status");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() && is_credless(&stderr) {
            eprintln!("skipping status FIT test: {}", stderr.trim());
            return;
        }
        assert!(out.status.success(), "status {extra:?}: {stderr}");
        for want in [
            "FIT Options (comparison, not booked):",
            &format!("★ {source}  TWD 20,000 / person"),
            "Hotel: ZZ HOTEL",
            "Room: 25㎡",
            "Reason: 理由文字",
            "Comparison: 比較段落",
        ] {
            assert!(stdout.contains(want), "status {extra:?} lacks {want:?}:\n{stdout}");
        }
    }
}
