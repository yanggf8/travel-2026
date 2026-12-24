// `travel set-place-name "<place>" --zh "<中文>" --dest <slug>` (or `--clear`)
// — the Chinese display name of a route stop ("Karasuma-Oike" → 烏丸御池站) in
// `place_names_zh`. The dashboard's ZH page shows it in map legends and route
// lines; the stored label itself stays, because geocoding is keyed on it.
// Global reference data (like set-place-geocode) — NO audit triad.

use travel_db::repo::place_names;

const USAGE: &str = "Usage:\n  travel set-place-name \"<place>\" (--zh \"<name>\" | --clear) --dest <slug>\n  (Chinese display name of a route stop; <place> is the exact day_route_segments / map legend label)";

#[derive(Debug, PartialEq)]
struct Parsed {
    place: String,
    /// None = `--clear`.
    zh: Option<String>,
    dest: String,
}

pub async fn run(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let p = parse(args)?;
    let conn = crate::db::connect_write().await?;
    // Unknown destinations fail here instead of storing a name nothing reads.
    crate::snapshot_maps::geocode_context(&conn, &p.dest).await?;
    match &p.zh {
        Some(zh) => {
            place_names::upsert(&conn, &p.dest, &p.place, zh).await?;
            println!("✅ {} [{}] → {zh}", p.place, p.dest);
        }
        None => {
            let n = place_names::delete(&conn, &p.dest, &p.place).await?;
            println!("{} [{}]: {}", p.place, p.dest, if n == 0 { "nothing to clear" } else { "cleared" });
        }
    }
    Ok(())
}

fn parse(args: &[String]) -> Result<Parsed, String> {
    let (mut place, mut zh, mut dest, mut clear) = (None, None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |flag: &str| {
            it.next()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty() && !v.starts_with("--"))
                .ok_or_else(|| format!("missing value for {flag}.\n{USAGE}"))
        };
        match a.as_str() {
            "--zh" => zh = Some(value("--zh")?),
            "--dest" => dest = Some(value("--dest")?),
            "--clear" => clear = true,
            f if f.starts_with("--") => return Err(format!("unknown argument: {f}\n{USAGE}")),
            v if place.is_none() && !v.trim().is_empty() => place = Some(v.trim().to_string()),
            v => return Err(format!("unexpected argument {v:?} (quote the place)\n{USAGE}")),
        }
    }
    if zh.is_some() == clear {
        return Err(format!("pass exactly one of --zh or --clear.\n{USAGE}"));
    }
    Ok(Parsed {
        place: place.ok_or_else(|| format!("missing <place>.\n{USAGE}"))?,
        zh,
        dest: dest.ok_or_else(|| format!("missing --dest.\n{USAGE}"))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Parsed, String> {
        parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_a_name_or_a_clear_never_both() {
        let ok = p(&["Karasuma-Oike", "--zh", "烏丸御池站", "--dest", "kyoto_2026"]).unwrap();
        assert_eq!((ok.place.as_str(), ok.zh.as_deref()), ("Karasuma-Oike", Some("烏丸御池站")));
        assert_eq!(p(&["Uji", "--clear", "--dest", "kyoto_2026"]).unwrap().zh, None);
        for bad in [
            &["Uji", "--dest", "k"][..],
            &["Uji", "--zh", "x", "--clear", "--dest", "k"],
            &["Uji", "--zh", "x"],
            &["--zh", "x", "--dest", "k"],
            &["Uji", "--zh", "--dest", "k"],
            &["Uji", "Station", "--zh", "x", "--dest", "k"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    }
}
