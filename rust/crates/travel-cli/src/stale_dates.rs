//! Text that names a date or weekday its day no longer has — left behind when two days exchange
//! their content. A shop's closing days ("週三休") stay true and are not reported.

use chrono::{Datelike, NaiveDate};

const WEEKDAYS: [char; 7] = ['一', '二', '三', '四', '五', '六', '日'];
/// The words around a weekday that make it "this day" rather than a shop's weekly rule.
const THIS_DAY: &[&str] = &["本日", "今天", "當天", "這天"];
const HAPPENS: &[&str] = &["有開", "人多", "人少", "沒開"];

/// `週X` / `星期X` said of the day itself, when X is not `date`'s weekday.
fn weekdays(text: &str, date: NaiveDate) -> Vec<String> {
    let today = WEEKDAYS[date.weekday().num_days_from_monday() as usize];
    let mut out = Vec::new();
    for word in ["週", "星期"] {
        for (i, _) in text.match_indices(word) {
            let rest = &text[i + word.len()..];
            let Some(x) = rest.chars().next().filter(|c| WEEKDAYS.contains(c)) else { continue };
            let after = &rest[x.len_utf8()..];
            let named = THIS_DAY.iter().any(|w| text[..i].ends_with(w))
                || HAPPENS.iter().any(|w| after.starts_with(w));
            if named && x != today {
                out.push(format!("{word}{x}"));
            }
        }
    }
    out
}

/// `M/D` tokens with their position; `2027/2/10` gives `2/10`.
fn month_days(text: &str) -> Vec<(usize, usize, u32, u32)> {
    let mut out = Vec::new();
    let mut from = 0;
    let digit_or_slash = |c: char| c.is_ascii_digit() || c == '/';
    while let Some(i) = text[from..].find(|c: char| c.is_ascii_digit()).map(|i| i + from) {
        let len = text[i..].find(|c| !digit_or_slash(c)).unwrap_or(text.len() - i);
        let parts: Vec<&str> = text[i..i + len].split('/').collect();
        let pair = match parts[..] {
            [m, d] => Some((m, d)),
            [y, m, d] if y.len() == 4 => Some((m, d)),
            _ => None,
        };
        if let Some((m, d)) = pair.and_then(|(m, d)| Some((m.parse().ok()?, d.parse().ok()?))) {
            if (1..=12).contains(&m) && (1..=31).contains(&d) {
                out.push((i, i + len, m, d));
            }
        }
        from = i + len;
    }
    out
}

/// Single dates that are another day of the trip, and ranges that no longer cover `date`.
fn dates(text: &str, date: NaiveDate, trip: &[NaiveDate]) -> Vec<String> {
    let here = (date.month(), date.day());
    let on_trip = |m: u32, d: u32| trip.iter().any(|t| (t.month(), t.day()) == (m, d));
    let found = month_days(text);
    let mut out = Vec::new();
    let mut i = 0;
    while i < found.len() {
        let (_, end, m, d) = found[i];
        let range = found.get(i + 1).filter(|n| matches!(&text[end..n.0], "-" | "–" | "—" | "~" | "～" | "至" | "到"));
        if let Some(&(_, _, m2, d2)) = range {
            // Only a range that meets the trip can have been chosen for the old day.
            let covers = |md: (u32, u32)| (m, d) <= md && md <= (m2, d2);
            if !covers(here) && trip.iter().any(|t| covers((t.month(), t.day()))) {
                out.push(format!("{m}/{d}-{m2}/{d2}"));
            }
            i += 2;
        } else {
            if (m, d) != here && on_trip(m, d) {
                out.push(format!("{m}/{d}"));
            }
            i += 1;
        }
    }
    out
}

/// Every word of `text` that contradicts `date`.
pub fn find(text: &str, date: NaiveDate, trip: &[NaiveDate]) -> Vec<String> {
    let mut out = weekdays(text, date);
    out.extend(dates(text, date, trip));
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(text: &str) -> Vec<String> {
        // Friday 2027-02-12 in a 2/9-2/14 trip.
        let trip: Vec<NaiveDate> = (9..=14).map(|d| NaiveDate::from_ymd_opt(2027, 2, d).unwrap()).collect();
        find(text, trip[3], &trip)
    }

    #[test]
    fn this_day_words_with_another_weekday() {
        assert_eq!(check("週四休（本日週三有開），會排隊"), ["週三"]);
        assert_eq!(check("週六人多，越往上人越少"), ["週六"]);
        assert!(check("週三休（本日週五有開）").is_empty());
        assert!(check("每週二休，週五、六、日10:30-14:00").is_empty());
    }

    #[test]
    fn dates_of_the_trip_and_ranges() {
        assert_eq!(check("2/10是平日"), ["2/10"]);
        assert_eq!(check("2027/2/11只開到中午"), ["2/11"]);
        assert!(check("2/12 開幕").is_empty());
        assert!(check("2027/2/10-2/14 有活動").is_empty());
        assert_eq!(check("2/9～2/11 有活動"), ["2/9-2/11"]);
        assert!(check("去年 3/5 公布；1/8-1/18 特展；1/2 份、9:00-16:30").is_empty());
    }
}
