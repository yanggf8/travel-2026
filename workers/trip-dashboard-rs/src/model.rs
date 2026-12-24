//! Typed plan model + assembly from decoded Turso rows.
use crate::turso::Row;
use serde_json::Value;

#[derive(Debug, Default, PartialEq)]
pub struct Stop {
    pub title: String,
    pub address: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub maps_link: String,
    pub cost_estimate: i64,
}

#[derive(Debug, Default, PartialEq)]
pub struct RouteSegment {
    pub from_place: String,
    pub to_place: String,
    pub mode: String, // driving|transit|walking
    pub duration_min: i64,
    pub notes: String,
    pub start_time: String,
    pub source: String,
    pub record_status: String,
    pub record_note: String,
    /// `day_route_segments.sort_order` — the row's stable identity for
    /// `data-seg-order` (the table has no id column).
    pub sort_order: i64,
}

#[derive(Debug, Default, PartialEq, Clone)]
pub struct Meal {
    pub text: String,
    pub source: String,
    pub record_status: String,
    pub record_note: String,
    /// `session_meals.sort_order` — the row's stable identity for
    /// `data-meal-order` (the table has no id column).
    pub sort_order: i64,
}

/// One itinerary activity row, carrying the booking fields the pending-alert
/// renderer needs. `title` is the (possibly multi-line) display text; the
/// booking_* fields drive the pending-booking alerts (feature #3).
#[derive(Debug, Default, PartialEq, Clone)]
pub struct Activity {
    pub title: String,
    pub booking_status: String,
    pub book_by: String,
    pub booking_url: String,
    pub source: String,
    pub record_status: String,
    pub record_note: String,
    /// `activities.id` — the row's stable identity for `data-activity-id`.
    pub id: String,
    /// `activities.notes` — free-form agent/user supplement (hours, parking…).
    pub notes: String,
    /// `activities.requested_by` — who asked for this stop (data; empty = nobody).
    pub requested_by: String,
}

#[derive(Debug, Default, PartialEq)]
pub struct Session {
    pub session_type: String, // morning|noon|afternoon|evening
    pub focus_zh: String,
    /// `timesofday.time_range_start` / `_end` ("HH:MM", destination wall
    /// clock); empty when unset. Drive the plan page's 現在・接下來 timeline
    /// (render/now.rs).
    pub time_start: String,
    pub time_end: String,
    pub transit_zh: String,
    pub activities: Vec<Activity>,
    pub meals: Vec<Meal>,
    pub stops: Vec<Stop>,
    pub record_summary_zh: String,
}

/// One `day_weather_sessions` row: a session's representative WMO code and rain.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SessionWeather {
    /// morning | noon | afternoon | evening (the itinerary's session keys).
    pub session: String,
    pub weather_code: i64,
    pub precip_mm: f64,
    pub precip_max_mm_h: f64,
}

/// One `weather_providers` row (GLOBAL reference data): who the forecast came from
/// and the licence to credit. Resolved onto a day as `Day.weather_provider`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct WeatherProvider {
    pub provider_id: String,
    pub name_zh: String,
    pub name_en: String,
    pub attribution_url: String,
    pub license: String,
    /// `weather_providers.license_url` — where the licence's terms live
    /// (`set-weather-provider --license-url`). Empty → the licence renders as
    /// plain text, never a link.
    pub license_url: String,
}

/// Resolve each main day's weather provider: `days.weather_source_id` first, else
/// the first stored session's `source`; matched against `weather_providers` rows.
/// An id with no provider row (or no id) leaves `weather_provider` None — nothing
/// renders, nothing fails.
pub fn attach_weather_providers(days: &mut [Day], provider_rows: &[Row], session_rows: &[Row]) {
    for d in days.iter_mut() {
        let id = if !d.weather_source_id.is_empty() {
            d.weather_source_id.clone()
        } else {
            session_rows
                .iter()
                .find(|r| i(r, "day_number") == d.day_number && !s(r, "source").is_empty())
                .map(|r| s(r, "source"))
                .unwrap_or_default()
        };
        if id.is_empty() {
            continue;
        }
        d.weather_provider = provider_rows.iter().find(|r| s(r, "provider_id") == id).map(|r| WeatherProvider {
            provider_id: id.clone(),
            name_zh: s(r, "name_zh"),
            name_en: s(r, "name_en"),
            attribution_url: s(r, "attribution_url"),
            license: s(r, "license"),
            license_url: s(r, "license_url"),
        });
    }
}

/// Attach `day_weather_sessions` rows (already ordered by day, session) to the
/// matching main days by day_number.
pub fn attach_session_weather(days: &mut [Day], rows: &[Row]) {
    for d in days.iter_mut() {
        d.session_weather = rows
            .iter()
            .filter(|r| i(r, "day_number") == d.day_number)
            .map(|r| SessionWeather {
                session: s(r, "session"),
                weather_code: i(r, "weather_code"),
                precip_mm: f(r, "precip_mm").unwrap_or(0.0),
                precip_max_mm_h: f(r, "precip_max_mm_h").unwrap_or(0.0),
            })
            .collect();
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Day {
    pub day_number: i64,
    pub date: String,
    pub day_type: String,
    pub theme: String,
    pub theme_zh: String,
    pub weather_label: String,
    /// WMO weather code from `travel fetch-weather`; NULL stays None. The day card
    /// renders its localized description via `i18n::wmo_weather`, falling back to
    /// `weather_label` when the code is absent or unmapped.
    pub weather_code: Option<i64>,
    /// `days.weather_source_id` (the provider that wrote the forecast); "" when NULL.
    pub weather_source_id: String,
    /// `days.weather_sourced_at` (UTC ISO fetch time); "" when NULL.
    pub weather_sourced_at: String,
    /// `weather_sourced_at` formatted "MM/DD HH:MM" in the destination's timezone
    /// (router, `tzfmt`); "" when unavailable — the attribution then omits the time.
    pub weather_updated: String,
    /// Provider resolved from `weather_providers` for the attribution line.
    pub weather_provider: Option<WeatherProvider>,
    pub temp_low_c: Option<f64>,
    pub temp_high_c: Option<f64>,
    pub precipitation_pct: Option<f64>,
    pub feels_like_low_c: Option<f64>,
    pub feels_like_high_c: Option<f64>,
    pub variant_of: Option<i64>,
    pub variant_label: String,
    pub variant_label_zh: String,
    pub variants: Vec<Day>,
    /// Per-session weather (`day_weather_sessions`, itinerary order). Empty when
    /// `travel fetch-weather` stored none — nothing renders then.
    pub session_weather: Vec<SessionWeather>,
    pub sessions: Vec<Session>, // ALWAYS 4: morning, noon, afternoon, evening
    pub route_segments: Vec<RouteSegment>,
    /// Map waypoints for this day (from day_landmarks, in sort_order). Listed under the day map.
    pub landmarks: Vec<String>,
}

/// Swap a stop label for its Chinese name; a label without one stays.
pub fn localize_place(label: &mut String, names: &std::collections::HashMap<String, String>) {
    if let Some(zh) = names.get(label.as_str()) {
        *label = zh.clone();
    }
}

/// [`localize_place`] on every route line's two ends, variants included.
pub fn localize_places(days: &mut [Day], names: &std::collections::HashMap<String, String>) {
    for d in days {
        for seg in &mut d.route_segments {
            localize_place(&mut seg.from_place, names);
            localize_place(&mut seg.to_place, names);
        }
        localize_places(&mut d.variants, names);
    }
}

/// The canonical 4 sessions, in display order. This is what makes "noon" impossible to drop.
pub const SESSION_ORDER: [&str; 4] = ["morning", "noon", "afternoon", "evening"];

fn s(row: &Row, key: &str) -> String {
    row.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}
fn i(row: &Row, key: &str) -> i64 {
    row.get(key)
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok())
        .or_else(|| row.get(key).and_then(|v| v.as_i64()))
        .unwrap_or(0)
}
/// Optional integer column: NULL stays None (未查), never a defaulted 0.
fn opt_i(row: &Row, key: &str) -> Option<i64> {
    row.get(key)
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok())
        .or_else(|| row.get(key).and_then(|v| v.as_i64()))
}
/// Optional float column. Turso returns REALs as strings; accept either.
/// Returns None when the column is absent or NULL.
fn f(row: &Row, key: &str) -> Option<f64> {
    row.get(key).and_then(json_f64)
}

/// Build the 4 sessions for one day from activity + meal rows already filtered to that day.
pub fn build_sessions(activities: &[Row], meals: &[Row]) -> Vec<Session> {
    SESSION_ORDER
        .iter()
        .map(|&st| Session {
            session_type: st.to_string(),
            activities: activities
                .iter()
                .filter(|r| s(r, "session_type") == st)
                .map(|r| Activity {
                    title: s(r, "title"),
                    booking_status: s(r, "booking_status"),
                    book_by: s(r, "book_by"),
                    booking_url: s(r, "booking_url"),
                    source: s(r, "source"),
                    record_status: s(r, "record_status"),
                    record_note: s(r, "record_note"),
                    id: s(r, "id"),
                    notes: s(r, "notes"),
                    requested_by: s(r, "requested_by"),
                })
                .collect(),
            meals: meals
                .iter()
                .filter(|r| s(r, "session_type") == st)
                .map(|r| Meal {
                    text: s(r, "meal"),
                    source: s(r, "source"),
                    record_status: s(r, "record_status"),
                    record_note: s(r, "record_note"),
                    sort_order: i(r, "sort_order"),
                })
                .collect(),
            ..Default::default()
        })
        .collect()
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct DomesticStay {
    pub title: String,
    pub hotel_name: String,
    pub room_type: String,
    pub price_twd: i64,
    pub currency: String,
    pub selected_date: String,
    pub status: String,
    pub destination: String,
    /// True when hotel_name/room_type came from the booking's own payload
    /// (exact halves); false when they were re-derived from the title (legacy
    /// rows), which can only be matched heuristically.
    pub from_payload: bool,
}

/// One gallery image for a domestic accommodation candidate (child table
/// `domestic_accommodation_images` — normalized, no JSON arrays in a column).
/// `label` is a short caption like 「海景高級四人房」/「公區」.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct CandidateImage {
    pub image_url: String,
    pub label: String,
}

/// One review source's guest rating (child table `domestic_accommodation_ratings`).
/// The scale travels with the score because Booking.com is /10 and Google is /5 —
/// there is no single number that means both.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct CandidateRating {
    pub source: String,
    pub score: f64,
    pub scale: f64,
    pub review_count: i64,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct DomesticCandidate {
    /// Row id in domestic_accommodations — joins the gallery child rows.
    pub id: String,
    pub hotel_name: String,
    pub room_type: String,
    pub price_twd: i64,
    pub currency: String,
    pub sea_view: i64,
    pub breakfast_included: i64,
    pub image_url: String,
    /// "查看更多房型" external link (official rooms page / OTA listing). Empty = no link.
    pub link_url: String,
    /// Extra per-room-type / area photos (one row per image, sorted).
    pub images: Vec<CandidateImage>,
    /// Guest ratings, one per review source.
    pub ratings: Vec<CandidateRating>,
    /// Decision facts. 0 / empty = not recorded, so the card omits the line.
    pub room_size_sqm: i64,
    pub rooms_left: i64,
    pub free_cancel_until: String,
    /// Per-ROOM bathtub: None = 未查 (no tag rendered — not the same as "no"),
    /// Some(1)/Some(0) = verified from the room-type facility list.
    pub has_bathtub: Option<i64>,
    /// Recommended order: Some(1) = 首選, Some(n) = n-th, None = unranked
    /// (not part of the recommendation).
    pub ranking: Option<i64>,
    /// 優劣比較與推薦理由 — the comparison content the section renders on the
    /// card and in the 推薦排序 list. Empty = not written yet.
    pub notes: String,
    /// WGS84 location for the per-candidate minimap. None = no minimap (the
    /// card just omits the 位置小圖 block). Sourced from Google Maps place
    /// search / OSM — never guessed.
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub price_source: String,
    /// Date the rate was read — rendered so a stale published price is visible as stale.
    pub price_checked_at: String,
    /// Tax basis of the published rate: "incl" / "excl" render a basis chip in
    /// the price note; "" (NULL) and any other value are unknown and render
    /// nothing (the gap is tracked by `validate data`, not the card).
    pub price_basis: String,
    pub source: String,
}

/// One itinerary reference point for the candidate location minimaps.
#[derive(Debug, Default, Clone)]
pub struct PoiStop {
    pub label: String,
    pub lat: f64,
    pub lon: f64,
}

/// One stop of a 同行方案 option. NULL lat/lon renders chip-only — never plotted.
#[derive(Debug, Default, Clone)]
pub struct CompanionStop {
    pub label: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
}

/// One 同行方案 alternative (unconfirmed day-trip option), companion_options +
/// companion_option_stops. Deliberately separate from the confirmed day tables.
#[derive(Debug, Default, Clone)]
pub struct CompanionOption {
    pub key: String,
    pub title: String,
    pub stops: Vec<CompanionStop>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct PlanDocument {
    pub doc_key: String,
    pub kind: String,
    pub label: String,
    pub label_zh: String,
    pub sort_order: i64,
    pub r2_key: String,
    /// Content hash of the stored PDF (`plan_documents.sha256`) — the voucher
    /// link version key (`?v=<first 12>`), so a re-uploaded PDF gets a new
    /// URL instead of a stale cache hit. Empty when unset → unversioned link.
    pub sha256: String,
    pub days: Vec<i64>,
}

pub fn plan_documents(document_rows: &[Row], day_rows: &[Row]) -> Vec<PlanDocument> {
    let mut documents: Vec<PlanDocument> = document_rows
        .iter()
        .map(|row| PlanDocument {
            doc_key: s(row, "doc_key"),
            kind: s(row, "kind"),
            label: s(row, "label"),
            label_zh: s(row, "label_zh"),
            sort_order: i(row, "sort_order"),
            r2_key: s(row, "r2_key"),
            sha256: s(row, "sha256"),
            days: Vec::new(),
        })
        .collect();
    for row in day_rows {
        let key = s(row, "doc_key");
        if let Some(document) = documents.iter_mut().find(|document| document.doc_key == key) {
            document.days.push(i(row, "day_number"));
        }
    }
    documents
}

#[derive(Debug, Default)]
pub struct Plan {
    pub plan_id: String,
    pub display_name: String,
    pub start_date: String,
    pub end_date: String,
    /// Destination IANA timezone (`destination_config.timezone`), the wall
    /// clock the 現在・接下來 card and the weather "updated" stamp run on.
    /// Empty when unset — then no live clock and no now card (never a
    /// hardcoded zone).
    pub timezone: String,
    /// When the plan's content last changed (`plans.updated_at`, UTC epoch ms) —
    /// the 出版 date beside the download date. None when missing or unparseable.
    pub updated_at_ms: Option<i64>,
    /// Destination center (`destination_config.lat/lon`, WGS84) — decides the
    /// candidate minimap hub (the legend stop nearest it). None when either is
    /// NULL, non-finite or out of range; the hub then uses the neighbor rule.
    pub dest_center: Option<(f64, f64)>,
    pub days: Vec<Day>,
    pub flights: Vec<Row>,
    pub hotel: Option<Row>,
    pub transfers: Vec<Row>,
    /// Itinerary reference points (the plan.png map legend stops) — the candidate
    /// 位置小圖 renders each stay RELATIVE to these, so a reader can see where the
    /// stay sits vs. the trip's actual places. Filled by the router from
    /// MapStatus; empty when no maps exist yet (minimap falls back to stay-only).
    pub poi_stops: Vec<PoiStop>,
    // ---- transit cheat-sheet (feature #4) ----
    /// `transit_hotel_station` / `_zh` from itinerary_metadata (home base).
    pub transit_hotel_station: String,
    pub transit_hotel_station_zh: String,
    /// `(destination, lang, line)` rows from itinerary_transit_key_lines, in
    /// SQL sort_order. Keyed at render time by `dest:lang`.
    pub transit_key_lines: Vec<(String, String, String)>,
    // ---- booking-summary additions (TS-parity) ----
    /// Selected package offer for the booking summary, if one is chosen. None when
    /// no plan_offer_selection row exists (e.g. flight+hotel booked separately).
    pub offer: Option<Offer>,
    /// Comparable FIT package offers for the locked dates. These are alternatives,
    /// never silently presented as the selected Agoda/separate-booking choice.
    pub fit_offers: Vec<FitOffer>,
    /// Section paragraph for the FIT comparison (`plan_fit_notes.source_id = ''`).
    pub fit_compare_zh: String,
    pub fit_compare_en: String,
    /// Hotel access lines (transit directions to the hotel), in sort_order.
    pub hotel_access_lines: Vec<String>,
    /// Destination currency (e.g. "JPY"); drives the Japan-only entry-info rows.
    pub currency: String,
    /// Domestic stays (Taiwan) from bookings_current category=accommodation, status=booked.
    pub domestic_stays: Vec<DomesticStay>,
    /// Domestic accommodation candidates (sea-view shortlist) from domestic_accommodations.
    pub candidates: Vec<DomesticCandidate>,
    /// P4 accommodation process status (pending|selecting|booked) from process_statuses.
    pub p4_status: String,
    /// 同行方案 alternatives (unconfirmed), keyed stops for the companion map.
    /// Empty → the companion section renders from the note fallback only.
    pub companion_options: Vec<CompanionOption>,
    pub documents: Vec<PlanDocument>,
    /// Clothing-advice bands from the GLOBAL `clothing_tips` reference table, in
    /// sort_order. Filled by the router; empty → the day cards show no tips.
    pub clothing_tips: Vec<ClothingTip>,
}

/// One clothing-advice band (`clothing_tips` row, written by
/// `travel set-clothing-tip`). Evaluated by `render::day::clothing_tip`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ClothingTip {
    /// Band key; joins the band's `clothing_tip_items` rows.
    pub tip_id: String,
    /// temp_low_max | temp_high_max | temp_else | swing_min | rain_min
    pub kind: String,
    /// NULL only for `temp_else`.
    pub threshold: Option<f64>,
    /// Templates; `{lo}` / `{hi}` are the rounded low/high temps.
    pub text_zh: String,
    pub text_en: String,
    /// Clothing items the band recommends packing (`clothing_tip_items`, in
    /// sort_order) — counted by the weather overview's packing summary.
    pub items: Vec<ClothingItem>,
}

/// One clothing item to pack (`clothing_tip_items` row) — content, zh/en.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ClothingItem {
    pub zh: String,
    pub en: String,
}

/// `clothing_tips` rows (already in sort_order) + `clothing_tip_items` rows
/// (ordered by tip_id, sort_order) → bands, each with its items joined by tip_id.
pub fn clothing_tips(rows: &[Row], item_rows: &[Row]) -> Vec<ClothingTip> {
    rows.iter()
        .map(|r| {
            let tip_id = s(r, "tip_id");
            let items = item_rows
                .iter()
                .filter(|it| s(it, "tip_id") == tip_id)
                .map(|it| ClothingItem {
                    zh: s(it, "item_zh"),
                    en: s(it, "item_en"),
                })
                .collect();
            ClothingTip {
                kind: s(r, "kind"),
                threshold: f(r, "threshold"),
                text_zh: s(r, "text_zh"),
                text_en: s(r, "text_en"),
                items,
                tip_id,
            }
        })
        .collect()
}

/// The chosen package offer, for the booking-summary package row.
#[derive(Debug, Default, PartialEq)]
pub struct Offer {
    pub source_id: String,
    pub product_code: String,
    /// Per-person price actually charged: the selected-date price when present,
    /// else the offer's base price_per_person.
    pub price: i64,
    pub currency: String,
}

#[derive(Debug, Default, PartialEq)]
pub struct FitOffer {
    pub source_id: String,
    /// Agency display name from `ota_sources.name`; empty when the source has no
    /// ota_sources row (the card then shows the raw source_id).
    pub source_name: String,
    pub title: String,
    pub price: i64,
    pub currency: String,
    pub hotel_name: String,
    pub airline: String,
    pub flight_outbound: String,
    pub flight_return: String,
    pub nights: i64,
    pub departure_date: String,
    pub return_date: String,
    pub availability: String,
    /// Authored reason for this agency. The Recommended badge is `recommended`;
    /// lowest-price and price-delta badges are computed at render time.
    pub recommended: bool,
    pub note_zh: String,
    pub note_en: String,
    /// Room size for the card's 面積 row. Empty hides the row.
    pub room_zh: String,
    pub room_en: String,
    /// `plan_fit_offers.booked` — this FIT is the one actually booked
    /// (`set-fit-offer --booked`), for a plan booked with no offer selection.
    pub booked: bool,
}

/// One booked domestic stay row (bookings_current + its payload halves).
fn domestic_stay(r: &Row) -> DomesticStay {
    let title = s(r, "title");
    let payload_hotel = s(r, "payload_hotel");
    // The booking's own payload halves are authoritative. Only a legacy
    // row without them falls back to splitting the title on its first
    // space — a display heuristic, never used to match (see
    // render::summary::booked_candidate).
    let from_payload = !payload_hotel.is_empty();
    let (hotel_name, room_type) = if from_payload {
        (payload_hotel, s(r, "payload_room"))
    } else if let Some(idx) = title.find(' ') {
        (
            title[..idx].trim().to_string(),
            title[idx..].trim().to_string(),
        )
    } else {
        (title.clone(), String::new())
    };
    DomesticStay {
        title: title.clone(),
        hotel_name: if hotel_name.is_empty() {
            title.clone()
        } else {
            hotel_name
        },
        room_type,
        from_payload,
        price_twd: i(r, "price_amount"),
        currency: {
            let c = s(r, "price_currency");
            if c.is_empty() {
                "TWD".to_string()
            } else {
                c
            }
        },
        selected_date: s(r, "selected_date"),
        status: s(r, "status"),
        destination: s(r, "destination"),
    }
}

/// Assemble a Plan from the pipeline result vectors (query order defined in the router/loader).
/// Content row slices MUST be pre-sorted by their sort_order in the SQL query;
/// assembly preserves their order. Variants are attached in day_number order.
pub fn assemble(
    plan_rows: &[Row],
    day_rows: &[Row],
    session_rows: &[Row],
    activity_rows: &[Row],
    meal_rows: &[Row],
    flight_rows: &[Row],
    hotel_rows: &[Row],
    transfer_rows: &[Row],
    poi_rows: &[Row],
    route_rows: &[Row],
    transit_key_line_rows: &[Row],
    itin_meta_rows: &[Row],
    offer_rows: &[Row],
    hotel_access_rows: &[Row],
    landmark_rows: &[Row],
    dest_config_rows: &[Row],
    domestic_rows: &[Row],
    candidate_rows: &[Row],
    p4_status_rows: &[Row],
    candidate_image_rows: &[Row],
    candidate_rating_rows: &[Row],
    companion_option_rows: &[Row],
    companion_stop_rows: &[Row],
) -> Plan {
    let mut plan = Plan::default();
    if let Some(p) = plan_rows.first() {
        plan.plan_id = s(p, "plan_id");
        plan.display_name = s(p, "display_name");
        plan.start_date = s(p, "start_date");
        plan.end_date = s(p, "end_date");
    }
    plan.flights = flight_rows.to_vec();
    plan.hotel = hotel_rows.first().cloned();
    plan.transfers = transfer_rows.to_vec();
    // ---- transit cheat-sheet (feature #4) ----
    if let Some(m) = itin_meta_rows.first() {
        plan.transit_hotel_station = s(m, "transit_hotel_station");
        plan.transit_hotel_station_zh = s(m, "transit_hotel_station_zh");
    }
    plan.transit_key_lines = transit_key_line_rows
        .iter()
        .map(|r| (s(r, "destination"), s(r, "lang"), s(r, "line")))
        .collect();
    // ---- booking-summary additions (TS-parity) ----
    // Selected package offer: prefer the selected-date price, fall back to base price_per_person.
    let selected = offer_rows
        .iter()
        .find(|o| s(o, "is_selected") == "1")
        .or_else(|| offer_rows.iter().find(|o| s(o, "is_fit") != "1"));
    plan.offer = selected.map(|o| {
        let date_price = i(o, "date_price");
        let price = if date_price > 0 {
            date_price
        } else {
            i(o, "price_per_person")
        };
        Offer {
            source_id: s(o, "source_id"),
            product_code: s(o, "product_code"),
            price,
            currency: s(o, "currency"),
        }
    });
    plan.fit_offers = offer_rows
        .iter()
        .filter(|o| s(o, "is_fit") == "1")
        .map(|o| FitOffer {
            source_id: s(o, "source_id"),
            source_name: s(o, "source_name"),
            title: s(o, "title"),
            price: {
                let date_price = i(o, "date_price");
                if date_price > 0 {
                    date_price
                } else {
                    i(o, "price_per_person")
                }
            },
            currency: s(o, "currency"),
            hotel_name: s(o, "hotel_name"),
            airline: s(o, "airline"),
            flight_outbound: s(o, "flight_outbound"),
            flight_return: s(o, "flight_return"),
            nights: i(o, "nights"),
            departure_date: s(o, "departure_date"),
            return_date: s(o, "return_date"),
            availability: s(o, "availability"),
            recommended: i(o, "fit_recommended") == 1,
            note_zh: s(o, "fit_note_zh"),
            note_en: s(o, "fit_note_en"),
            room_zh: s(o, "fit_room_zh"),
            room_en: s(o, "fit_room_en"),
            booked: i(o, "fit_booked") == 1,
        })
        .collect();
    if let Some(note) = offer_rows.iter().find(|o| {
        s(o, "is_fit") == "1"
            && (!s(o, "fit_compare_zh").is_empty() || !s(o, "fit_compare_en").is_empty())
    }) {
        plan.fit_compare_zh = s(note, "fit_compare_zh");
        plan.fit_compare_en = s(note, "fit_compare_en");
    }
    plan.hotel_access_lines = hotel_access_rows.iter().map(|r| s(r, "line")).collect();
    if let Some(c) = dest_config_rows.first() {
        plan.currency = s(c, "currency");
    }
    if let Some(r) = p4_status_rows.first() {
        plan.p4_status = s(r, "status");
    }
    // ---- 同行方案 (unconfirmed companion options) ----
    for r in companion_option_rows {
        plan.companion_options.push(CompanionOption {
            key: s(r, "option_key"),
            title: s(r, "title"),
            stops: Vec::new(),
        });
    }
    for r in companion_stop_rows {
        let key = s(r, "option_key");
        if let Some(opt) = plan.companion_options.iter_mut().find(|o| o.key == key) {
            opt.stops.push(CompanionStop {
                label: s(r, "label"),
                lat: f(r, "lat"),
                lon: f(r, "lon"),
            });
        }
    }
    // ---- domestic stays (category=accommodation, status=booked) ----
    plan.domestic_stays = domestic_rows.iter().map(domestic_stay).collect();
    // ---- domestic candidates (sea-view shortlist) from domestic_accommodations ----
    plan.candidates = candidate_rows
        .iter()
        .map(|r| {
            let id = s(r, "id");
            // Gallery child rows for this accommodation, in sort_order.
            let images = candidate_image_rows
                .iter()
                .filter(|g| s(g, "accommodation_id") == id)
                .map(|g| CandidateImage {
                    image_url: s(g, "image_url"),
                    label: s(g, "label"),
                })
                .collect();
            let ratings = candidate_rating_rows
                .iter()
                .filter(|t| s(t, "accommodation_id") == id)
                .map(|t| CandidateRating {
                    source: s(t, "source"),
                    score: f(t, "score").unwrap_or(0.0),
                    scale: f(t, "scale").unwrap_or(0.0),
                    review_count: i(t, "review_count"),
                })
                .collect();
            DomesticCandidate {
                id,
                hotel_name: s(r, "hotel_name"),
                room_type: s(r, "room_type"),
                price_twd: i(r, "price_twd"),
                currency: {
                    let c = s(r, "currency");
                    if c.is_empty() {
                        "TWD".to_string()
                    } else {
                        c
                    }
                },
                sea_view: i(r, "sea_view"),
                breakfast_included: i(r, "breakfast_included"),
                image_url: s(r, "image_url"),
                link_url: s(r, "booking_url"),
                images,
                ratings,
                room_size_sqm: i(r, "room_size_sqm"),
                rooms_left: i(r, "rooms_left"),
                free_cancel_until: s(r, "free_cancel_until"),
                has_bathtub: opt_i(r, "has_bathtub"),
                /// Recommended order (1 = 首選); NULL = unranked — renders after the
                /// ranked candidates, outside the 推薦排序 block.
                ranking: opt_i(r, "ranking"),
                /// 優劣比較與推薦理由 — the comparison text the section renders.
                notes: s(r, "notes"),
                /// WGS84 coordinates for the per-candidate location minimap.
                latitude: f(r, "latitude"),
                longitude: f(r, "longitude"),
                price_source: s(r, "price_source"),
                price_checked_at: s(r, "price_checked_at"),
                price_basis: s(r, "price_basis"),
                source: s(r, "source"),
            }
        })
        .collect();
    let mut all_days = Vec::with_capacity(day_rows.len());
    for d in day_rows {
        let dn = i(d, "day_number");
        let acts: Vec<Row> = activity_rows
            .iter()
            .filter(|r| i(r, "day_number") == dn)
            .cloned()
            .collect();
        let mls: Vec<Row> = meal_rows
            .iter()
            .filter(|r| i(r, "day_number") == dn)
            .cloned()
            .collect();
        let mut sessions = build_sessions(&acts, &mls);
        merge_session_meta(&mut sessions, session_rows, dn);
        attach_stops(&mut sessions, &acts, poi_rows);
        // Route rows arrive pre-sorted by sort_order; preserve that order.
        let route_segments: Vec<RouteSegment> = route_rows
            .iter()
            .filter(|r| i(r, "day_number") == dn)
            .map(|r| RouteSegment {
                from_place: s(r, "from_place"),
                to_place: s(r, "to_place"),
                mode: s(r, "mode"),
                duration_min: i(r, "duration_min"),
                notes: s(r, "notes"),
                start_time: s(r, "start_time"),
                source: s(r, "source"),
                record_status: s(r, "record_status"),
                record_note: s(r, "record_note"),
                sort_order: i(r, "sort_order"),
            })
            .collect();
        all_days.push(Day {
            day_number: dn,
            date: s(d, "date"),
            day_type: s(d, "day_type"),
            theme: s(d, "theme"),
            theme_zh: s(d, "theme_zh"),
            weather_label: s(d, "weather_label"),
            weather_code: opt_i(d, "weather_code"),
            weather_source_id: s(d, "weather_source_id"),
            weather_sourced_at: s(d, "weather_sourced_at"),
            weather_updated: String::new(),
            weather_provider: None,
            temp_low_c: f(d, "temp_low_c"),
            temp_high_c: f(d, "temp_high_c"),
            precipitation_pct: f(d, "precipitation_pct"),
            feels_like_low_c: f(d, "feels_like_low_c"),
            feels_like_high_c: f(d, "feels_like_high_c"),
            variant_of: opt_i(d, "variant_of"),
            variant_label: s(d, "variant_label"),
            variant_label_zh: s(d, "variant_label_zh"),
            variants: Vec::new(),
            session_weather: Vec::new(),
            sessions,
            route_segments,
            landmarks: landmark_rows
                .iter()
                .filter(|r| i(r, "day_number") == dn)
                .map(|r| s(r, "landmark"))
                .collect(),
        });
    }
    let (mut variants, trip_days): (Vec<Day>, Vec<Day>) =
        all_days.into_iter().partition(|d| d.variant_of.is_some());
    plan.days = trip_days;
    variants.sort_by_key(|d| d.day_number);
    for variant in variants {
        let main_day_number = variant.variant_of.unwrap();
        if let Some(main_day) = plan
            .days
            .iter_mut()
            .find(|d| d.day_number == main_day_number)
        {
            main_day.variants.push(variant);
        }
    }
    plan
}

fn merge_session_meta(sessions: &mut [Session], session_rows: &[Row], day_number: i64) {
    for sess in sessions.iter_mut() {
        if let Some(r) = session_rows
            .iter()
            .find(|r| i(r, "day_number") == day_number && s(r, "session_type") == sess.session_type)
        {
            sess.focus_zh = s(r, "focus_zh");
            sess.record_summary_zh = s(r, "record_summary_zh");
            sess.transit_zh = s(r, "transit_notes_zh");
            sess.time_start = s(r, "time_range_start").trim().to_string();
            sess.time_end = s(r, "time_range_end").trim().to_string();
        }
    }
}

fn attach_stops(sessions: &mut [Session], acts: &[Row], poi_rows: &[Row]) {
    for sess in sessions.iter_mut() {
        for a in acts
            .iter()
            .filter(|r| s(r, "session_type") == sess.session_type)
        {
            let title = s(a, "title");
            // Prefer the durable poi_id FK; fall back to a normalized title
            // match only when the activity has no poi_id set. This keeps
            // unlinked activities working by title and makes linked ones robust
            // to title drift (e.g. "Shurijo Castle Park" vs POI "Shuri Castle").
            let act_poi_id = s(a, "poi_id");
            let poi = if !act_poi_id.is_empty() {
                poi_rows.iter().find(|p| s(p, "poi_id") == act_poi_id)
            } else {
                let nt = norm_title(&title);
                poi_rows.iter().find(|p| norm_title(&s(p, "title")) == nt)
            };
            // Coordinate priority: the activity's OWN pin (activities.lat/lon,
            // written by the CLI) > the linked POI's > none. Both halves or neither.
            let own = match (a.get("lat").and_then(json_f64), a.get("lon").and_then(json_f64)) {
                (Some(la), Some(lo)) => Some((la, lo)),
                _ => None,
            };
            let (lat, lon) = match own {
                Some((la, lo)) => (Some(la), Some(lo)),
                None => (
                    poi.and_then(|p| p.get("lat")).and_then(json_f64),
                    poi.and_then(|p| p.get("lon")).and_then(json_f64),
                ),
            };
            let maps_link = match (lat, lon) {
                // Clean coord link — always correct, leave untouched.
                (Some(la), Some(lo)) => format!("https://www.google.com/maps?q={la},{lo}"),
                // No POI coords → search-link fallback. But the title is often a
                // MULTI-LINE blob with an embedded "Google Maps：<url>" tail; encoding
                // the whole blob produces a garbage maps/search/<%0A…nested-url…> link.
                // If the text already carries an embedded maps URL, the inline labeled
                // link (render_activity_text) covers it — emit NO stop search link.
                // Otherwise search on a CLEAN short venue name (first line, trimmed).
                _ if has_embedded_maps_url(&title) => String::new(),
                // The activity is not a geocodable place (a flight line, an
                // airport-process step, a transit instruction, a bare meal label,
                // a bare time) → emit NO search link; render/map.rs renders an
                // empty maps_link as plain text. This mirrors the TS worker, which
                // never search-links a bare title, and the CLI's stop_link_problem
                // guard (rust/crates/travel-cli/src/checks.rs).
                _ if !is_linkable_stop(&title) => String::new(),
                _ => format!(
                    "https://www.google.com/maps/search/{}",
                    crate::render::urlencode(&search_query_from_title(&title))
                ),
            };
            sess.stops.push(Stop {
                title,
                address: poi.map(|p| s(p, "address")).unwrap_or_default(),
                lat,
                lon,
                maps_link,
                cost_estimate: poi.map(|p| i(p, "cost_estimate")).unwrap_or(0),
            });
        }
    }
}

/// Shared numeric-scalar decode (Turso pipeline returns REALs/INTEGERs as JSON
/// strings; accept either shape). Used by the model row-helpers and the router's
/// map-legend loader — do NOT re-roll per call site.
pub(crate) fn json_f64(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}
/// Normalize a title for tolerant POI matching (trim + lowercase).
fn norm_title(t: &str) -> String {
    t.trim().to_lowercase()
}

/// True when the activity title already embeds a Google-Maps URL (the
/// multi-line "…\nGoogle Maps：https://…maps…" pattern). In that case the inline
/// labeled link from render_activity_text already gives the user a map link, so
/// the stop list must NOT also emit a (broken) maps/search/<whole-blob> link.
fn has_embedded_maps_url(title: &str) -> bool {
    let lower = title.to_lowercase();
    let has_url = lower.contains("https://") || lower.contains("http://");
    has_url
        && (lower.contains("maps.google")
            || lower.contains("google.com/maps")
            || lower.contains("/maps/"))
}

/// Derive a short, clean search query from a possibly-multi-line activity title:
/// True when an activity title is plausibly a geocodable PLACE worth a
/// `/maps/search/` link. False for non-places — flight lines, airport-process
/// steps, transit instructions, bare meal labels, bare times — which would
/// otherwise produce garbage pins (`/maps/search/CI120 起飛...`). Mirrors the TS
/// worker (never search-links a bare title) and the CLI's `stop_link_problem`
/// (rust/crates/travel-cli/src/checks.rs). Checks the cleaned venue query, so
/// `晚餐：リウボウ 安里店` (a real venue) still links while bare `晚餐` does not.
fn is_linkable_stop(title: &str) -> bool {
    let first = title
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if first.is_empty() {
        return false;
    }
    // Transit instruction (a leg, not a place): "A → B", "A -> B".
    if first.contains('→') || first.contains("->") {
        return false;
    }
    // Flight line: an airline code (2 letters + 3-4 digits, e.g. CI120) anywhere,
    // or a boarding/departure verb.
    if has_flight_code(first)
        || first.contains("起飛")
        || first.contains("起降")
        || first.contains("登機")
    {
        return false;
    }
    // Airport / travel-process step (not a destination).
    const PROCESS: [&str; 9] = [
        "報到",
        "託運",
        "出境",
        "入境",
        "安檢",
        "航廈",
        "候機",
        "接駁",
        "停車場",
    ];
    if PROCESS.iter().any(|w| first.contains(w)) {
        return false;
    }
    // What would actually be searched: if cleaning leaves nothing (bare meal
    // label, bare time, mode word) it can't geocode.
    let q = search_query_from_title(title);
    let q = q.trim();
    if q.is_empty() {
        return false;
    }
    // Bare meal label with no venue after it ("晚餐", "Lunch") — search_query
    // only strips the prefix when a "：/:" follows, so a lone label survives as
    // the whole query. It can't geocode.
    if is_meal_prefix(q) {
        return false;
    }
    // Bare time ("04:00", "14:30") with nothing place-like after.
    if is_bare_time(q) {
        return false;
    }
    // Mode-only word (port of stop_link_problem MODE_ONLY).
    const MODE_ONLY: [&str; 6] = ["步行", "單軌", "單軌電車", "巴士", "電車", "接駁巴士"];
    if MODE_ONLY.contains(&q) {
        return false;
    }
    true
}

/// True when `s` contains an airline-style code: 2 ASCII letters then 3–4 digits
/// (CI120, BR123, JX1234), as a standalone token at the start of a word.
fn has_flight_code(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // token boundary: start of string or after a space
        let at_boundary = i == 0 || bytes[i - 1] == b' ';
        if at_boundary
            && i + 2 < bytes.len()
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1].is_ascii_alphabetic()
        {
            let digits = bytes[i + 2..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if (3..=4).contains(&digits) {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// True when the trimmed string is JUST a clock time ("4:00", "04:00", "14:30").
fn is_bare_time(s: &str) -> bool {
    let s = s.trim();
    let mut parts = s.split(':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(h), Some(m), None) => {
            !h.is_empty()
                && h.len() <= 2
                && h.bytes().all(|b| b.is_ascii_digit())
                && m.len() == 2
                && m.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

/// take the FIRST line, drop any leading "晚餐：/午餐：/…" meal prefix, and cut a
/// trailing " — …" / "（…）" descriptor so the maps/search query is just the venue.
fn search_query_from_title(title: &str) -> String {
    // First non-empty line only.
    let first_line = title
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    // Drop a leading "<meal label>：" prefix (晚餐：/午餐：/早餐：/Lunch:/Dinner:).
    let after_prefix = match first_line.find(['：', ':']) {
        Some(idx) if idx <= 12 && is_meal_prefix(&first_line[..idx]) => {
            first_line[idx + first_line[idx..].chars().next().map_or(1, |c| c.len_utf8())..].trim()
        }
        _ => first_line,
    };
    // Cut at the first descriptor separator: " — " (em dash) or "（" (full-width paren).
    let mut q = after_prefix;
    if let Some(idx) = q.find(" — ") {
        q = q[..idx].trim_end();
    }
    if let Some(idx) = q.find('（') {
        q = q[..idx].trim_end();
    }
    if let Some(idx) = q.find(" (") {
        q = q[..idx].trim_end();
    }
    q.trim().to_string()
}

/// Recognize a short leading label as a meal prefix to strip (so the venue name
/// — not "晚餐" — becomes the search query). Kept deliberately small/specific.
fn is_meal_prefix(label: &str) -> bool {
    matches!(
        label.trim(),
        "晚餐"
            | "午餐"
            | "早餐"
            | "宵夜"
            | "下午茶"
            | "Lunch"
            | "Dinner"
            | "Breakfast"
            | "Brunch"
            | "lunch"
            | "dinner"
            | "breakfast"
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn localize_places_renames_known_stops_only_variants_included() {
        let seg = |a: &str, b: &str| RouteSegment { from_place: a.into(), to_place: b.into(), ..Default::default() };
        let mut days = vec![Day {
            route_segments: vec![seg("Kyoto", "Ohara")],
            variants: vec![Day { route_segments: vec![seg("Ohara", "Kyoto")], ..Default::default() }],
            ..Default::default()
        }];
        let names = [("Kyoto".to_string(), "京都站".to_string())].into_iter().collect();
        localize_places(&mut days, &names);
        assert_eq!(days[0].route_segments[0], seg("京都站", "Ohara"));
        assert_eq!(days[0].variants[0].route_segments[0], seg("Ohara", "京都站"));
    }

    fn row(pairs: &[(&str, Value)]) -> Row {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn plan_documents_decodes_sha256() {
        let documents = plan_documents(
            &[row(&[
                ("doc_key", json!("flight")),
                ("kind", json!("flight_eticket")),
                ("label", json!("Flight e-ticket")),
                ("label_zh", json!("電子機票")),
                ("sort_order", json!(0)),
                ("r2_key", json!("p-1/doc-flight.pdf")),
                ("sha256", json!("0123456789abcdef0123456789abcdef")),
            ])],
            &[],
        );
        assert_eq!(documents.len(), 1);
        assert_eq!(documents[0].sha256, "0123456789abcdef0123456789abcdef");
        assert_eq!(documents[0].r2_key, "p-1/doc-flight.pdf");
    }

    #[test]
    fn noon_meal_is_not_dropped() {
        let acts = vec![row(&[
            ("session_type", json!("noon")),
            ("title", json!("Makishi Market")),
        ])];
        let meals = vec![row(&[
            ("session_type", json!("noon")),
            ("meal", json!("Lunch: Makishi")),
            ("source", json!("confirmed")),
        ])];
        let sessions = build_sessions(&acts, &meals);
        assert_eq!(sessions.len(), 4);
        let noon = sessions.iter().find(|s| s.session_type == "noon").unwrap();
        assert_eq!(noon.activities.len(), 1);
        assert_eq!(noon.activities[0].title, "Makishi Market".to_string());
        assert_eq!(
            noon.meals,
            vec![Meal {
                text: "Lunch: Makishi".to_string(),
                source: "confirmed".to_string(),
                ..Default::default()
            }]
        );
    }

    #[test]
    fn always_four_sessions_in_order() {
        let sessions = build_sessions(&[], &[]);
        let order: Vec<_> = sessions.iter().map(|s| s.session_type.as_str()).collect();
        assert_eq!(order, vec!["morning", "noon", "afternoon", "evening"]);
    }

    #[test]
    fn stop_gets_maps_link_from_poi_latlon() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("Naminoue Shrine")),
        ])];
        let pois = vec![row(&[
            ("title", json!("Naminoue Shrine")),
            ("lat", json!("26.2156")),
            ("lon", json!("127.6691")),
            ("address", json!("Naha")),
        ])];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "morning")
            .unwrap()
            .stops[0];
        assert_eq!(
            m.maps_link,
            "https://www.google.com/maps?q=26.2156,127.6691"
        );
        assert_eq!(m.address, "Naha");
    }

    #[test]
    fn build_sessions_fills_notes_and_requested_by() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("Cafe")),
            ("notes", json!("hours 9-17")),
            ("requested_by", json!("Ping")),
        ])];
        let sessions = build_sessions(&acts, &[]);
        let a = &sessions[0].activities[0];
        assert_eq!(a.notes, "hours 9-17");
        assert_eq!(a.requested_by, "Ping");
    }

    #[test]
    fn activity_own_latlon_beats_poi_latlon() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("Naminoue Shrine")),
            ("lat", json!("26.1000")),
            ("lon", json!("127.1000")),
        ])];
        let pois = vec![row(&[
            ("title", json!("Naminoue Shrine")),
            ("lat", json!("26.2156")),
            ("lon", json!("127.6691")),
        ])];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions[0].stops[0];
        assert_eq!(m.maps_link, "https://www.google.com/maps?q=26.1,127.1");
        assert_eq!((m.lat, m.lon), (Some(26.1), Some(127.1)));
    }

    #[test]
    fn activity_latlon_alone_gives_coord_link_and_half_pin_is_ignored() {
        let acts = vec![
            row(&[("session_type", json!("morning")), ("title", json!("Pin Only")), ("lat", json!(25.0)), ("lon", json!(121.5))]),
            row(&[("session_type", json!("noon")), ("title", json!("Half Pin")), ("lat", json!(25.0)), ("lon", Value::Null)]),
        ];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &[]);
        assert_eq!(sessions[0].stops[0].maps_link, "https://www.google.com/maps?q=25,121.5");
        assert!(sessions[1].stops[0].lat.is_none());
        assert!(sessions[1].stops[0].maps_link.contains("/maps/search/"));
    }

    #[test]
    fn stop_without_poi_falls_back_to_search_link() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("Mystery Spot")),
        ])];
        let pois: Vec<Row> = vec![]; // no matching POI
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "morning")
            .unwrap()
            .stops[0];
        assert!(m.maps_link.contains("/maps/search/"));
        assert!(m.lat.is_none() && m.lon.is_none());
    }

    // The okinawa bug: an activity with a MULTI-LINE title carrying an embedded
    // maps URL must NOT produce a maps/search/<whole-blob> link (which contained
    // %0A for the newline and a nested https%3A for the embedded URL). The inline
    // labeled link from render_activity_text covers it instead → no stop link.
    #[test]
    fn stop_with_embedded_maps_url_emits_no_search_link() {
        let blob =
            "晚餐：ステーキ88 — 牧志駅步行5分\nGoogle Maps：https://www.google.com/maps/search/abc";
        let acts = vec![row(&[
            ("session_type", json!("evening")),
            ("title", json!(blob)),
        ])];
        let pois: Vec<Row> = vec![]; // no POI coords → would otherwise fall back to search
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "evening")
            .unwrap()
            .stops[0];
        assert_eq!(
            m.maps_link, "",
            "embedded-URL stop must suppress the broken search fallback"
        );
        assert!(!m.maps_link.contains("%0A"));
        assert!(!m.maps_link.contains("https%3A"));
    }

    // A multi-line title WITHOUT an embedded maps URL still gets a search link,
    // but on a CLEAN short venue name (first line, meal-prefix + descriptor cut)
    // — never the whole blob with %0A.
    #[test]
    fn stop_search_query_is_clean_first_line() {
        let blob = "晚餐：安里家（アグー豚しゃぶ）— 飯店步行5分\n營業：週五 17:00–23:00";
        let acts = vec![row(&[
            ("session_type", json!("evening")),
            ("title", json!(blob)),
        ])];
        let pois: Vec<Row> = vec![];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "evening")
            .unwrap()
            .stops[0];
        assert!(
            m.maps_link.contains("/maps/search/"),
            "got: {}",
            m.maps_link
        );
        assert!(
            !m.maps_link.contains("%0A"),
            "no newline in query, got: {}",
            m.maps_link
        );
        // The meal prefix "晚餐" and the descriptor/2nd line are gone; venue remains.
        assert!(
            !m.maps_link.contains("%E6%99%9A%E9%A4%90"),
            "meal prefix 晚餐 stripped, got: {}",
            m.maps_link
        );
        let decoded = m.maps_link.replace("/maps/search/", "");
        assert!(
            !decoded.contains("E7%87%9F%E6%A5%AD"),
            "2nd line 營業 dropped, got: {}",
            m.maps_link
        );
    }

    #[test]
    fn search_query_helper_strips_meal_prefix_and_descriptor() {
        assert_eq!(
            super::search_query_from_title("晚餐：安里家（アグー）— 飯店步行5分"),
            "安里家"
        );
        assert_eq!(
            super::search_query_from_title("首里そば\nLine2"),
            "首里そば"
        );
        assert_eq!(
            super::search_query_from_title("Lunch: Makishi Market — open till 5"),
            "Makishi Market"
        );
        assert_eq!(super::search_query_from_title("Plain Venue"), "Plain Venue");
    }

    #[test]
    fn is_linkable_stop_rejects_non_places_keeps_venues() {
        use super::is_linkable_stop as ok;
        // Real okinawa-2026 day-1 NON-places (must NOT link):
        assert!(!ok("CI120 起飛 TPE T2 08:00 → OKA T1 10:45"), "flight line");
        assert!(
            !ok("T2 報到、託運、出境安檢（建議起飛前2.5–3小時抵達）"),
            "airport process"
        );
        assert!(
            !ok("停車場接駁巴士 → 桃園機場第二航廈（T2，約10–15分）"),
            "transit instruction"
        );
        assert!(!ok("晚餐"), "bare meal label");
        assert!(!ok("04:00"), "bare time");
        assert!(
            !ok("04:00 自家出發開車：紅樹林 → 大園出國停車場第三停車場"),
            "instruction w/ arrow"
        );
        assert!(!ok("步行"), "mode-only word");
        assert!(!ok("接駁巴士"), "mode-only word");
        // Real places / venues (must STILL link):
        assert!(ok("首里城公園"), "real place");
        assert!(ok("晚餐：リウボウ 安里店"), "meal prefix + real venue");
        assert!(ok("識名園"), "real place");
        assert!(
            ok("HOTEL AZAT NAHA"),
            "hotel — letters but no flight-code digit pattern"
        );
        assert!(ok("Makishi Market"), "english venue");
    }
    #[test]
    fn flight_code_and_bare_time_helpers() {
        assert!(super::has_flight_code("CI120 起飛"));
        assert!(super::has_flight_code("foo BR1234 bar"));
        assert!(!super::has_flight_code("HOTEL AZAT NAHA")); // letters, no NN+digits token
        assert!(!super::has_flight_code("T2 報到"));
        assert!(super::is_bare_time("04:00"));
        assert!(super::is_bare_time("14:30"));
        assert!(!super::is_bare_time("首里城"));
        assert!(!super::is_bare_time("04:00 出發")); // has more than the time
    }

    #[test]
    fn has_embedded_maps_url_detects_google_maps() {
        assert!(super::has_embedded_maps_url(
            "foo\nGoogle Maps：https://www.google.com/maps/search/x"
        ));
        assert!(super::has_embedded_maps_url(
            "導航：https://maps.google.com/?q=1,2"
        ));
        assert!(!super::has_embedded_maps_url("just a venue name"));
        assert!(!super::has_embedded_maps_url("see https://example.com/foo")); // url but not maps
    }

    #[test]
    fn variant_rows_attach_to_main_day() {
        let plan_rows = vec![row(&[
            ("plan_id", json!("kyoto-2026")),
            ("display_name", json!("Kyoto")),
            ("start_date", json!("2026-11-14")),
            ("end_date", json!("2026-11-15")),
        ])];
        let day_rows = vec![
            row(&[
                ("day_number", json!("1")),
                ("date", json!("2026-11-14")),
                ("theme", json!("Main day")),
            ]),
            row(&[("day_number", json!(2)), ("date", json!("2026-11-15"))]),
            row(&[
                ("day_number", json!("3")),
                ("date", json!("2026-11-14")),
                ("theme", json!("Variant day")),
                ("variant_of", json!("1")),
                ("variant_label", json!("Sunny-day plan")),
                ("variant_label_zh", json!("晴天方案")),
            ]),
        ];
        let session_rows = vec![row(&[
            ("day_number", json!("3")),
            ("session_type", json!("morning")),
            ("focus_zh", json!(" variant focus ")),
            ("transit_notes_zh", json!("variant transit")),
        ])];
        let activity_rows = vec![row(&[
            ("day_number", json!("3")),
            ("session_type", json!("noon")),
            ("title", json!("Variant activity")),
        ])];
        let meal_rows = vec![row(&[
            ("day_number", json!("3")),
            ("session_type", json!("noon")),
            ("meal", json!("Variant lunch")),
            ("source", json!("confirmed")),
        ])];
        let route_rows = vec![row(&[
            ("day_number", json!("3")),
            ("from_place", json!("Kyoto Station")),
            ("to_place", json!("Ohara")),
            ("mode", json!("driving")),
            ("duration_min", json!("45")),
        ])];
        let landmark_rows = vec![row(&[
            ("day_number", json!("3")),
            ("landmark", json!("Sanzen-in")),
        ])];
        let plan = assemble(
            &plan_rows,
            &day_rows,
            &session_rows,
            &activity_rows,
            &meal_rows,
            &[],
            &[],
            &[],
            &[],
            &route_rows,
            &[],
            &[],
            &[],
            &[],
            &landmark_rows,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
        );
        assert_eq!(
            plan.days.iter().map(|d| d.day_number).collect::<Vec<_>>(),
            [1, 2]
        );
        assert!(plan.days[1].variants.is_empty());
        assert_eq!(plan.days[0].variants.len(), 1);
        let variant = &plan.days[0].variants[0];
        assert_eq!(variant.day_number, 3);
        assert_eq!(variant.variant_of, Some(1));
        assert_eq!(variant.variant_label, "Sunny-day plan");
        assert_eq!(variant.variant_label_zh, "晴天方案");
        assert_eq!(variant.theme, "Variant day");
        let morning = &variant.sessions[0];
        assert_eq!(morning.focus_zh, " variant focus ");
        assert_eq!(morning.transit_zh, "variant transit");
        let noon = &variant.sessions[1];
        assert_eq!(noon.activities[0].title, "Variant activity");
        assert_eq!(noon.meals[0].text, "Variant lunch");
        assert_eq!(variant.route_segments[0].to_place, "Ohara");
        assert_eq!(variant.landmarks, ["Sanzen-in"]);
    }

    #[test]
    fn assemble_attaches_route_segments() {
        let plan_rows = vec![row(&[
            ("plan_id", json!("okinawa-2026")),
            ("display_name", json!("Okinawa")),
            ("start_date", json!("2026-06-12")),
            ("end_date", json!("2026-06-16")),
        ])];
        let day_rows = vec![row(&[
            ("day_number", json!("2")),
            ("date", json!("2026-06-13")),
        ])];
        let route_rows = vec![
            row(&[
                ("day_number", json!("2")),
                ("from_place", json!("Hotel")),
                ("to_place", json!("Naminoue")),
                ("mode", json!("driving")),
                ("duration_min", json!("12")),
                ("notes", json!("")),
                ("start_time", json!("09:00")),
            ]),
            row(&[
                ("day_number", json!("1")),
                ("from_place", json!("Airport")),
                ("to_place", json!("Hotel")),
                ("mode", json!("transit")),
                ("duration_min", json!("30")),
                ("notes", json!("")),
                ("start_time", json!("")),
            ]),
        ];
        let plan = assemble(
            &plan_rows,
            &day_rows,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &route_rows,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
                    &[],
            &[],
        );
        let day = plan.days.iter().find(|d| d.day_number == 2).unwrap();
        assert_eq!(day.route_segments.len(), 1);
        let seg = &day.route_segments[0];
        assert_eq!(seg.from_place, "Hotel");
        assert_eq!(seg.to_place, "Naminoue");
        assert_eq!(seg.mode, "driving");
        assert_eq!(seg.duration_min, 12);
    }

    #[test]
    fn assemble_reads_the_fit_booked_marker() {
        let fit = |source: &str, booked: &str| {
            row(&[
                ("source_id", json!(source)),
                ("is_selected", json!("0")),
                ("is_fit", json!("1")),
                ("fit_booked", json!(booked)),
            ])
        };
        // The selection half carries fit_booked '0'; it never becomes a FitOffer.
        let selected = row(&[
            ("source_id", json!("liontravel")),
            ("is_selected", json!("1")),
            ("is_fit", json!("0")),
            ("fit_booked", json!("0")),
        ]);
        let offers = vec![selected, fit("liontravel", "1"), fit("lifetour", "0")];
        let plan = assemble(
            &[], &[], &[], &[], &[], &[], &[], &[], &[], &[], &[], &[], &offers, &[], &[], &[],
            &[], &[], &[], &[], &[], &[], &[],
        );
        assert_eq!(plan.fit_offers.len(), 2);
        assert!(plan.fit_offers[0].booked);
        assert!(!plan.fit_offers[1].booked);
        assert_eq!(plan.offer.as_ref().map(|o| o.source_id.as_str()), Some("liontravel"));
    }

    #[test]
    fn attach_weather_providers_resolves_day_then_session_source() {
        let provs = vec![row(&[
            ("provider_id", json!("open_meteo")),
            ("name_zh", json!("Open-Meteo")),
            ("name_en", json!("Open-Meteo")),
            ("attribution_url", json!("https://open-meteo.com/")),
            ("license", json!("CC BY 4.0")),
        ])];
        let sess = vec![row(&[("day_number", json!("2")), ("source", json!("open_meteo"))])];
        let mut days = vec![
            Day { day_number: 1, weather_source_id: "open_meteo".into(), ..Default::default() },
            Day { day_number: 2, ..Default::default() }, // id only via session row
            Day { day_number: 3, weather_source_id: "unknown_src".into(), ..Default::default() },
            Day { day_number: 4, ..Default::default() },
        ];
        attach_weather_providers(&mut days, &provs, &sess);
        assert_eq!(days[0].weather_provider.as_ref().unwrap().license, "CC BY 4.0");
        assert_eq!(days[1].weather_provider.as_ref().unwrap().provider_id, "open_meteo");
        assert!(days[2].weather_provider.is_none(), "unknown id renders nothing");
        assert!(days[3].weather_provider.is_none());
    }

    #[test]
    fn assemble_populates_weather_detail_from_day_row() {
        let plan_rows = vec![row(&[
            ("plan_id", json!("okinawa-2026")),
            ("display_name", json!("Okinawa")),
            ("start_date", json!("2026-06-12")),
            ("end_date", json!("2026-06-16")),
        ])];
        // Turso returns REALs as strings — assert we parse those.
        let day_rows = vec![row(&[
            ("day_number", json!("2")),
            ("date", json!("2026-06-13")),
            ("weather_code", json!("63")),
            ("temp_low_c", json!("26.4")),
            ("temp_high_c", json!("30.1")),
            ("precipitation_pct", json!("73")),
            ("feels_like_low_c", json!("28.0")),
            ("feels_like_high_c", json!("34.2")),
        ])];
        let plan = assemble(
            &plan_rows,
            &day_rows,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
                    &[],
            &[],
        );
        let day = plan.days.iter().find(|d| d.day_number == 2).unwrap();
        assert_eq!(day.weather_code, Some(63));
        assert_eq!(day.temp_low_c, Some(26.4));
        assert_eq!(day.temp_high_c, Some(30.1));
        assert_eq!(day.precipitation_pct, Some(73.0));
        assert_eq!(day.feels_like_low_c, Some(28.0));
        assert_eq!(day.feels_like_high_c, Some(34.2));
    }

    #[test]
    fn assemble_weather_detail_is_none_when_absent() {
        let plan_rows = vec![row(&[
            ("plan_id", json!("okinawa-2026")),
            ("display_name", json!("Okinawa")),
            ("start_date", json!("2026-06-12")),
            ("end_date", json!("2026-06-16")),
        ])];
        let day_rows = vec![row(&[
            ("day_number", json!("1")),
            ("date", json!("2026-06-12")),
        ])];
        let plan = assemble(
            &plan_rows,
            &day_rows,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
                    &[],
            &[],
        );
        let day = plan.days.iter().find(|d| d.day_number == 1).unwrap();
        assert_eq!(day.weather_code, None);
        assert_eq!(day.temp_low_c, None);
        assert_eq!(day.precipitation_pct, None);
        assert_eq!(day.feels_like_high_c, None);
    }

    #[test]
    fn stop_carries_poi_cost_estimate() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("Shuri Castle")),
        ])];
        let pois = vec![row(&[
            ("title", json!("Shuri Castle")),
            ("lat", json!("26.2")),
            ("lon", json!("127.7")),
            ("cost_estimate", json!("400")),
        ])];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "morning")
            .unwrap()
            .stops[0];
        assert_eq!(m.cost_estimate, 400);
    }

    #[test]
    fn stop_cost_estimate_defaults_zero_without_poi() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("Free Beach")),
        ])];
        let pois: Vec<Row> = vec![];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "morning")
            .unwrap()
            .stops[0];
        assert_eq!(m.cost_estimate, 0);
    }

    #[test]
    fn poi_match_tolerates_whitespace_and_case() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("  Naminoue SHRINE ")),
        ])];
        let pois = vec![row(&[
            ("title", json!("Naminoue Shrine")),
            ("lat", json!("26.2")),
            ("lon", json!("127.6")),
        ])];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "morning")
            .unwrap()
            .stops[0];
        assert_eq!(m.maps_link, "https://www.google.com/maps?q=26.2,127.6");
    }

    // The core fix: an activity carrying poi_id matches the POI by ID and gets
    // its ¥400 price + pin EVEN THOUGH its title diverges from the POI title.
    #[test]
    fn stop_matches_poi_by_id_despite_title_drift() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            // Title intentionally != POI title (the Shuri gap).
            (
                "title",
                json!("Shurijo Castle Park (首里城公園) — reconstruction grounds"),
            ),
            ("poi_id", json!("shuri_castle")),
        ])];
        let pois = vec![row(&[
            ("poi_id", json!("shuri_castle")),
            ("title", json!("Shuri Castle (首里城)")),
            ("lat", json!("26.217")),
            ("lon", json!("127.719")),
            ("cost_estimate", json!("400")),
        ])];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "morning")
            .unwrap()
            .stops[0];
        assert_eq!(
            m.cost_estimate, 400,
            "linked activity must inherit the POI price by id"
        );
        assert_eq!(m.maps_link, "https://www.google.com/maps?q=26.217,127.719");
    }

    // An activity with NO poi_id still matches by normalized title (fallback).
    #[test]
    fn stop_without_poi_id_falls_back_to_title_match() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("Naminoue Shrine")),
            // poi_id absent (NULL) → title fallback path.
        ])];
        let pois = vec![row(&[
            ("poi_id", json!("naminoue")),
            ("title", json!("Naminoue Shrine")),
            ("cost_estimate", json!("0")),
            ("address", json!("Naha")),
        ])];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "morning")
            .unwrap()
            .stops[0];
        assert_eq!(
            m.address, "Naha",
            "unlinked activity still matches by title"
        );
    }

    // build_sessions populates the full Activity (title + booking fields), not
    // just a title string — pending-alert rendering (feature #3) reads these.
    #[test]
    fn build_sessions_populates_activity_booking_fields() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("Churaumi Aquarium")),
            ("booking_status", json!("pending")),
            ("book_by", json!("2026-05-01")),
            ("booking_url", json!("https://book.example/churaumi")),
        ])];
        let sessions = build_sessions(&acts, &[]);
        let m = sessions
            .iter()
            .find(|s| s.session_type == "morning")
            .unwrap();
        assert_eq!(m.activities.len(), 1);
        let a = &m.activities[0];
        assert_eq!(a.title, "Churaumi Aquarium");
        assert_eq!(a.booking_status, "pending");
        assert_eq!(a.book_by, "2026-05-01");
        assert_eq!(a.booking_url, "https://book.example/churaumi");
    }

    // Activity booking fields default to empty strings when columns are absent.
    #[test]
    fn build_sessions_activity_defaults_empty_when_columns_absent() {
        let acts = vec![row(&[
            ("session_type", json!("noon")),
            ("title", json!("Free walk")),
        ])];
        let sessions = build_sessions(&acts, &[]);
        let a = &sessions
            .iter()
            .find(|s| s.session_type == "noon")
            .unwrap()
            .activities[0];
        assert_eq!(a.title, "Free walk");
        assert_eq!(a.booking_status, "");
        assert_eq!(a.book_by, "");
        assert_eq!(a.booking_url, "");
    }

    // ---- transit cheat-sheet assembly (feature #4) ----
    #[test]
    fn assemble_populates_transit_station_and_key_lines() {
        let plan_rows = vec![row(&[
            ("plan_id", json!("okinawa-2026")),
            ("display_name", json!("Okinawa")),
            ("start_date", json!("2026-06-12")),
            ("end_date", json!("2026-06-16")),
        ])];
        let itin_meta = vec![row(&[
            ("transit_hotel_station", json!("Asato Station")),
            ("transit_hotel_station_zh", json!("安里站")),
        ])];
        let key_lines = vec![
            row(&[
                ("destination", json!("okinawa_2026")),
                ("lang", json!("en")),
                ("line", json!("Yui Rail: airport - Asato")),
            ]),
            row(&[
                ("destination", json!("okinawa_2026")),
                ("lang", json!("zh")),
                ("line", json!("單軌電車：機場－安里")),
            ]),
        ];
        let plan = assemble(
            &plan_rows,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &key_lines,
            &itin_meta,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
                    &[],
            &[],
        );
        assert_eq!(plan.transit_hotel_station, "Asato Station");
        assert_eq!(plan.transit_hotel_station_zh, "安里站");
        assert_eq!(plan.transit_key_lines.len(), 2);
        assert_eq!(
            plan.transit_key_lines[0],
            (
                "okinawa_2026".into(),
                "en".into(),
                "Yui Rail: airport - Asato".into()
            )
        );
        assert_eq!(plan.transit_key_lines[1].1, "zh");
    }

    // No itinerary_metadata + no key lines → empty transit fields.
    #[test]
    fn assemble_transit_empty_when_absent() {
        let plan_rows = vec![row(&[
            ("plan_id", json!("okinawa-2026")),
            ("display_name", json!("Okinawa")),
            ("start_date", json!("2026-06-12")),
            ("end_date", json!("2026-06-16")),
        ])];
        let plan = assemble(
            &plan_rows,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
                    &[],
            &[],
        );
        assert_eq!(plan.transit_hotel_station, "");
        assert_eq!(plan.transit_hotel_station_zh, "");
        assert!(plan.transit_key_lines.is_empty());
    }

    // A wrong poi_id must NOT silently fall back to a title match — the id is
    // authoritative once set (avoids attaching the wrong price).
    #[test]
    fn stop_with_poi_id_does_not_fall_back_to_title() {
        let acts = vec![row(&[
            ("session_type", json!("morning")),
            ("title", json!("Naminoue Shrine")),
            ("poi_id", json!("does_not_exist")),
        ])];
        let pois = vec![row(&[
            ("poi_id", json!("naminoue")),
            ("title", json!("Naminoue Shrine")),
            ("cost_estimate", json!("999")),
        ])];
        let mut sessions = build_sessions(&acts, &[]);
        super::attach_stops(&mut sessions, &acts, &pois);
        let m = &sessions
            .iter()
            .find(|s| s.session_type == "morning")
            .unwrap()
            .stops[0];
        assert_eq!(
            m.cost_estimate, 0,
            "an unmatched poi_id must not borrow the title-match price"
        );
    }

    #[test]
    fn domestic_stay_prefers_payload_halves_over_title_split() {
        // A hotel name with a space: the payload says where it ends.
        let st = domestic_stay(&row(&[
            ("title", json!("Grand Hotel Family")),
            ("payload_hotel", json!("Grand Hotel")),
            ("payload_room", json!("Family")),
        ]));
        assert_eq!((st.hotel_name.as_str(), st.room_type.as_str(), st.from_payload), ("Grand Hotel", "Family", true));
        // Legacy row without payload: first-space split, flagged as such.
        let st = domestic_stay(&row(&[("title", json!("海論 海景雙人房"))]));
        assert_eq!((st.hotel_name.as_str(), st.room_type.as_str(), st.from_payload), ("海論", "海景雙人房", false));
    }

    // Candidate gallery child rows join by accommodation_id (not hotel name) and
    // keep their sort_order; link_url flows through.
    #[test]
    fn assemble_attaches_candidate_gallery_by_id() {
        let candidate_rows = vec![
            row(&[
                ("id", json!("acc_a")),
                ("hotel_name", json!("海論")),
                ("room_type", json!("海景雙人房")),
                ("price_twd", json!("5200")),
                ("booking_url", json!("https://example.com/rooms")),
            ]),
            row(&[
                ("id", json!("acc_b")),
                ("hotel_name", json!("CHLIV")),
                ("room_type", json!("海景雙人房")),
                ("price_twd", json!("7200")),
            ]),
        ];
        let gallery_rows = vec![
            row(&[
                ("accommodation_id", json!("acc_a")),
                ("image_url", json!("https://example.com/quad.webp")),
                ("label", json!("海景高級四人房")),
            ]),
            row(&[
                ("accommodation_id", json!("acc_a")),
                ("image_url", json!("https://example.com/common.webp")),
                ("label", json!("公區")),
            ]),
            row(&[
                ("accommodation_id", json!("acc_b")),
                ("image_url", json!("https://example.com/cafe.webp")),
                ("label", json!("店內")),
            ]),
        ];
        let plan = assemble(
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &candidate_rows,
            &[],
            &gallery_rows,
            &[],
                    &[],
            &[],
        );
        assert_eq!(plan.candidates.len(), 2);
        let a = &plan.candidates[0];
        assert_eq!(a.id, "acc_a");
        assert_eq!(a.link_url, "https://example.com/rooms");
        assert_eq!(a.images.len(), 2);
        assert_eq!(a.images[0].label, "海景高級四人房");
        assert_eq!(a.images[1].image_url, "https://example.com/common.webp");
        let b = &plan.candidates[1];
        assert_eq!(b.images.len(), 1);
        assert_eq!(b.images[0].label, "店內");
        assert!(b.link_url.is_empty());
    }

    // Clothing items join their band by tip_id and keep the query's sort_order;
    // a band with no item rows gets none, an orphan item row attaches nowhere.
    #[test]
    fn clothing_tips_attach_items_by_tip_id() {
        let bands = vec![
            row(&[
                ("tip_id", json!("cold")),
                ("kind", json!("temp_low_max")),
                ("threshold", json!("5.0")),
                ("text_zh", json!("🧥 冷")),
                ("text_en", json!("🧥 Cold")),
            ]),
            row(&[
                ("tip_id", json!("hot")),
                ("kind", json!("temp_else")),
                ("threshold", Value::Null),
                ("text_zh", json!("☀️ 熱")),
                ("text_en", json!("☀️ Hot")),
            ]),
        ];
        let item = |tip: &str, n: i64, zh: &str, en: &str| {
            row(&[
                ("tip_id", json!(tip)),
                ("sort_order", json!(n.to_string())),
                ("item_zh", json!(zh)),
                ("item_en", json!(en)),
            ])
        };
        let items = vec![
            item("cold", 1, "圍巾", "Scarf"),
            item("cold", 2, "手套", "Gloves"),
            item("gone", 1, "孤兒", "Orphan"),
        ];
        let tips = clothing_tips(&bands, &items);
        assert_eq!(tips.len(), 2);
        assert_eq!(tips[0].tip_id, "cold");
        assert_eq!(tips[0].threshold, Some(5.0));
        assert_eq!(
            tips[0].items,
            vec![
                ClothingItem { zh: "圍巾".into(), en: "Scarf".into() },
                ClothingItem { zh: "手套".into(), en: "Gloves".into() },
            ]
        );
        assert_eq!(tips[1].threshold, None);
        assert!(tips[1].items.is_empty());
        assert!(clothing_tips(&bands, &[]).iter().all(|t| t.items.is_empty()));
    }
}
