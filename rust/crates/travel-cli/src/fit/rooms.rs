//! Does a room row meet the traveller's conditions? Reads only the words the agencies print
//! on a room (bed, smoking, meals); what a row does not state is reported, never assumed.

use super::conditions::Conditions;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fit {
    /// The row states every condition.
    Yes,
    /// Nothing contradicts them, but these are not stated.
    Unstated(Vec<&'static str>),
    No,
}

static ZH_BED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+)\s*張([^|\d]*?床)").expect("bed regex"));
static EN_BED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+)\s+([A-Z -]*?)\s*BEDS?\b").expect("bed regex"));

/// `one-king`, `one-large` (any other large bed), `two-single` or `other` for each bed setup the row names.
fn beds(upper: &str) -> BTreeSet<&'static str> {
    let mut found: BTreeSet<&'static str> = ZH_BED
        .captures_iter(upper)
        .chain(EN_BED.captures_iter(upper))
        .filter_map(|c| bed_kind(&c[2]).map(|kind| (c[1].to_string(), kind)))
        .map(|(count, kind)| match (count.as_str(), kind) {
            ("1", "king") => "one-king",
            ("1", "large") => "one-large",
            ("2", "single") => "two-single",
            _ => "other",
        })
        .collect();
    if found.is_empty() {
        // Room names without a bed count: "DOUBLE STANDARD", "TWIN COMFORT", "標準雙床房".
        for word in upper.split(|c: char| c.is_ascii_punctuation() || c.is_whitespace()) {
            match word {
                "KING" => found.insert("one-king"),
                "DOUBLE" | "QUEEN" => found.insert("one-large"),
                "TWIN" => found.insert("two-single"),
                "SEMIDOUBLE" | "SEMI" | "SINGLE" | "TRIPLE" | "QUADRUPLE" => found.insert("other"),
                w if w.contains("雙床") => found.insert("two-single"),
                w if w.contains("特大") => found.insert("one-king"),
                w if w.contains("大床") => found.insert("one-large"),
                _ => false,
            };
        }
        // "DOUBLE KING SIZE BED" is one king bed.
        if upper.contains("SEMI") || found.contains("one-king") {
            found.remove("one-large");
        }
    }
    found
}

fn bed_kind(name: &str) -> Option<&'static str> {
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    if has(&["SEMI", "小型雙人", "小雙人"]) {
        Some("small double")
    } else if has(&["單人", "SINGLE", "TWIN"]) {
        Some("single")
    } else if has(&["特大", "KING"]) {
        Some("king")
    } else if has(&["雙人", "大床", "DOUBLE", "QUEEN"]) {
        Some("large")
    } else {
        None
    }
}

fn smoking(upper: &str) -> Option<&'static str> {
    let has = |words: &[&str]| words.iter().any(|w| upper.contains(w));
    if has(&["非吸煙", "非吸菸", "禁煙", "禁菸", "NONSMOKING", "NON SMOKING", "NON-SMOKING"]) {
        Some("non-smoking")
    } else if has(&["吸煙", "吸菸", "SMOKING"]) {
        Some("smoking")
    } else {
        None
    }
}

fn breakfast(upper: &str) -> Option<&'static str> {
    if upper.contains("不含餐") || upper.contains("不含早餐") || upper.contains("無早餐") {
        Some("none")
    } else if upper.contains("含早餐") || upper.contains("自助早餐") || upper.contains("客早餐") {
        Some("included")
    } else {
        None
    }
}

pub fn judge(want: &Conditions, row: &str) -> Fit {
    let upper = row.to_uppercase();
    let beds = beds(&upper);
    // A king bed is a large bed too.
    let fits = |b: &str| b == want.bed || (want.bed == "one-large" && b == "one-king");
    let bed = match beds.iter().filter(|b| fits(b)).count() {
        0 => beds.first().copied(),
        n if n == beds.len() => Some(want.bed.as_str()),
        // "one double or two singles" is not a promise of either.
        _ => None,
    };
    let mut unstated = Vec::new();
    for (name, wanted, found) in [
        ("bed", &want.bed, bed),
        ("smoking", &want.smoking, smoking(&upper)),
        ("breakfast", &want.breakfast, breakfast(&upper)),
    ] {
        match found {
            _ if wanted == "any" => {}
            Some(f) if f == wanted => {}
            Some(_) => return Fit::No,
            None => unstated.push(name),
        }
    }
    if unstated.is_empty() { Fit::Yes } else { Fit::Unstated(unstated) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(bed: &str, smoking: &str, breakfast: &str) -> Conditions {
        Conditions {
            adults: 2,
            bed: bed.to_string(),
            smoking: smoking.to_string(),
            breakfast: breakfast.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn real_room_rows_against_one_large_bed_non_smoking_no_breakfast() {
        let c = want("one-large", "non-smoking", "none");
        for (row, fit) in [
            // Settour, StarTravel (read 2026-12-28)
            ("雙人房 (Smart) | 1 張標準雙人床 | 非吸煙客房 | 免費無線網路 | 不含餐食", Fit::Yes),
            ("雙人房, 1 張特大雙人床 | 1 張特大雙人床 | 非吸煙客房 | 不含餐食", Fit::Yes),
            ("1 Double Bed, Nonsmoking | 不含早餐", Fit::Yes),
            ("1 Queen Bed, Nonsmoking | 不含早餐", Fit::Yes),
            ("DOUBLE NON SMOKING | 不含早餐", Fit::Yes),
            ("DOUBLE STANDARD | 不含早餐", Fit::Unstated(vec!["smoking"])),
            ("SUITE COMFORT | 不含早餐", Fit::Unstated(vec!["bed", "smoking"])),
            ("雙人房 (Smart) | 1 張標準雙人床 | 非吸煙客房 | 包含早餐", Fit::No),
            ("1 Double Bed, Nonsmoking | 含早餐", Fit::No),
            ("DOUBLE STANDARD | 自助早餐", Fit::No),
            ("標準雙床房 | 2 張單人床 | 非吸煙客房 | 不含餐食", Fit::No),
            ("2 Single Beds, Nonsmoking | 不含早餐", Fit::No),
            ("3 Single Beds, Nonsmoking | 不含早餐", Fit::No),
            ("Room SEMIDOUBLE NON SMOKING | 不含早餐", Fit::No),
            ("SEMI DOUBLE NON SMOKING | 不含早餐", Fit::No),
            ("TWIN WITH SHARED BATHROOM | 不含早餐", Fit::No),
            ("1 張標準雙人床 | 吸煙客房 | 不含餐食", Fit::No),
            ("2 張標準雙人床 | 非吸煙客房 | 不含餐食", Fit::No),
            (
                "1 張標準雙人床或 2 張單人床 | 非吸煙客房 | 不含餐食",
                Fit::Unstated(vec!["bed"]),
            ),
        ] {
            assert_eq!(judge(&c, row), fit, "{row}");
        }
    }

    #[test]
    fn a_king_bed_can_be_asked_for_and_still_counts_as_one_large_bed() {
        let king = want("one-king", "non-smoking", "none");
        for (row, fit) in [
            ("雙人房, 1 張特大雙人床 | 1 張特大雙人床 | 非吸煙客房 | 不含餐食", Fit::Yes),
            ("雙人房 (Smart) | 1 張標準雙人床 | 非吸煙客房 | 不含餐食", Fit::No),
            ("DOUBLE KING SIZE BED | 不含早餐", Fit::Unstated(vec!["smoking"])),
            ("DOUBLE NON SMOKING | 不含早餐", Fit::No),
            ("1 King Bed, Nonsmoking | 不含早餐", Fit::Yes),
            // Lion (read 2026-12-29)
            ("雙人房, 1 張特大雙人床 | 需求1 張特大雙人床 禁菸房 | 專案說明(2027/01/22前免費取消) | 無早餐", Fit::Yes),
            ("客房(加寬特大床) | 需求1張特大床 | 專案說明 (不可取消及更改) | 無早餐", Fit::Unstated(vec!["smoking"])),
            ("雙人房, 1 張特大雙人床 | 需求1 張特大雙人床 禁菸房 | 2客早餐", Fit::No),
            ("Smart雙人房 - 禁菸 | 需求1張雙人床 禁菸房 | 無早餐", Fit::No),
            ("舒適雙床房－禁菸 | 需求2張小型雙人床 禁菸房 | 無早餐", Fit::No),
        ] {
            assert_eq!(judge(&king, row), fit, "{row}");
        }
        let large = want("one-large", "any", "any");
        assert_eq!(judge(&large, "DOUBLE KING SIZE BED"), Fit::Yes);
        assert_eq!(judge(&large, "客房(加寬特大床) | 需求1張特大床"), Fit::Yes);
        assert_eq!(judge(&large, "1 張雙人床或 1 張特大雙人床"), Fit::Yes);
        let either = "1 張雙人床或 1 張特大雙人床 | 禁菸房 | 無早餐";
        assert_eq!(judge(&king, either), Fit::Unstated(vec!["bed"]));
    }

    #[test]
    fn other_conditions() {
        let twin = want("two-single", "any", "included");
        assert_eq!(judge(&twin, "2 張單人床 | 吸煙客房 | 包含早餐"), Fit::Yes);
        assert_eq!(judge(&twin, "1 King Bed | 含早餐"), Fit::No);
        assert_eq!(judge(&want("any", "any", "any"), "SUITE"), Fit::Yes);
    }
}
