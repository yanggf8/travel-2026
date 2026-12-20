//! The FIT comparison as the dashboard shows it, read once from Turso. Shared
//! by `travel status` (prints it) and `travel verify-site` (checks the live
//! page against it), so both follow one rule for WHICH offers are shown.
//! Mirrors the worker's `render/summary.rs` FIT section.

use libsql::Connection;
use travel_db::repo::plan_fit_offers::{self, FitCard};
use travel_db::repo::plan_fit_notes;

#[derive(Debug, Clone, Default)]
pub(crate) struct FitView {
    /// Every listed offer, cheapest first (dangling ids included).
    pub(crate) cards: Vec<FitCard>,
    pub(crate) compare_zh: String,
    pub(crate) compare_en: String,
    /// P4 is booked/confirmed.
    pub(crate) p4_booked: bool,
    /// The selected offer comes from one of the listed agencies.
    pub(crate) selection_matches: bool,
}

/// Page language first, then the other (the worker's `fit_text`).
pub(crate) fn pick<'a>(zh_page: bool, zh: &'a str, en: &'a str) -> &'a str {
    let (first, second) = if zh_page { (zh, en) } else { (en, zh) };
    if first.is_empty() { second } else { first }
}

pub(crate) fn price_text(card: &FitCard) -> String {
    let currency = if card.currency.is_empty() { "TWD" } else { &card.currency };
    format!("{currency} {}", crate::status::locale_i64(card.price_per_person))
}

impl FitView {
    /// The booked offer is known from `set-fit-offer --booked`; its price is a
    /// pre-booking quote, so the page leaves it out.
    pub(crate) fn booked_by_marker(&self) -> bool {
        self.p4_booked && self.cards.iter().any(|c| c.offer_exists && c.booked)
    }

    pub(crate) fn is_booked(&self) -> bool {
        self.booked_by_marker() || (self.p4_booked && self.selection_matches)
    }

    /// The offers the dashboard renders.
    pub(crate) fn shown(&self) -> Vec<&FitCard> {
        let by_marker = self.booked_by_marker();
        let only_recommended =
            self.is_booked() && self.cards.iter().any(|c| c.offer_exists && c.recommended);
        self.cards
            .iter()
            .filter(|c| c.offer_exists)
            .filter(|c| if by_marker { c.booked } else { !only_recommended || c.recommended })
            .collect()
    }

    /// Listed ids with no `offers` row: the page drops them without a word.
    pub(crate) fn missing_offers(&self) -> Vec<&str> {
        self.cards.iter().filter(|c| !c.offer_exists).map(|c| c.offer_id.as_str()).collect()
    }
}

pub(crate) async fn load(conn: &Connection, plan_id: &str, destination: &str) -> Result<FitView, String> {
    let cards = plan_fit_offers::cards(conn, plan_id, destination).await?;
    if cards.is_empty() {
        return Ok(FitView::default());
    }
    let compare = plan_fit_notes::get(conn, plan_id, destination, "").await?;
    let state = plan_fit_offers::booking_states(conn)
        .await?
        .into_iter()
        .find(|s| s.plan_id == plan_id && s.destination == destination);
    let (compare_zh, compare_en) = compare.map(|n| (n.body_zh, n.body_en)).unwrap_or_default();
    Ok(FitView {
        cards,
        compare_zh,
        compare_en,
        p4_booked: state.as_ref().is_some_and(|s| matches!(s.p4_status.as_str(), "booked" | "confirmed")),
        selection_matches: state.is_some_and(|s| s.selection_matches),
    })
}

/// The `travel status` section ('' when the plan has no FIT list).
pub(crate) fn render_status(view: &FitView) -> String {
    if view.cards.is_empty() {
        return String::new();
    }
    let shown = view.shown();
    let by_marker = view.booked_by_marker();
    let mut out = String::from("\n");
    out.push_str(if view.is_booked() {
        "FIT Package (booked):\n"
    } else {
        "FIT Options (comparison, not booked):\n"
    });
    out.push_str(&"─".repeat(50));
    out.push('\n');
    for c in &shown {
        let mut line = format!("  {} {}", if c.recommended || (by_marker && c.booked) { "★" } else { "-" }, c.agency());
        if c.price_per_person <= 0 {
            line.push_str("  price unconfirmed");
        } else {
            line.push_str(&format!("  {} / person", price_text(c)));
            if by_marker {
                line.push_str(" (pre-booking quote)");
            }
        }
        out.push_str(&line);
        out.push('\n');
        let flights: Vec<&str> = [&c.airline, &c.flight_outbound, &c.flight_return]
            .into_iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect();
        let dates = [c.departure_date.as_str(), c.return_date.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" → ");
        for (label, value) in [
            ("Dates", dates.as_str()),
            ("Flights", &flights.join(" · ")),
            ("Hotel", &c.hotel_name),
            ("Room", pick(true, &c.room_zh, &c.room_en)),
            ("Reason", pick(true, &c.note_zh, &c.note_en)),
        ] {
            if !value.is_empty() {
                out.push_str(&format!("      {label}: {value}\n"));
            }
        }
    }
    let compare = pick(true, &view.compare_zh, &view.compare_en);
    if !view.is_booked() && !compare.is_empty() {
        out.push_str(&format!("  Comparison: {compare}\n"));
    }
    for id in view.missing_offers() {
        out.push_str(&format!("  ⚠ {id}: listed but has no offers row, so the dashboard does not show it\n"));
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn card(source: &str, price: i64, recommended: bool) -> FitCard {
        FitCard {
            offer_id: format!("{source}-1"),
            offer_exists: true,
            source_id: source.into(),
            source_name: format!("{source}旅遊"),
            price_per_person: price,
            currency: "TWD".into(),
            hotel_name: "博多飯店".into(),
            flight_outbound: "BR106".into(),
            recommended,
            note_zh: format!("{source}理由"),
            note_en: format!("{source} reason"),
            ..FitCard::default()
        }
    }

    pub(crate) fn view() -> FitView {
        FitView {
            cards: vec![card("lion", 21908, true), card("ez", 22314, false)],
            compare_zh: "同航班比較".into(),
            ..FitView::default()
        }
    }

    fn ids(v: &FitView) -> Vec<&str> {
        v.shown().iter().map(|c| c.source_id.as_str()).collect()
    }

    #[test]
    fn shown_follows_the_worker_booking_rules() {
        let mut v = view();
        v.selection_matches = true;
        assert_eq!(ids(&v), ["lion", "ez"], "a selection alone is not a booking");
        v.p4_booked = true;
        assert_eq!(ids(&v), ["lion"]);
        v.cards[0].recommended = false;
        assert_eq!(ids(&v), ["lion", "ez"], "booked without a pick shows all");
        v.cards[1].booked = true;
        assert_eq!(ids(&v), ["ez"]);
        v.p4_booked = false;
        assert_eq!(ids(&v), ["lion", "ez"], "the marker waits for P4");
    }

    #[test]
    fn status_prints_every_offer_with_price_reason_and_comparison() {
        let out = render_status(&view());
        for want in ["not booked", "★ lion旅遊  TWD 21,908 / person", "- ez旅遊  TWD 22,314 / person",
                     "Flights: BR106", "Hotel: 博多飯店", "Reason: ez理由", "Comparison: 同航班比較"] {
            assert!(out.contains(want), "missing {want:?} in\n{out}");
        }
        assert_eq!(render_status(&FitView::default()), "");
    }

    #[test]
    fn status_names_a_listed_offer_the_page_drops() {
        let mut v = view();
        v.cards[1] = FitCard { offer_id: "gone-1".into(), ..FitCard::default() };
        let out = render_status(&v);
        assert!(out.contains("⚠ gone-1"), "{out}");
        assert_eq!(ids(&v), ["lion"]);
    }
}
