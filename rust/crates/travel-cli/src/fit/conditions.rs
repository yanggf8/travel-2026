//! `travel fit set-conditions` / `travel fit conditions` — what the traveller always wants
//! (party size, bed, smoking, breakfast), stored in `global_config` and applied to every
//! FIT search unless a flag overrides it for one run.

use super::{check_args, opt};
use crate::cascade::common::{begin_immediate, finish_tx, now_db_datetime};
use crate::catalog_audit::record_catalog_run;
use crate::db;
use libsql::Connection;
use travel_db::repo::global_config;

pub struct Condition {
    flag: &'static str,
    key: &'static str,
    /// Accepted values; empty = a whole number above 0.
    values: &'static [&'static str],
}

pub const ADULTS: &Condition = &Condition { flag: "--pax", key: "fit_adults", values: &[] };
pub const BED: &Condition =
    &Condition { flag: "--bed", key: "fit_bed", values: &["one-large", "one-king", "two-single", "any"] };
pub const SMOKING: &Condition =
    &Condition { flag: "--smoking", key: "fit_smoking", values: &["non-smoking", "any"] };
pub const BREAKFAST: &Condition =
    &Condition { flag: "--breakfast", key: "fit_breakfast", values: &["none", "included", "any"] };
pub const ALL: &[&Condition] = &[ADULTS, BED, SMOKING, BREAKFAST];

impl Condition {
    fn check(&self, value: &str) -> Result<(), String> {
        let ok = if self.values.is_empty() {
            value.parse::<i64>().is_ok_and(|n| n > 0)
        } else {
            self.values.contains(&value)
        };
        if ok {
            return Ok(());
        }
        let want = if self.values.is_empty() {
            "a whole number above 0".to_string()
        } else {
            self.values.join(", ")
        };
        Err(format!("{} must be {want} (got {value})", self.flag))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conditions {
    pub adults: i64,
    /// '' = not set.
    pub bed: String,
    pub smoking: String,
    pub breakfast: String,
    /// Flags given for this run only.
    pub overridden: Vec<&'static str>,
}

impl Conditions {
    /// The stored conditions with this run's flags on top. `needed` ones must have a value.
    pub async fn load(
        conn: &Connection,
        args: &[String],
        needed: &[&Condition],
    ) -> Result<Self, String> {
        let mut out = Conditions::default();
        let mut missing = Vec::new();
        for c in ALL {
            let value = match opt(args, c.flag)? {
                Some(v) => {
                    out.overridden.push(c.flag);
                    v
                }
                None => global_config::get(conn, c.key).await?.unwrap_or_default(),
            };
            if value.is_empty() {
                if needed.iter().any(|n| n.key == c.key) {
                    missing.push(c.flag);
                }
                continue;
            }
            c.check(&value)?;
            match c.key {
                "fit_adults" => out.adults = value.parse().map_err(|_| "bad fit_adults")?,
                "fit_bed" => out.bed = value,
                "fit_smoking" => out.smoking = value,
                _ => out.breakfast = value,
            }
        }
        if missing.is_empty() {
            return Ok(out);
        }
        let list = missing.join(", ");
        Err(format!(
            "no standing condition stored for {list}; store it with `travel fit set-conditions` \
             or give the flag for this run"
        ))
    }

    pub fn describe(&self) -> String {
        let word = |value: &str, what: &str| match value {
            "" => format!("{what} not set"),
            "any" => format!("any {what}"),
            "one-large" => "one large bed".to_string(),
            "one-king" => "one king bed".to_string(),
            "two-single" => "two single beds".to_string(),
            "none" => "no breakfast".to_string(),
            "included" => "breakfast included".to_string(),
            other => other.to_string(),
        };
        let adults = match self.adults {
            0 => "party size not set".to_string(),
            1 => "1 adult".to_string(),
            n => format!("{n} adults"),
        };
        let mut out = [
            adults,
            word(&self.bed, "bed"),
            word(&self.smoking, "smoking rule"),
            word(&self.breakfast, "breakfast"),
        ]
        .join(", ");
        if !self.overridden.is_empty() {
            out.push_str(&format!(" [this run only: {}]", self.overridden.join(" ")));
        }
        out
    }
}

pub async fn run_set(args: &[String]) -> Result<(), String> {
    let flags: Vec<&str> = ALL.iter().map(|c| c.flag).collect();
    check_args(args, &flags, &[], 0)?;
    let mut given = Vec::new();
    for c in ALL {
        if let Some(v) = opt(args, c.flag)? {
            c.check(&v)?;
            given.push((*c, v));
        }
    }
    if given.is_empty() {
        return Err(format!("fit set-conditions needs at least one of {}", flags.join(", ")));
    }
    let conn = db::connect_write().await?;
    store(&conn, &given).await?;
    println!("Standing conditions: {}", Conditions::load(&conn, &[], &[]).await?.describe());
    Ok(())
}

async fn store(conn: &Connection, given: &[(&Condition, String)]) -> Result<(), String> {
    begin_immediate(conn, "fit set-conditions").await?;
    let outcome = async {
        for (c, v) in given {
            global_config::set(conn, c.key, v, &now_db_datetime()).await?;
        }
        let summary: Vec<String> = given.iter().map(|(c, v)| format!("{}={v}", c.key)).collect();
        record_catalog_run(conn, "fit set-conditions", &summary.join(" ")).await.map(|_| ())
    }
    .await;
    finish_tx(conn, "fit set-conditions", outcome).await
}

pub async fn run_show(args: &[String]) -> Result<(), String> {
    check_args(args, &[], &[], 0)?;
    let conn = db::connect_read().await?;
    println!("Standing conditions: {}", Conditions::load(&conn, &[], &[]).await?.describe());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn memory() -> Connection {
        let db = libsql::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute_batch(
            "CREATE TABLE global_config (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT); \
             CREATE TABLE catalog_runs (run_id TEXT, command_type TEXT, command_summary TEXT, status TEXT, changed_at TEXT);",
        )
        .await
        .unwrap();
        conn
    }

    #[tokio::test]
    async fn stored_conditions_apply_and_a_flag_overrides_them_for_one_run() {
        let conn = memory().await;
        let err = Conditions::load(&conn, &[], ALL).await.unwrap_err();
        assert!(err.contains("--pax, --bed, --smoking, --breakfast"), "{err}");

        let given = [(ADULTS, "2"), (BED, "one-large"), (SMOKING, "non-smoking"), (BREAKFAST, "none")]
            .map(|(c, v)| (c, v.to_string()));
        store(&conn, &given).await.unwrap();
        store(&conn, &[(BREAKFAST, "included".to_string())]).await.unwrap();
        let stored = Conditions::load(&conn, &[], ALL).await.unwrap();
        assert_eq!(stored.describe(), "2 adults, one large bed, non-smoking, breakfast included");

        let args = ["--pax", "3", "--bed", "any"].map(String::from);
        let once = Conditions::load(&conn, &args, ALL).await.unwrap();
        assert_eq!((once.adults, once.bed.as_str()), (3, "any"));
        assert!(once.describe().ends_with("[this run only: --pax --bed]"), "{}", once.describe());
        assert_eq!(Conditions::load(&conn, &[], ALL).await.unwrap(), stored);

        let mut rows = conn.query("SELECT count(*) FROM catalog_runs", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 2);
    }

    #[test]
    fn unknown_values_are_refused() {
        assert!(BED.check("double").unwrap_err().contains("one-large"));
        assert!(ADULTS.check("0").is_err() && ADULTS.check("2").is_ok());
    }
}
