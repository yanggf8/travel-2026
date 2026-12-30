//! `travel fit` — search agency flight+hotel packages (FIT) across many agencies and
//! departure dates:
//!   `set-source` / `sources`  which agency pages to open for a destination
//!   `read`                    open every one of them and store the page text
//!   `save`                    store the quotes the agent read off those pages
//!   `compare`                 the quotes side by side, plus the agencies still missing
//!   `options`                 at the agencies it can drive: every flight, hotel and room,
//!                             and the agency's own total for one choice on every date
//!   `book`                    write the order that was placed into its plan
//!   `set-conditions` / `conditions`  the traveller's standing conditions
//!
//! The agent is the parser: no offer is extracted from a page and stored. `options` reads
//! list rows only to print them and to pick the one to click.

mod book;
mod browser;
mod compare;
mod conditions;
mod options;
mod read;
mod rooms;
mod save;
mod sources;

use chrono::NaiveDate;

const USAGE: &str = "Usage:
  travel fit set-source <source_id> --dest <slug> [--product <code>] --kind product|search|list|form
      --url <template> --ready <text> [--reference-only | --not-reference-only] [--note <text>]
  travel fit set-source <source_id> --dest <slug> [--product <code>] --remove
  travel fit sources [--dest <slug>]
  travel fit set-conditions [--pax N] [--bed one-large|one-king|two-single|any]
      [--smoking non-smoking|any] [--breakfast none|included|any]
  travel fit conditions
  travel fit read --dest <slug> --start <date> --end <date> --nights <N|N,N|N-N> [--pax N]
      [--source <id,id>] [--airline <IATA>] [--wait <seconds>] [--dry-run]
  travel fit options --dest <slug> --start <date> --end <date> --nights <N|N,N|N-N>
      [--out \"<airline time>\"] [--back \"<airline time>\"] [--hotel \"<name>[,<other spelling>]\"]
      [--pax N] [--bed ..] [--smoking ..] [--breakfast ..]
      [--source <id,id>] [--airline <IATA>] [--rows N] [--wait <seconds>]
  travel fit save --dest <slug> --tsv <path|->
  travel fit compare --start <date> --end <date> [--dest <slug>] [--pax N]
  travel fit book --plan-id <id> --source <source_id> --order <number> --total <TWD, all travellers>
      --url <agency page> --airline \"<name>\" --out \"BR132 TPE/T2 08:20 KIX/T1 11:55\"
      --back \"BR129 KIX/T1 18:10 TPE/T2 20:25\" --hotel \"<name>\" [--booked-date <date>] [--pax N]
      [--room-zh <text>] [--room-en <text>] [--address <text>] [--phone <text>] [--lat N --lon N]
      [--hotel-note <text>] [--note-zh <text>] [--note-en <text>]
      [--ticket <pdf>]... [--voucher <pdf>] [--dest <slug>] [--dry-run]

  --start/--end are DEPARTURE dates (YYYY-MM-DD), both included.";

pub async fn dispatch(args: &[String]) -> Result<(), String> {
    let Some((sub, rest)) = args.split_first() else {
        return Err(USAGE.to_string());
    };
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    match sub.as_str() {
        "set-source" => sources::run_set(rest).await,
        "sources" => sources::run_list(rest).await,
        "set-conditions" => conditions::run_set(rest).await,
        "conditions" => conditions::run_show(rest).await,
        "options" => {
            crate::db::preflight()?;
            options::run(rest).await
        }
        "read" => {
            crate::db::preflight()?;
            read::run(rest).await
        }
        "save" => {
            crate::db::preflight()?;
            save::run(rest).await
        }
        "compare" => compare::run(rest).await,
        "book" => {
            crate::db::preflight()?;
            let plan_id = crate::plan_resolver::resolve_plan_id(rest).await?;
            book::run(rest, plan_id).await
        }
        other => Err(format!("unknown fit subcommand: {other}\n{USAGE}")),
    }
}

/// Reject unknown flags and anything but `positionals` bare words.
fn check_args(
    args: &[String],
    value_flags: &[&str],
    bool_flags: &[&str],
    positionals: usize,
) -> Result<(), String> {
    crate::plan_resolver::reject_unknown_flags(args, value_flags, bool_flags)?;
    let bare = crate::ota::common::positionals(args, value_flags);
    if bare.len() != positionals {
        return Err(format!(
            "expected {positionals} positional argument(s), got {}: {bare:?}\n{USAGE}",
            bare.len()
        ));
    }
    Ok(())
}

/// The value after `flag`; an error when the flag is there without one.
pub(crate) fn opt(args: &[String], flag: &str) -> Result<Option<String>, String> {
    let Some(i) = args.iter().position(|a| a == flag) else {
        return Ok(None);
    };
    match args.get(i + 1).map(|v| v.trim()) {
        Some(v) if !v.is_empty() && !v.starts_with("--") => Ok(Some(v.to_string())),
        _ => Err(format!("{flag} requires a value")),
    }
}

fn required(args: &[String], flag: &str) -> Result<String, String> {
    opt(args, flag)?.ok_or_else(|| format!("{flag} is required\n{USAGE}"))
}

fn has(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn positive(args: &[String], flag: &str) -> Result<Option<i64>, String> {
    match opt(args, flag)? {
        None => Ok(None),
        Some(raw) => match raw.parse::<i64>() {
            Ok(n) if n > 0 => Ok(Some(n)),
            _ => Err(format!("{flag} must be a whole number above 0 (got {raw})")),
        },
    }
}

/// `4`, `4,5` or `4-6`.
fn night_list(raw: &str) -> Result<Vec<i64>, String> {
    let bad = || format!("--nights must be like 4, 4,5 or 4-6 (got {raw})");
    let one = |s: &str| s.trim().parse::<i64>().ok().filter(|n| (1..=60).contains(n)).ok_or_else(bad);
    let mut out: Vec<i64> = match raw.split_once('-') {
        Some((a, b)) => (one(a)?..=one(b)?).collect(),
        None => raw.split(',').map(one).collect::<Result<_, _>>()?,
    };
    out.sort_unstable();
    out.dedup();
    if out.is_empty() {
        return Err(bad());
    }
    Ok(out)
}

fn date(value: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map_err(|_| format!("invalid date {value:?}; expected YYYY-MM-DD"))
}

/// `--start`/`--end` as a departure-date range.
fn departure_range(args: &[String]) -> Result<(NaiveDate, NaiveDate), String> {
    let start = date(&required(args, "--start")?)?;
    let end = date(&required(args, "--end")?)?;
    if end < start {
        return Err(format!("--end {end} is before --start {start}"));
    }
    Ok((start, end))
}

async fn require_destination(conn: &libsql::Connection, dest: &str) -> Result<(), String> {
    if crate::ota::common::table_exists(conn, "destination_config", "slug", dest).await? {
        return Ok(());
    }
    Err(format!(
        "destination '{dest}' is not registered in destination_config (add it with /new-destination)"
    ))
}

#[cfg(test)]
mod tests {
    use super::night_list;

    #[test]
    fn trip_lengths_as_a_number_a_list_or_a_range() {
        assert_eq!(night_list("4"), Ok(vec![4]));
        assert_eq!(night_list("5,4,5"), Ok(vec![4, 5]));
        assert_eq!(night_list("4-6"), Ok(vec![4, 5, 6]));
        for bad in ["0", "6-4", "four", "4,"] {
            assert!(night_list(bad).is_err(), "{bad}");
        }
    }
}
