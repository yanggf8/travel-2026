//! Plan text that still names a place after it was replaced or removed. A sight is written in many
//! spots (title, day theme, routes, meals, the plan's own name) and the command that changes one of
//! them leaves the rest. Only listed: whether a mention is wrong is for the reader to say.

use libsql::Connection;
use std::collections::BTreeSet;
use travel_db::repo::plan_text::{self, PlanText};

const MAX_LINES: usize = 20;
/// Words that name a kind of stop, not a place.
const GENERIC: &[&str] = &[
    "station", "hotel", "lunch", "dinner", "breakfast", "check", "arrive", "arrival", "depart",
    "departure", "temple", "shrine", "museum", "street", "market", "airport", "train", "subway",
    "return", "visit", "walk", "backup", "coffee", "garden", "castle", "valley", "resort", "north",
    "south", "about", "their", "there", "where", "which", "floor",
];

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '々')
}

/// Longest runs of three or more CJK characters that both texts contain.
fn shared_cjk(old: &str, text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for run in old.split(|c| !is_cjk(c)) {
        let chars: Vec<char> = run.chars().collect();
        let mut start = 0;
        while start + 3 <= chars.len() {
            let longest = (start + 3..=chars.len())
                .rev()
                .map(|end| (end, chars[start..end].iter().collect::<String>()))
                .find(|(_, piece)| text.contains(piece.as_str()));
            match longest {
                Some((end, piece)) => {
                    found.insert(piece);
                    start = end;
                }
                None => start += 1,
            }
        }
    }
    found
}

fn latin_words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| w.len() >= 5)
        .map(str::to_lowercase)
        .filter(|w| !GENERIC.contains(&w.as_str()))
        .collect()
}

/// Words of the old name still in `text`, leaving out those the new name keeps or the trip's own
/// destination has.
fn mentions(old: &str, new: &str, destination: &str, text: &str) -> Vec<String> {
    let kept: BTreeSet<String> = latin_words(new).into_iter().chain(latin_words(destination)).collect();
    let words = latin_words(text);
    shared_cjk(old, text)
        .into_iter()
        .filter(|piece| !new.contains(piece.as_str()))
        .chain(latin_words(old).into_iter().filter(|w| words.contains(w) && !kept.contains(w)))
        .collect()
}

fn lines(texts: &[PlanText], find: impl Fn(&str) -> Vec<String>) -> Vec<String> {
    texts
        .iter()
        .filter_map(|t| {
            let words = find(&t.text);
            (!words.is_empty()).then(|| format!("  - {}: {}", t.place, words.join(", ")))
        })
        .collect()
}

/// Print where the old title's words remain; silent when nowhere. `new` is empty after a removal.
/// The change itself is already saved, so a failed look-up is a warning.
pub async fn report(conn: &Connection, plan_id: &str, destination: &str, old: &str, new: &str) {
    let texts = match plan_text::list(conn, plan_id, destination).await {
        Ok(texts) => texts,
        Err(e) => return eprintln!("⚠ could not look for leftover mentions: {e}"),
    };
    let found = lines(&texts, |text| mentions(old, new, destination, text));
    if found.is_empty() {
        return;
    }
    println!("⚠ still mentioned elsewhere in the plan (not changed; check each):");
    found.iter().take(MAX_LINES).for_each(|l| println!("{l}"));
    if found.len() > MAX_LINES {
        println!("  … and {} more; travel find-text \"<word>\" --plan-id {plan_id}", found.len() - MAX_LINES);
    }
}

pub const USAGE: &str = "travel find-text \"<word>\"... [--dest <slug>] [--plan-id <id> | --travel-date ...]\n  (list every place in the plan's text that contains one of the words; read-only)";

pub async fn run(args: &[String], plan_id: String) -> Result<(), String> {
    const VALUE_FLAGS: &[&str] =
        &["--dest", "--plan-id", "--plan-path", "--travel-date", "--travel-start", "--travel-end"];
    crate::plan_resolver::reject_unknown_flags(args, VALUE_FLAGS, &[])?;
    let words = crate::ota::common::positionals(args, VALUE_FLAGS);
    if words.is_empty() || words.iter().any(|w| w.trim().is_empty()) {
        return Err(format!("Usage:\n  {USAGE}"));
    }
    let conn = crate::db::connect_read().await?;
    let dest = crate::fit::opt(args, "--dest")?;
    let dest =
        crate::cascade::common::resolve_active_destination(&conn, &plan_id, dest.as_deref()).await?;
    let texts = plan_text::list(&conn, &plan_id, &dest).await?;
    let found = lines(&texts, |text| {
        let text = text.to_lowercase();
        words.iter().filter(|w| text.contains(&w.to_lowercase())).map(|w| w.to_string()).collect()
    });
    println!("{} of {} texts in {plan_id} / {dest}", found.len(), texts.len());
    found.iter().for_each(|l| println!("{l}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::mentions;

    fn found(old: &str, new: &str, text: &str) -> Vec<String> {
        mentions(old, new, "kyoto_2026", text)
    }

    #[test]
    fn the_old_sight_is_found_in_other_wording() {
        let (old, new) = ("琵琶湖谷纜車｜Biwako Valley ropeway", "大原三千院｜Ohara Sanzen-in");
        assert_eq!(found(old, new, "2027 京都＋琵琶湖 六天"), ["琵琶湖"]);
        assert_eq!(found(old, new, "JR to Biwako, then bus"), ["biwako"]);
        assert_eq!(found(old, new, "大原三千院看雪"), Vec::<String>::new());
    }

    #[test]
    fn shared_generic_and_destination_words_are_not_leftovers() {
        assert!(found("Kyoto Station lunch", "", "Dinner near Kyoto Station").is_empty());
        assert!(found("三千院 賞雪", "三千院 午後", "三千院公車").is_empty());
        assert!(found("午餐", "", "午餐").is_empty());
        assert_eq!(found("三千院 賞雪", "", "三千院公車"), ["三千院"]);
    }
}
