//! Replacing a sight lists the plan text that still names it (real Turso, skipped without creds),
//! and a long command stops at once when the Turso login is gone (no network).

mod common;

use common::{bin, db_exec, nanos, seed_plan, teardown_plan, Guard};
use std::process::Command;

fn run(plan: &str, args: &[&str]) -> (bool, String) {
    let out = Command::new(bin())
        .args(args)
        .args(["--plan-id", plan])
        .env_remove("TRAVEL_PLAN_ID")
        .output()
        .expect("run travel");
    let text =
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

#[test]
fn replacing_a_sight_lists_where_the_old_one_is_still_named() {
    if db_exec("SELECT 1 AS n").is_none() {
        return;
    }
    let tag = nanos();
    let (plan, dest) = (format!("zztest-left-{tag}"), format!("zz_test_{tag}_left"));
    let _g = Guard::new({
        let (plan, dest) = (plan.clone(), dest.clone());
        move || teardown_plan(&plan, &dest)
    });
    seed_plan(&plan, &dest, 0);
    db_exec(&format!(
        "UPDATE plan_destinations SET display_name = '京都琵琶湖六天' WHERE plan_id = '{plan}'; \
         INSERT INTO days (plan_id, destination, day_number, date, day_type, status, theme_zh) \
           VALUES ('{plan}', '{dest}', 2, '2101-02-10', 'full', 'draft', '琵琶湖賞雪'); \
         INSERT INTO activities (id, plan_id, destination, day_number, session_type, sort_order, title, \
           booking_required, is_fixed_time, priority, source) VALUES \
           ('{plan}-a', '{plan}', '{dest}', 2, 'morning', 0, '琵琶湖谷纜車', 0, 0, 'want', 'user');"
    ))
    .expect("seed");

    let (ok, out) = run(&plan, &["set-activity-title", "2", "morning", "琵琶湖谷", "大原三千院"]);
    assert!(ok, "{out}");
    assert!(out.contains("plan name: 琵琶湖") && out.contains("day 2 theme_zh: 琵琶湖"), "{out}");

    let (ok, out) = run(&plan, &["find-text", "琵琶湖"]);
    assert!(ok && out.contains("2 of 3 texts"), "{out}");

    // Nothing else names the new sight, so removing it is quiet.
    let (ok, out) = run(&plan, &["delete-activity", "2", "morning", "三千院"]);
    assert!(ok && !out.contains("still mentioned"), "{out}");
}

#[test]
fn a_long_command_stops_first_when_the_login_is_gone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("zz-login-{}", nanos()));
    std::fs::create_dir_all(&dir).unwrap();
    let turso = dir.join("turso");
    std::fs::write(&turso, "#!/bin/sh\necho 'You are not logged in, please login with turso auth login'\n").unwrap();
    std::fs::set_permissions(&turso, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = Command::new(bin());
    cmd.args(["verify-site", "--plan-id", "zztest-none"])
        .env("TRAVEL_TURSO_BIN", &turso)
        .env("TRAVEL_TURSO_CONFIG_HOME", &dir);
    for name in ["TRAVEL_TURSO_READ_TOKEN", "TRAVEL_TURSO_WRITE_TOKEN", "TRAVEL_TURSO_URL", "TURSO_URL"] {
        cmd.env_remove(name);
    }
    let out = cmd.output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && err.contains("turso auth login --headless"), "{err}");
}
