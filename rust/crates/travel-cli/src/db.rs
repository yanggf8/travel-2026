use crate::leave::{HolidayCalendar, HolidayEntry, MakeupWorkday};
use libsql::params;
use std::{collections::HashMap, env, path::PathBuf};
use turso_util::{RegistryConfig, ResolveOpts, TokenEnvPolicy, TokenTier, resolve_token};

pub async fn load_holiday_calendar(
    country_or_market: &str,
    year: i32,
) -> Result<HolidayCalendar, String> {
    let country = normalize_country(country_or_market);
    let conn = connect_read().await?;
    let start = format!("{year}-01-01");
    let end = format!("{year}-12-31");
    let mut rows = conn
        .query(
            "SELECT date, name, is_holiday
             FROM holidays
             WHERE country = ?1 AND date >= ?2 AND date <= ?3
             ORDER BY date",
            params![country.clone(), start, end],
        )
        .await
        .map_err(|err| format!("failed to query holidays from Turso: {err}"))?;

    let mut holidays = HashMap::new();
    let mut makeup_workdays = HashMap::new();
    let mut count = 0usize;

    while let Some(row) = rows
        .next()
        .await
        .map_err(|err| format!("failed to read holiday row: {err}"))?
    {
        count += 1;
        let date: String = row.get(0).map_err(|err| format!("holiday date: {err}"))?;
        let name: String = row.get(1).unwrap_or_default();
        let flag: i64 = row.get(2).unwrap_or_default();
        let month_day = date
            .get(5..)
            .ok_or_else(|| format!("invalid holiday date from Turso: {date}"))?
            .to_string();
        if flag == 2 && !name.is_empty() {
            holidays.insert(
                month_day,
                HolidayEntry {
                    name,
                    name_en: String::new(),
                    kind: "national".to_string(),
                },
            );
        } else if flag == 1 {
            makeup_workdays.insert(
                month_day,
                MakeupWorkday {
                    name: if name.is_empty() {
                        "補班日".to_string()
                    } else {
                        name
                    },
                    name_en: "Makeup workday".to_string(),
                    for_holiday: String::new(),
                },
            );
        }
    }

    if count == 0 {
        return Err(format!(
            "Missing Turso data for holidays country={country} year={year}. Run the holiday fetch/seed path before using leave-aware commands."
        ));
    }

    Ok(HolidayCalendar {
        country,
        year,
        description: format!("Turso holidays for {country_or_market} {year}"),
        holidays,
        makeup_workdays,
    })
}

pub(crate) async fn connect_read() -> Result<libsql::Connection, String> {
    let credential = resolve_travel_token(TokenTier::Read)?;
    let db = libsql::Builder::new_remote(credential.url, credential.token)
        .build()
        .await
        .map_err(|err| format!("failed to connect to Turso: {err}"))?;
    db.connect()
        .map_err(|err| format!("failed to open Turso connection: {err}"))
}

/// Write-tier connection for db:exec / db:migrate / sync commands. Same
/// resolution path as read (env token → cache → mint) but with the
/// `TRAVEL_TURSO_WRITE_TOKEN` env / write cache. Failures bubble up with a
/// actionable message naming the write env var.
pub(crate) async fn connect_write() -> Result<libsql::Connection, String> {
    let credential = resolve_travel_token(TokenTier::Write)?;
    let db = libsql::Builder::new_remote(credential.url, credential.token)
        .build()
        .await
        .map_err(|err| format!("failed to connect to Turso: {err}"))?;
    db.connect()
        .map_err(|err| format!("failed to open Turso connection: {err}"))
}

/// The login needs a person: they open the link and paste the result into that terminal.
pub(crate) const LOGIN_HINT: &str =
    "log in again in your own terminal with `turso auth login --headless` (`turso auth login` opens a browser instead)";

/// A command that runs for minutes should not start on a token about to run out.
const PREFLIGHT_SECONDS: u64 = 60 * 60;

fn seconds_left(expires_at_unix: Option<u64>, now: u64) -> Option<u64> {
    expires_at_unix.map(|at| at.saturating_sub(now))
}

fn now_unix() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

/// Call first in every long command: fails before any work when the login is gone, and renews a
/// token that would run out on the way. A token from the environment has no known end; it is used
/// as it is.
pub(crate) fn preflight() -> Result<(), String> {
    for tier in [TokenTier::Read, TokenTier::Write] {
        let credential = resolve_travel_token(tier)?;
        let Some(left) = seconds_left(credential.expires_at_unix, now_unix()) else { continue };
        if left >= PREFLIGHT_SECONDS {
            continue;
        }
        let bin = turso_bin();
        if let Err(e) = turso_util::credentials::refresh(&travel_registry_config(), tier, None, Some(&bin)) {
            eprintln!(
                "⚠ the {} token runs out in {} minutes and cannot be renewed ({}); {LOGIN_HINT}",
                tier.as_str(),
                left / 60,
                e.message()
            );
        }
    }
    Ok(())
}

/// Hours left on a tier's token; `None` when it comes from the environment or never expires.
pub(crate) fn token_hours_left(tier: TokenTier) -> Result<Option<u64>, String> {
    let credential = resolve_travel_token(tier)?;
    Ok(seconds_left(credential.expires_at_unix, now_unix()).map(|s| s / 3600))
}

pub(crate) fn check_login() -> Result<(), String> {
    turso_util::credentials::check_login(&turso_bin()).map_err(|e| e.message().to_string())
}

fn normalize_country(country_or_market: &str) -> String {
    match country_or_market.to_ascii_lowercase().as_str() {
        "tw" => "taiwan".to_string(),
        "jp" => "japan".to_string(),
        other => other.to_string(),
    }
}

/// URL and write token for a child process that writes to the same database (gwebcdb-ota).
pub(crate) fn write_credential() -> Result<(String, String), String> {
    resolve_travel_token(TokenTier::Write).map(|c| (c.url, c.token))
}

fn resolve_travel_token(tier: TokenTier) -> Result<turso_util::CachedCredential, String> {
    let cfg = travel_registry_config();
    let opts = || ResolveOpts {
        mint_allowed: true,
        turso_bin: Some(turso_bin()),
        ..Default::default()
    };
    match resolve_token(&cfg, tier, opts()) {
        Ok(credential) => Ok(credential),
        Err(err) if err.message().contains("database URL is required") => {
            let mut mint_cfg = cfg.clone();
            mint_cfg.token_envs.read.clear();
            mint_cfg.token_envs.write.clear();
            mint_cfg.token_envs.secrets.clear();
            mint_cfg.token_envs.allow_generic_fallback = false;
            resolve_token(&mint_cfg, tier, opts()).map_err(|mint_err| {
                format!(
                    "{}; {LOGIN_HINT}, or set TRAVEL_TURSO_{}_TOKEN plus TRAVEL_TURSO_URL",
                    mint_err.formatted("travel"),
                    tier.as_str().to_ascii_uppercase()
                )
            })
        }
        Err(err) => Err(format!(
            "{}; {LOGIN_HINT}, or set TRAVEL_TURSO_{}_TOKEN plus TRAVEL_TURSO_URL",
            err.formatted("travel"),
            tier.as_str().to_ascii_uppercase()
        )),
    }
}

fn travel_registry_config() -> RegistryConfig {
    RegistryConfig {
        db_name: "travel-2026".to_string(),
        db_name_envs: vec!["TRAVEL_TURSO_DB".to_string()],
        db_url_envs: vec!["TRAVEL_TURSO_URL".to_string(), "TURSO_URL".to_string()],
        operator_env: "TRAVEL_TURSO_OPERATOR".to_string(),
        config_home_env: "TRAVEL_TURSO_CONFIG_HOME".to_string(),
        cache_namespace: "travel-2026".to_string(),
        token_envs: TokenEnvPolicy {
            read: vec!["TRAVEL_TURSO_READ_TOKEN".to_string()],
            write: vec!["TRAVEL_TURSO_WRITE_TOKEN".to_string()],
            secrets: vec!["TRAVEL_TURSO_SECRETS_TOKEN".to_string()],
            allow_generic_fallback: false,
        },
        supported_tiers: vec![TokenTier::Read, TokenTier::Write, TokenTier::Secrets],
    }
}

fn turso_bin() -> String {
    if let Ok(value) = env::var("TRAVEL_TURSO_BIN") {
        if !value.trim().is_empty() {
            return value;
        }
    }
    if let Ok(home) = env::var("HOME") {
        let candidate = PathBuf::from(home).join(".turso").join("turso");
        if candidate.exists() {
            return candidate.display().to_string();
        }
    }
    "turso".to_string()
}
