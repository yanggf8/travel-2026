//! Keeps the booked hotel on the maps when its name changes. `snapshot-maps` looks the hotel up by
//! NAME, so a new spelling loses the pin. The old pin moves along only when both names are clearly
//! the same hotel; otherwise nothing is guessed and the caller is told.

use libsql::Connection;
use travel_db::repo::{geocodes, plan_text};

#[derive(Debug, PartialEq)]
pub enum Pin {
    /// Written from `--lat/--lon`.
    Given,
    /// The name already resolves.
    Known,
    /// Copied from this earlier name or activity.
    Carried(String),
    /// No pin and no safe source for one.
    Missing,
}

/// Letters and digits only, lower case, without the words a check-in stop adds.
fn core(name: &str) -> String {
    let mut s = name.to_lowercase();
    for word in ["check-in", "check in", "check-out", "check out", "入住", "退房"] {
        s = s.replace(word, "");
    }
    s.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// One name contains the other. A short shared piece (a brand or a city) is not enough.
fn same_hotel(a: &str, b: &str) -> bool {
    let (a, b) = (core(a), core(b));
    let short = a.chars().count().min(b.chars().count());
    // A CJK name says as much in 6 characters as a Latin one in 12.
    let latin = a.is_ascii() || b.is_ascii();
    short >= if latin { 12 } else { 6 } && (a.contains(&b) || b.contains(&a))
}

pub async fn settle(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    old_name: Option<&str>,
    name: &str,
    given: Option<(f64, f64)>,
) -> Result<Pin, String> {
    let context = crate::snapshot_maps::geocode_context(conn, destination).await?;
    let key = crate::set_place_geocode::cache_key(name, &context);
    let (lat, lon, pin) = if let Some((lat, lon)) = given {
        (lat, lon, Pin::Given)
    } else {
        if geocodes::coords(conn, &key).await?.is_some() {
            return Ok(Pin::Known);
        }
        match source(conn, plan_id, destination, old_name, name, &context).await? {
            Some((from, lat, lon)) => (lat, lon, Pin::Carried(from)),
            None => return Ok(Pin::Missing),
        }
    };
    geocodes::upsert_manual(conn, &key, name, lat, lon, &context, &chrono::Utc::now().to_rfc3339())
        .await?;
    Ok(pin)
}

async fn source(
    conn: &Connection,
    plan_id: &str,
    destination: &str,
    old_name: Option<&str>,
    name: &str,
    context: &str,
) -> Result<Option<(String, f64, f64)>, String> {
    if let Some(old) = old_name.filter(|o| same_hotel(o, name)) {
        let key = crate::set_place_geocode::cache_key(old, context);
        if let Some((lat, lon)) = geocodes::coords(conn, &key).await? {
            return Ok(Some((old.to_string(), lat, lon)));
        }
    }
    Ok(plan_text::pinned_activities(conn, plan_id, destination)
        .await?
        .into_iter()
        .find(|(title, _, _)| title.split('｜').any(|half| same_hotel(half, name))))
}

/// What to tell the user, `None` when there is nothing to say.
pub fn line(pin: &Pin, name: &str, destination: &str) -> Option<String> {
    match pin {
        Pin::Known => None,
        Pin::Given => Some("   Map pin: set from --lat/--lon; run snapshot-maps".to_string()),
        Pin::Carried(from) => Some(format!("   Map pin: kept from \"{from}\"; run snapshot-maps")),
        Pin::Missing => Some(format!(
            "⚠ no map pin for \"{name}\": it can drop off the maps. Look the coordinates up, then:\n   \
             travel set-place-geocode \"{name}\" --lat N --lon N --dest {destination}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::same_hotel;

    #[test]
    fn a_longer_spelling_is_the_same_hotel() {
        let full = "京王普拉利亞 烏丸五條 Keio Prelia Hotel Kyoto Karasuma Gojo";
        assert!(same_hotel("京王普拉利亞 烏丸五條", full));
        assert!(same_hotel("京王普拉利亞 烏丸五條 入住", full));
        assert!(same_hotel("Keio Prelia Hotel Kyoto check-in", full));
    }

    #[test]
    fn a_brand_a_city_or_another_branch_is_not() {
        let full = "京王普拉利亞 烏丸五條 Keio Prelia Hotel Kyoto Karasuma Gojo";
        for other in ["", "京都", "京王", "Keio Prelia", "京王普拉利亞 札幌", "蒙特利京都", "Kyoto"] {
            assert!(!same_hotel(other, full), "{other}");
        }
        assert!(!same_hotel("APA Hotel Kyoto Ekimae", "APA Hotel Kyoto Horikawa"));
    }
}
