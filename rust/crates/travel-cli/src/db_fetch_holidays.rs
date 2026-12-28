//! `db fetch holidays` — official public-holiday calendars, Taiwan and Japan.
//!
//! Fetches the official Taiwan public-holiday calendar (中華民國政府行政機關辦公
//! 日曆表) published by DGPA (行政院人事行政總處) as CSV, and upserts it into the
//! Turso `holidays` table. The CSV URL is supplied as the first arg (same as the
//! TS script) — get it from https://data.gov.tw/dataset/14718. ANY year's DGPA
//! CSV works; the 西元日期 (Gregorian date) column drives the inserted year.
//!
//! CSV format:
//!   西元日期,星期,是否放假,備註
//!   20260619,五,2,端午節
//!
//! 是否放假: 0 = workday, 1 = makeup workday (補班日), 2 = holiday/weekend off.
//!
//! Japan: the Cabinet Office list (https://www8.cao.go.jp/chosei/shukujitsu/gaiyou.html),
//! Shift_JIS, holidays only, every year since 1955:
//!   国民の祝日・休日月日,国民の祝日・休日名称
//!   2027/2/11,建国記念の日
//! The header tells the two files apart. Only years from the current one on are kept.
//!
//! Repo policy: live fetch only — NO fabricated/hardcoded holiday data. If the
//! source is unreachable the command fails loud (it never falls back).

use libsql::params;
use std::process::Command;

const COUNTRY: &str = "taiwan";
const SOURCE_LABEL: &str = "DGPA 行政院人事行政總處 中華民國政府行政機關辦公日曆表";

const JAPAN: &str = "japan";
const JAPAN_LABEL: &str = "内閣府 国民の祝日・休日";
const JAPAN_HEADER: &str = "国民の祝日・休日月日";

/// Japan's list: a holiday name per date, from `from_year` on.
fn parse_japan(text: &str, from_year: i32) -> Result<Vec<CsvRow>, String> {
    use chrono::{Datelike, NaiveDate};
    let mut rows = Vec::new();
    for line in text.lines().skip(1).map(str::trim).filter(|l| !l.is_empty()) {
        let bad = || format!("unexpected line in the Japan holiday file: {line}");
        let (date, name) = line.split_once(',').ok_or_else(bad)?;
        let date = NaiveDate::parse_from_str(date.trim(), "%Y/%m/%d").map_err(|_| bad())?;
        if name.trim().is_empty() {
            return Err(bad());
        }
        if date.year() >= from_year {
            rows.push(CsvRow {
                date: date.to_string(),
                day_of_week: ["月", "火", "水", "木", "金", "土", "日"][date.weekday().num_days_from_monday() as usize]
                    .to_string(),
                is_holiday: 2,
                name: Some(name.trim().to_string()),
            });
        }
    }
    Ok(rows)
}

/// UTF-8 as it is; anything else is read as Japanese Shift_JIS through `iconv`.
fn decode(bytes: Vec<u8>) -> Result<String, String> {
    use std::io::Write;
    let bytes = match String::from_utf8(bytes) {
        Ok(text) => return Ok(text),
        Err(e) => e.into_bytes(),
    };
    let mut child = Command::new("iconv")
        .args(["-f", "CP932", "-t", "UTF-8"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("iconv is needed to read the Shift_JIS file: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("iconv has no stdin")?;
    let writer = std::thread::spawn(move || stdin.write_all(&bytes));
    let out = child.wait_with_output().map_err(|e| format!("iconv failed: {e}"))?;
    let written = writer.join().map_err(|_| "iconv writer failed".to_string())?;
    if !out.status.success() || written.is_err() {
        return Err("the file is neither UTF-8 nor Shift_JIS".to_string());
    }
    String::from_utf8(out.stdout).map_err(|e| format!("iconv output: {e}"))
}

/// Replace the stored years with the file's: a holiday that moved must not stay behind.
async fn store_japan(url: &str, rows: &[CsvRow]) -> Result<(), String> {
    use crate::cascade::common::{begin_immediate, finish_tx};
    let conn = crate::db::connect_write().await?;
    let fetched_at = chrono::Utc::now().to_rfc3339();
    let (first, last) = (&rows[0].date[..4], &rows[rows.len() - 1].date[..4]);
    begin_immediate(&conn, "db fetch holidays").await?;
    let outcome = async {
        conn.execute(
            "DELETE FROM holidays WHERE country = ?1 AND date >= ?2 AND date <= ?3",
            params![JAPAN, format!("{first}-01-01"), format!("{last}-12-31")],
        )
        .await
        .map_err(|e| format!("holidays DELETE failed: {e}"))?;
        for r in rows {
            conn.execute(
                "INSERT INTO holidays \
                    (country, year, date, name, day_of_week, is_holiday, \
                     source_url, source_label, fetched_at, confidence) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'authoritative')",
                params![
                    JAPAN,
                    r.date[..4].parse::<i64>().map_err(|e| e.to_string())?,
                    r.date.clone(),
                    r.name.clone(),
                    r.day_of_week.clone(),
                    r.is_holiday,
                    url.to_string(),
                    JAPAN_LABEL,
                    fetched_at.clone()
                ],
            )
            .await
            .map_err(|e| format!("holidays INSERT failed for {}: {e}", r.date))?;
        }
        crate::catalog_audit::record_catalog_run(
            &conn,
            "db fetch holidays",
            &format!("{JAPAN} {first}..{last}: {} holidays", rows.len()),
        )
        .await
        .map(|_| ())
    }
    .await;
    finish_tx(&conn, "db fetch holidays", outcome).await?;
    println!("Stored {} Japanese public holidays, {first}..{last}:", rows.len());
    for r in rows {
        println!("  {} ({}) {}", r.date, r.day_of_week, r.name.as_deref().unwrap_or(""));
    }
    Ok(())
}

struct CsvRow {
    date: String,         // YYYY-MM-DD
    day_of_week: String,  // 一/二/三/四/五/六/日
    is_holiday: i64,      // 0 / 1 / 2
    name: Option<String>, // 備註 (holiday name); empty → None
}

fn parse_csv(text: &str) -> Result<Vec<CsvRow>, String> {
    // Strip UTF-8 BOM if present.
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return Ok(Vec::new());
    }
    let header = lines[0];
    if !header.contains("西元日期") {
        return Err(format!(
            "Unexpected CSV header (expected '西元日期,星期,是否放假,備註'): {header}"
        ));
    }
    let mut rows = Vec::new();
    for line in &lines[1..] {
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() < 3 {
            continue;
        }
        let raw_date = cols[0].trim();
        if raw_date.len() != 8 || !raw_date.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let date = format!("{}-{}-{}", &raw_date[0..4], &raw_date[4..6], &raw_date[6..8]);
        let day_of_week = cols[1].trim().to_string();
        let is_holiday = match cols[2].trim().parse::<i64>() {
            Ok(n) => n,
            Err(_) => continue,
        };
        let name_raw = cols.get(3).map(|s| s.trim()).unwrap_or("");
        let name = if name_raw.is_empty() {
            None
        } else {
            Some(name_raw.to_string())
        };
        rows.push(CsvRow {
            date,
            day_of_week,
            is_holiday,
            name,
        });
    }
    Ok(rows)
}

pub async fn run(args: &[String]) -> Result<(), String> {
    let url = args.first().ok_or_else(|| {
        "Usage: db fetch holidays <csv-url>\n  \
         Taiwan: get the URL from https://data.gov.tw/dataset/14718\n  \
         Japan: https://www8.cao.go.jp/chosei/shukujitsu/syukujitsu.csv"
            .to_string()
    })?;

    println!("Fetching: {url}");
    // Live fetch via curl (matches weather.rs — deliberate for WSL2 DNS).
    let output = Command::new("curl")
        .arg("-sfL")
        .arg(url)
        .output()
        .map_err(|e| format!("holiday CSV request failed: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "holiday CSV request failed: curl exit {:?}",
            output.status.code()
        ));
    }
    let text = decode(output.stdout)?;
    println!("Got {} bytes", text.len());
    if text.trim_start_matches('\u{FEFF}').starts_with(JAPAN_HEADER) {
        let year = chrono::Datelike::year(&chrono::Local::now());
        let rows = parse_japan(&text, year)?;
        if rows.is_empty() {
            return Err(format!("the file has no holidays from {year} on"));
        }
        return store_japan(url, &rows).await;
    }

    let rows = parse_csv(&text)?;
    if rows.is_empty() {
        return Err("No rows parsed from CSV — check format.".to_string());
    }
    let first_year = &rows[0].date[0..4];
    let last_year = &rows[rows.len() - 1].date[0..4];
    println!(
        "Parsed {} day rows, covering {}..{}",
        rows.len(),
        first_year,
        last_year
    );

    let holiday_count = rows
        .iter()
        .filter(|r| r.is_holiday == 2 && r.name.is_some())
        .count();
    let weekend_count = rows
        .iter()
        .filter(|r| r.is_holiday == 2 && r.name.is_none())
        .count();
    let makeup_count = rows.iter().filter(|r| r.is_holiday == 1).count();
    let workday_count = rows.iter().filter(|r| r.is_holiday == 0).count();
    println!("  {holiday_count} named holidays");
    println!("  {weekend_count} weekend days off");
    println!("  {makeup_count} makeup workdays (補班)");
    println!("  {workday_count} regular workdays");

    let fetched_at = chrono::Utc::now().to_rfc3339();
    let conn = crate::db::connect_write().await?;

    println!("\nWriting {} rows to Turso...", rows.len());
    let total = rows.len();
    for (i, r) in rows.iter().enumerate() {
        let year: i64 = r.date[0..4].parse().unwrap_or(0);
        conn.execute(
            "INSERT OR REPLACE INTO holidays \
                (country, year, date, name, day_of_week, is_holiday, \
                 source_url, source_label, fetched_at, confidence) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                COUNTRY,
                year,
                r.date.clone(),
                r.name.clone(),
                r.day_of_week.clone(),
                r.is_holiday,
                url.clone(),
                SOURCE_LABEL,
                fetched_at.clone(),
                "authoritative",
            ],
        )
        .await
        .map_err(|e| format!("holidays INSERT failed for {}: {e}", r.date))?;

        if (i + 1) % 200 == 0 || i + 1 == total {
            println!("  {}/{}...", i + 1, total);
        }
    }
    println!("\u{2705} {total} holidays/days written.");

    println!("\nNamed holidays imported:");
    for r in rows.iter().filter(|r| r.is_holiday == 2 && r.name.is_some()) {
        println!(
            "  {} ({}) — {}",
            r.date,
            r.day_of_week,
            r.name.as_deref().unwrap_or("")
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn japan_list_keeps_named_holidays_from_a_year_on() {
        let text = "国民の祝日・休日月日,国民の祝日・休日名称\r\n1955/1/1,元日\r\n2027/2/11,建国記念の日\r\n2027/3/22,休日\r\n";
        let rows = parse_japan(text, 2026).unwrap();
        let got: Vec<_> = rows.iter().map(|r| (r.date.as_str(), r.day_of_week.as_str(), r.name.as_deref())).collect();
        assert_eq!(got, [("2027-02-11", "木", Some("建国記念の日")), ("2027-03-22", "月", Some("休日"))]);
        assert!(parse_japan("h\n2027/2/30,x\n", 2026).is_err());
        assert!(parse_japan("h\nnot a date\n", 2026).is_err());
    }

    #[test]
    fn shift_jis_bytes_are_decoded() {
        // 元日 in Shift_JIS.
        assert_eq!(decode(vec![0x8c, 0xb3, 0x93, 0xfa]).unwrap(), "元日");
        assert_eq!(decode("元日".as_bytes().to_vec()).unwrap(), "元日");
    }
}
