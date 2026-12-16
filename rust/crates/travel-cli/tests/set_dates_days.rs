//! `set-dates` keeps `days.date` in step with the anchor, and the plan-selection
//! flag stays out of the stored reason. Skips cleanly when Turso creds are absent.

use std::process::Command;

mod common;
use common::{bin, db_exec, nanos, seed_plan, teardown_plan, Guard};

#[test]
fn set_dates_moves_itinerary_days_and_keeps_flags_out_of_reason() {
    if db_exec("SELECT 1").is_none() {
        return;
    }
    let tag = nanos();
    let plan = format!("test-setdates-{tag}");
    let dest = format!("setdates_{tag}");
    let _g = Guard::new({
        let (p, d) = (plan.clone(), dest.clone());
        move || teardown_plan(&p, &d)
    });
    seed_plan(&plan, &dest, 0);
    // Day 3 is a variant of Day 2, so it shares that day's date.
    db_exec(&format!(
        "INSERT INTO date_anchors (plan_id, destination, start_date, end_date, days) \
         VALUES ('{plan}', '{dest}', '2027-03-06', '2027-03-07', 2); \
         INSERT INTO days (plan_id, destination, day_number, date, day_type, status, variant_of) VALUES \
         ('{plan}', '{dest}', 1, '2027-03-06', 'arrival', 'draft', NULL), \
         ('{plan}', '{dest}', 2, '2027-03-07', 'departure', 'draft', NULL), \
         ('{plan}', '{dest}', 3, '2027-03-07', 'departure', 'draft', 2);"
    ))
    .expect("seed days");

    // Crosses a month end going back.
    let out = Command::new(bin())
        .args(["set-dates", "2027-02-28", "2027-03-01", "earlier", "start", "--plan-id", &plan])
        .env_remove("TRAVEL_PLAN_ID")
        .output()
        .expect("run set-dates");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains("Moved 3 itinerary day(s)"), "{stdout}");
    assert!(stdout.contains("Reason: earlier start\n"), "{stdout}");

    let dates = db_exec(&format!(
        "SELECT group_concat(date) AS d FROM \
         (SELECT date FROM days WHERE plan_id = '{plan}' ORDER BY day_number)"
    ))
    .expect("read days")
    .raw()
    .to_string();
    assert!(dates.contains("2027-02-28,2027-03-01,2027-03-01"), "{dates}");
}
