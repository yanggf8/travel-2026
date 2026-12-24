//! Request router: path match → auth gate → plan load → render.
//! Auth runs BEFORE any Turso read (per spec §5). The /map/* route is the only
//! exception — it's a pure R2 passthrough with no auth (map images are low-stakes
//! and the page already links to them; gating them would just add latency).

use crate::{auth, d1_compare, model, notes, render, sw, turso, tzfmt};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::HashMap;
use worker::*;
use worker_github_oauth::{self as gho, CallbackOutcome, OauthConfig};

type HmacSha256 = Hmac<Sha256>;

/// The request's own origin (https://host[:port]). Deriving it per request — instead of
/// a fixed PUBLIC_ORIGIN secret — lets the worker serve every host it's deployed to
/// (workers.dev + custom domain): the OAuth callback stays symmetric with the
/// host-scoped state cookie (each origin registered on the GitHub OAuth App), and
/// copied share links point at the host the owner is actually on.
fn request_origin(url: &url::Url) -> String {
    url.origin().ascii_serialization()
}

/// 1×1 transparent PNG — returned when an R2 map image is missing, so the
/// browser never shows a broken-image icon. The IDAT is a zlib STORED block
/// (no compression), so `placeholder_png_decodes` can check every byte —
/// chunk CRCs, block lengths, adler32 — without a PNG/zlib dependency.
const PLACEHOLDER_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, // PNG signature
    0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, // IHDR chunk len=13
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1×1
    0x08, 0x06, 0x00, 0x00, 0x00, // 8-bit RGBA, deflate, filter 0, no interlace
    0x1f, 0x15, 0xc4, 0x89, // CRC IHDR
    0x00, 0x00, 0x00, 0x10, 0x49, 0x44, 0x41, 0x54, // IDAT chunk len=16
    0x78, 0x01, // zlib header
    0x01, 0x05, 0x00, 0xfa, 0xff, // final stored block, LEN=5, NLEN=!5
    0x00, 0x00, 0x00, 0x00, 0x00, // filter byte 0 + one transparent RGBA pixel
    0x00, 0x05, 0x00, 0x01, // adler32 of the 5 raw bytes
    0x64, 0x78, 0x95, 0x38, // CRC IDAT
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, // IEND len=0
    0xae, 0x42, 0x60, 0x82, // CRC IEND
];

pub async fn handle(mut req: Request, env: Env) -> Result<Response> {
    let url = req.url()?;
    let path = url.path().to_string();
    let query: HashMap<String, String> = url
        .query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();

    // /map/<plan>/<file>.png → R2 MAPS bucket passthrough (no auth; low-stakes asset).
    if let Some(rest) = path.strip_prefix("/map/") {
        let bucket = env.bucket("MAPS")?;
        if let Some(obj) = bucket.get(rest).execute().await? {
            if let Some(body) = obj.body() {
                let bytes = body.bytes().await?;
                // Garbage 1-byte captures and tiny stubs are NOT real maps — fall through
                // to the valid 66-byte placeholder so clients never get image/png junk.
                if render::map::is_valid_map_png(&bytes) {
                    let h = Headers::new();
                    h.set("Content-Type", "image/png")?;
                    h.set("Cache-Control", "public, max-age=86400")?;
                    return Ok(Response::from_bytes(bytes)?.with_headers(h));
                }
            }
        }
        // R2 miss, no body, or invalid/garbage PNG → placeholder, not a broken-image icon.
        return serve_placeholder();
    }

    // /sw.js — the offline service worker (same-origin; the one approved
    // exception to the single-inline-script rule, Yang 2026-11-17). No auth, no
    // Turso read: the script is a compiled-in string with the miss-page text
    // filled from i18n. Rollback (plan Task 7 Step 4) is serving
    // sw::KILL_SWITCH here instead and redeploying — no feature flag.
    if path == "/sw.js" {
        let h = Headers::new();
        for (k, v) in sw::sw_headers() {
            h.set(k, v)?;
        }
        return Ok(Response::from_bytes(sw::script().into_bytes())?.with_headers(h));
    }

    let public_origin = request_origin(&url);
    let cfg = OauthConfig {
        callback_url: format!("{public_origin}/auth/callback"),
        user_agent: "trip-dashboard-rs".into(),
        cookie_prefix: "td".into(),
    };
    let lang = if query.get("lang").map(|s| s.as_str()) == Some("en") {
        "en"
    } else {
        "zh"
    };

    // OAuth routes — no Turso read.
    match path.as_str() {
        "/auth/login" => {
            let next = url
                .query_pairs()
                .find(|(k, _)| k == "next")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_else(|| "/".into());
            return gho::start_login(&env, &cfg, &next);
        }
        "/auth/callback" => {
            return match gho::callback(&req, &env, &cfg, &url).await? {
                CallbackOutcome::Authorized(r) => Ok(r),
                CallbackOutcome::BadState(r) => {
                    // 403s (expired/replayed state, failed token exchange or user
                    // fetch) get a styled retry page; the crate's 500 ("auth not
                    // configured") passes through unchanged.
                    if r.status_code() == 403 {
                        Ok(html_no_store(render::auth::oauth_retry_page(lang))?
                            .with_status(403))
                    } else {
                        Ok(r)
                    }
                }
                CallbackOutcome::Denied { login, .. } => Ok(html_no_store(
                    render::auth::not_authorized_page(&login, lang),
                )?
                .with_status(403)),
            };
        }
        "/auth/logout" => return gho::logout(&cfg),
        _ => {}
    }

    // All other routes: load secrets and resolve owner session before any
    // owner-only mutation route is allowed to use the write Turso token.
    let turso_url = env.secret("TURSO_URL")?.to_string();
    let turso_token = env.secret("TURSO_TOKEN")?.to_string(); // READ token
    let secret = env
        .secret("SESSION_SECRET")
        .map(|s| s.to_string())
        .unwrap_or_default();
    let pairs = gho::allowed_pairs(&env);
    let session_cookie = gho::read_cookie(&req, &cfg.session_cookie());
    let session_login = session_cookie
        .as_deref()
        .and_then(|c| gho::verify_session_any(&secret, &pairs, c));
    let is_owner_session = session_login.is_some();

    // /diag/d1-compare — D1 read-mirror pilot (Phase G, compare-only). Owner-only; 404 unless the
    // pilot is explicitly enabled AND a MIRROR_DB D1 binding exists, so a normal deploy is unaffected.
    // Reads the same tables from Turso + D1 and returns a plain-text delta. Never serves from D1.
    if path == "/diag/d1-compare" {
        if !is_owner_session {
            return Response::error("Forbidden", 403);
        }
        if !d1_compare::enabled(&env) {
            return Response::error("D1 compare pilot not enabled", 404);
        }
        let report = d1_compare::compare(&env, &turso_url, &turso_token).await;
        let h = Headers::new();
        h.set("Content-Type", "text/plain; charset=utf-8")?;
        h.set("Cache-Control", "private, no-store")?;
        return Ok(Response::ok(report)?.with_headers(h));
    }

    if path == "/grants/create"
        || path == "/grants/deactivate"
        || path == "/grants/deactivate-batch"
    {
        // Owner-session (403) and method (405) gate. These two checks need a live
        // `Method`/session, so they're covered by the deploy smoke + `curl` spot-checks,
        // not unit tests. The slug/CSRF/token/dispatch outcomes ARE unit-tested via
        // `decide_grant_post`.
        if !is_owner_session {
            return Response::error("Forbidden", 403);
        }
        if req.method() != Method::Post {
            return Response::error("Method not allowed", 405);
        }
        let write_token = env.secret("TURSO_WRITE_TOKEN")?.to_string();
        let csrf = GrantCsrf::new(&secret, session_cookie.as_deref().unwrap_or(""));
        let owner_login = session_login.as_deref()
            .unwrap_or_else(|| pairs.first().map(|(login, _)| login.as_str()).unwrap_or(""));
        return handle_grant_post(
            &mut req,
            &path,
            &turso_url,
            &write_token,
            &csrf,
            owner_login,
        )
        .await;
    }

    if notes::is_note_path(&path) {
        return notes::handle(req, env, &path, &query, is_owner_session, session_login.as_deref(), lang).await;
    }

    // Load grant tokens (one query; small table). DESC so the current-token map
    // keeps the newest active token while auth still accepts all active tokens.
    let grant_rows = turso::pipeline(
        &turso_url,
        &turso_token,
        &["SELECT token, plan_id, status, created_at, created_by, deactivated_at, deactivated_by \
           FROM plan_share_tokens ORDER BY created_at DESC, token DESC"
            .to_string()],
    )
    .await?;
    let grants =
        render::share::build_grant_maps(grant_rows.first().map(Vec::as_slice).unwrap_or(&[]));

    let mut scope = auth::resolve(
        query.get("token").map(|s| s.as_str()),
        &grants.token_to_plan,
    );
    if is_owner_session {
        scope = auth::AccessScope::Owner;
    }

    // /voucher/<plan>/<file> → R2 VOUCHERS bucket passthrough (PDF).
    //
    // GATED: unlike /map/* (low-stakes images, ungated), vouchers embed booking
    // refs / guest names, so we require the same access scope as the plan view —
    // the plan slug is the FIRST path segment, checked via can_view_plan. We also
    // serve `Cache-Control: private, no-store` so intermediaries never cache it.
    // (Placed after scope resolution because it needs the share-token table.)
    if let Some(rest) = path.strip_prefix("/voucher/") {
        let plan_slug = rest.split('/').next().unwrap_or("");
        if !auth::can_view_plan(&scope, plan_slug) {
            return Response::error("Forbidden", 403);
        }
        let bucket = env.bucket("VOUCHERS")?;
        if let Some(obj) = bucket.get(rest).execute().await? {
            if let Some(body) = obj.body() {
                let bytes = body.bytes().await?;
                let h = Headers::new();
                h.set("Content-Type", "application/pdf")?;
                h.set("Cache-Control", "private, no-store")?;
                return Ok(Response::from_bytes(bytes)?.with_headers(h));
            }
        }
        // R2 miss (PDF not uploaded yet) → 404, not a placeholder.
        return Response::error("voucher not found", 404);
    }

    // Index — owner only.
    if path == "/" && query.get("plan").is_none() {
        if scope != auth::AccessScope::Owner {
            return html_no_store(render::auth::sign_in_page(lang));
        }
        let plans = turso::pipeline(
            &turso_url,
            &turso_token,
            &[
                // One row per plan (GROUP BY collapses the destination/anchor joins),
                // ordered by the plan's earliest trip date, NEWEST FIRST — the
                // current trip lands at the top instead of a scroll to the bottom
                // (request 2026-09-28); plans with no date anchor still sort last
                // (NULL → far-past key under DESC).
                "SELECT p.plan_id, MIN(pd.display_name) AS display_name, \
                        MIN(d.start_date) AS start_date, MAX(d.end_date) AS end_date \
                 FROM plans p \
                 LEFT JOIN plan_destinations pd ON pd.plan_id = p.plan_id \
                 LEFT JOIN date_anchors d ON d.plan_id = p.plan_id \
                 WHERE p.deleted_at IS NULL \
                 GROUP BY p.plan_id \
                 ORDER BY COALESCE(MIN(d.start_date), '0000-01-01') DESC, p.plan_id ASC"
                    .to_string(),
            ],
        )
        .await?;
        let rows = plans.first().cloned().unwrap_or_default();
        // Owner banner name: the session login, else the first configured pair
        // login (or empty when no pairs are configured).
        let owner_login = session_login.as_deref()
            .unwrap_or_else(|| pairs.first().map(|(login, _)| login.as_str()).unwrap_or(""));
        let csrf = GrantCsrf::new(&secret, session_cookie.as_deref().unwrap_or(""));
        // Tab split (計畫與進行中 / 已過): server-side, ?tab= switches groups; the
        // boundary is today (UTC) from the JS clock, passed in as a string so the
        // split itself stays unit-testable without the JS runtime.
        let tab = if query.get("tab").map(|s| s.as_str()) == Some("past") {
            "past"
        } else {
            "upcoming"
        };
        let today = render::index::today_from_ms(worker::Date::now().as_millis() as i64);
        let body = format!(
            "{}{}{}",
            render::auth::signed_in_banner(owner_login, lang),
            render::index::render(&rows, &grants, &public_origin, &csrf, lang, tab, &today),
            render::share::copy_script(),
        );
        return html_no_store(render::page("Plans", &body, lang));
    }

    // Single plan view.
    if let Some(slug) = query.get("plan") {
        if !auth::can_view_plan(&scope, slug) {
            let login_href = owner_login_href_for_plan(slug, lang);
            return Ok(
                html_no_store(render::auth::bad_share_page(&login_href, lang))?.with_status(403),
            );
        }
        let mut plan = load_plan(&turso_url, &turso_token, slug).await?;
        let mut map_status = check_map_status(&env, &turso_url, &turso_token, &plan.plan_id, &plan.days).await?;
        // The ZH page shows stops under their Chinese names. Display only: the
        // stored labels are the geocoding keys and stay as they are.
        if lang == "zh" {
            let names = load_place_names(&turso_url, &turso_token, slug).await?;
            model::localize_places(&mut plan.days, &names);
            for stop in map_status.legends.values_mut().flatten() {
                model::localize_place(&mut stop.label, &names);
            }
        }
        // Itinerary reference points for the candidate 位置小圖: the plan.png
        // legend stops (九份老街/野柳/金山/淡水 for jiufen). A stay's position
        // only means something relative to the trip's own places.
        plan.poi_stops = map_status
            .legend_for("plan.png")
            .iter()
            .map(|s| crate::model::PoiStop {
                label: s.label.clone(),
                lat: s.lat,
                lon: s.lon,
            })
            .collect();
        let token = query.get("token").map(|s| s.as_str());
        // Logged-in owner: copy a viewer share URL (share token) for others — never
        // the request ?token= and never the session cookie. Viewers opening a share
        // link get no chrome (they are not logged in as owner).
        let owner_chrome = if is_owner_session {
            let login = session_login.as_deref()
            .unwrap_or_else(|| pairs.first().map(|(login, _)| login.as_str()).unwrap_or(""));
            let csrf = GrantCsrf::new(&secret, session_cookie.as_deref().unwrap_or(""));
            render::share::owner_plan_chrome(
                slug,
                grants.plan_to_current.get(slug),
                grants.plan_to_history.get(slug).map(Vec::as_slice).unwrap_or(&[]),
                &public_origin,
                login,
                &csrf.create(slug),
                &csrf.deactivate_batch(slug),
                lang,
            )
        } else {
            String::new()
        };
        // Destination-local "now" for the 現在・接下來 card. A strict
        // `?at=YYYY-MM-DDTHH:MM` (invalid → ignored) pins the wall clock first
        // (tests / verify-site — pinning needs no timezone data); otherwise the
        // live clock is the destination's IANA zone via `Intl`. No usable clock
        // → the page renders without a now card and day cards all open; the
        // console error names the destination. Never a fallback zone. `no-store`
        // only constrains the HTTP cache — a `?at=` page is not saved offline
        // because the service worker explicitly skips it (sw.js), not because
        // of this header (spec §4).
        let now_ms = worker::Date::now().as_millis() as i64;
        let clock = render::now::decide_clock(
            query.get("at").map(|s| s.as_str()),
            tzfmt::now_clock_in_tz(now_ms as f64, &plan.timezone),
        );
        if clock.is_none() {
            console_error!("no clock: destination timezone '{}' for {}", plan.timezone, slug);
        }
        // The day's travel notes (T7): owner-only, queried SEPARATELY — never
        // part of load_plan's viewer pipeline (spec §8.1, Yang §10 Q3: a plan
        // share link never reveals notes).
        let day_notes = if is_owner_session {
            Some(notes::load_day_notes(&turso_url, &turso_token, slug).await?)
        } else {
            None
        };
        // The plan page goes out through html_plan_page: no-store PLUS the
        // X-TD-View header (render::offline::plan_page_headers) — the service
        // worker's save gate reads it and cross-checks the body's data-view
        // (spec §5). The same view classifier decides both, by construction.
        return html_plan_page(
            render::render_plan_at_with_notes(
                &plan,
                lang,
                token,
                &map_status,
                &owner_chrome,
                clock.as_ref(),
                day_notes.as_ref(),
                now_ms,
            ),
            render::offline::view_of(&owner_chrome),
        );
    }

    html_no_store(render::auth::sign_in_page(lang))
}

/// The pure outcome of validating a grant POST, decoupled from Worker I/O.
///
/// Everything that decides the *response* — slug/token validation, CSRF check,
/// sub-path dispatch — is computed here so it is host-unit-testable without a live
/// `Request`/`Env`. The plan-existence 404 is deliberately NOT decided here: it needs
/// a DB read, so `PlanCheckThenCreate` defers it to the caller. The owner-session 403
/// and method 405 gate lives upstream in `handle` (it needs `Method`/session) and is
/// covered by the deploy smoke test, not unit tests.
#[derive(Debug, PartialEq, Eq)]
enum GrantDecision {
    /// Batch deactivate: checkboxes posted several tokens at once.
    DeactivateBatch { plan: String, tokens: Vec<String> },
    /// Batch form submitted with nothing checked.
    NoTokens,
    InvalidSlug,
    InvalidToken,
    BadCsrf,
    PlanCheckThenCreate { plan: String },
    Deactivate { plan: String, token: String },
    NotFound,
}

/// Pure decision logic for `/grants/{create,deactivate}`. Mirrors the original
/// inline checks 1:1 (slug first; for deactivate, token-format before CSRF), minus the
/// DB-backed plan-existence check which the caller performs for `PlanCheckThenCreate`.
fn decide_grant_post(
    path: &str,
    plan: &str,
    posted_csrf: &str,
    token: &str,
    tokens: &[String],
    csrf: &GrantCsrf,
) -> GrantDecision {
    if !is_safe_slug(plan) {
        return GrantDecision::InvalidSlug;
    }
    match path {
        "/grants/create" => {
            if !csrf.verify_create(plan, posted_csrf) {
                return GrantDecision::BadCsrf;
            }
            GrantDecision::PlanCheckThenCreate {
                plan: plan.to_string(),
            }
        }
        "/grants/deactivate" => {
            if !is_grant_token(token) {
                return GrantDecision::InvalidToken;
            }
            if !csrf.verify_deactivate(plan, token, posted_csrf) {
                return GrantDecision::BadCsrf;
            }
            GrantDecision::Deactivate {
                plan: plan.to_string(),
                token: token.to_string(),
            }
        }
        "/grants/deactivate-batch" => {
            if tokens.is_empty() {
                return GrantDecision::NoTokens;
            }
            if tokens.iter().any(|t| !is_grant_token(t)) {
                return GrantDecision::InvalidToken;
            }
            if !csrf.verify_deactivate_batch(plan, posted_csrf) {
                return GrantDecision::BadCsrf;
            }
            GrantDecision::DeactivateBatch {
                plan: plan.to_string(),
                tokens: tokens.to_vec(),
            }
        }
        _ => GrantDecision::NotFound,
    }
}

async fn handle_grant_post(
    req: &mut Request,
    path: &str,
    turso_url: &str,
    write_token: &str,
    csrf: &GrantCsrf,
    owner_login: &str,
) -> Result<Response> {
    let form = req.form_data().await?;
    let plan = form.get_field("plan").unwrap_or_default();
    let posted_csrf = form.get_field("csrf").unwrap_or_default();
    let token = form.get_field("token").unwrap_or_default();
    let tokens: Vec<String> = form
        .get_all("token")
        .unwrap_or_default()
        .iter()
        .filter_map(|f| match f {
            worker::FormEntry::Field(v) => Some(v.clone()),
            _ => None,
        })
        .collect();
    match decide_grant_post(path, &plan, &posted_csrf, &token, &tokens, csrf) {
        GrantDecision::InvalidSlug => Response::error("invalid plan", 400),
        GrantDecision::InvalidToken => Response::error("invalid token", 400),
        GrantDecision::BadCsrf => Response::error("invalid csrf", 403),
        GrantDecision::NoTokens => Response::error("no tokens selected", 400),
        GrantDecision::NotFound => Response::error("not found", 404),
        GrantDecision::PlanCheckThenCreate { plan } => {
            if !grant_plan_exists(turso_url, write_token, &plan).await? {
                return Response::error("plan not found", 404);
            }
            create_grant(turso_url, write_token, &plan, owner_login).await?;
            redirect_after_grant("created", &plan)
        }
        GrantDecision::Deactivate { plan, token } => {
            let sql = build_deactivate_grant_sql(&plan, &token, owner_login);
            if deactivated_rows(turso_url, write_token, sql).await? == 0 {
                return no_active_token_matched();
            }
            redirect_after_grant("inactive", &plan)
        }
        GrantDecision::DeactivateBatch { plan, tokens } => {
            let sql = build_deactivate_batch_sql(&plan, &tokens, owner_login);
            if deactivated_rows(turso_url, write_token, sql).await? == 0 {
                return no_active_token_matched();
            }
            redirect_after_grant("inactive", &plan)
        }
    }
}

async fn grant_plan_exists(turso_url: &str, write_token: &str, plan: &str) -> Result<bool> {
    let rows = turso::pipeline(
        turso_url,
        write_token,
        &[format!(
            "SELECT 1 FROM plans WHERE plan_id = '{plan}' AND deleted_at IS NULL"
        )],
    )
    .await?;
    Ok(rows.first().map(|r| !r.is_empty()).unwrap_or(false))
}

// SQL-builder seam: the two `build_*_grant_sql` fns below are pure so the SQL shape
// (column set, the create `WHERE EXISTS` guard, the deactivate `status = 'active'`
// guard, owner escaping) is host-unit-testable without a DB or the Worker runtime.
//
// SAFETY — interpolation: `turso::pipeline` sends raw SQL with NO bind parameters, so
// every interpolated value must be safe by construction. `plan` and `token` reach here
// only after `is_safe_slug` / `is_grant_token` (enforced in `decide_grant_post`).
// `owner_login` originates ONLY from `gho::verify_session_any`, which returns the login
// solely after an exact login/id pair match. It is one of N allow-listed constants,
// so remains safe by construction; `sql_quote` is kept as defense-in-depth.
// If the gate is ever relaxed to org-membership or arbitrary users, this becomes an
// injection sink and bound parameters would be required.

fn build_create_grant_sql(plan: &str, token: &str, owner_login: &str) -> String {
    let owner_sql = sql_quote(owner_login);
    format!(
        "INSERT INTO plan_share_tokens (plan_id, token, created_at, status, created_by) \
         SELECT '{plan}', '{token}', datetime('now'), 'active', '{owner_sql}' \
         WHERE EXISTS (SELECT 1 FROM plans WHERE plan_id = '{plan}' AND deleted_at IS NULL)"
    )
}

fn build_deactivate_grant_sql(plan: &str, token: &str, owner_login: &str) -> String {
    let owner_sql = sql_quote(owner_login);
    format!(
        "UPDATE plan_share_tokens \
         SET status='inactive', deactivated_at=datetime('now'), deactivated_by='{owner_sql}' \
         WHERE plan_id = '{plan}' AND token = '{token}' AND status = 'active' \
         RETURNING token"
    )
}

async fn create_grant(
    turso_url: &str,
    write_token: &str,
    plan: &str,
    owner_login: &str,
) -> Result<()> {
    let token = mint_grant_token();
    let sql = build_create_grant_sql(plan, &token, owner_login);
    turso::pipeline(turso_url, write_token, &[sql]).await?;
    Ok(())
}

fn build_deactivate_batch_sql(plan: &str, tokens: &[String], owner_login: &str) -> String {
    let owner_sql = sql_quote(owner_login);
    let list = tokens
        .iter()
        .map(|t| format!("'{}'", sql_quote(t)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "UPDATE plan_share_tokens \
         SET status='inactive', deactivated_at=datetime('now'), deactivated_by='{owner_sql}' \
         WHERE plan_id = '{plan}' AND token IN ({list}) AND status = 'active' \
         RETURNING token"
    )
}

/// Run a deactivate UPDATE (its `RETURNING token` makes the pipeline hand back
/// one row per grant actually flipped) and count them. Zero means every posted
/// token was already inactive, unknown, or another plan's — the caller must not
/// redirect as if access had been revoked.
async fn deactivated_rows(turso_url: &str, write_token: &str, sql: String) -> Result<usize> {
    let results = turso::pipeline(turso_url, write_token, &[sql]).await?;
    Ok(results.first().map(Vec::len).unwrap_or(0))
}

fn no_active_token_matched() -> Result<Response> {
    Response::error(
        "no active token matched (already inactive, or not this plan's)",
        409,
    )
}

fn redirect_after_grant(status: &str, plan: &str) -> Result<Response> {
    let h = Headers::new();
    h.set("Location", &format!("/?grant={status}&plan={plan}"))?;
    Ok(Response::empty()?.with_status(303).with_headers(h))
}

fn mint_grant_token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).expect("CSPRNG failed");
    let mut s = String::with_capacity(32);
    use std::fmt::Write;
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn is_grant_token(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// SQL expression resolving a plan's destination slug, with a fallback.
///
/// `plan_destinations` keys the destination in a column named `slug`, NOT
/// `destination`. Getting that wrong failed in two different silent ways: against a
/// table that also lacks a `destination` column (`destination_pois`) the whole
/// statement ERRORS, so the worker rendered zero POIs and every stop link degraded
/// to a Google search on the entire activity title; against a table that HAS one
/// (`domestic_accommodations`) SQLite bound the name to the OUTER table instead,
/// making the predicate `destination = destination` — always true, which would
/// return every destination's rows as soon as a second destination had any. Both
/// look correct on a single-destination database. One helper, one place to be
/// wrong, pinned by `dest_subquery_reads_the_slug_column`.
fn dest_subquery(slug: &str, fallback: &str) -> String {
    format!("COALESCE((SELECT slug FROM plan_destinations WHERE plan_id = '{slug}' LIMIT 1), '{fallback}')")
}

fn sql_quote(s: &str) -> String {
    s.replace('\'', "''")
}

#[derive(Debug, Clone)]
pub struct GrantCsrf {
    secret: String,
    session_cookie: String,
}

impl GrantCsrf {
    pub fn new(secret: &str, session_cookie: &str) -> Self {
        Self {
            secret: secret.to_string(),
            session_cookie: session_cookie.to_string(),
        }
    }

    #[cfg(test)]
    pub fn test() -> Self {
        Self::new("test-secret", "test-session-cookie")
    }

    pub fn create(&self, plan: &str) -> String {
        self.sign(&format!("grant:create:{plan}:{}", self.session_cookie))
    }

    pub fn deactivate_batch(&self, plan: &str) -> String {
        self.sign(&format!(
            "grant:deactivate-batch:{plan}:{}",
            self.session_cookie
        ))
    }

    pub fn deactivate(&self, plan: &str, token: &str) -> String {
        self.sign(&format!(
            "grant:deactivate:{plan}:{token}:{}",
            self.session_cookie
        ))
    }

    fn verify_deactivate_batch(&self, plan: &str, provided: &str) -> bool {
        self.verify(
            &format!("grant:deactivate-batch:{plan}:{}", self.session_cookie),
            provided,
        )
    }

    fn verify_create(&self, plan: &str, provided: &str) -> bool {
        self.verify(
            &format!("grant:create:{plan}:{}", self.session_cookie),
            provided,
        )
    }

    fn verify_deactivate(&self, plan: &str, token: &str, provided: &str) -> bool {
        self.verify(
            &format!("grant:deactivate:{plan}:{token}:{}", self.session_cookie),
            provided,
        )
    }

    fn sign(&self, msg: &str) -> String {
        let mut mac =
            HmacSha256::new_from_slice(self.secret.as_bytes()).expect("HMAC accepts any key");
        mac.update(msg.as_bytes());
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    fn verify(&self, msg: &str, provided: &str) -> bool {
        let Ok(bytes) = URL_SAFE_NO_PAD.decode(provided) else {
            return false;
        };
        let Ok(mut mac) = HmacSha256::new_from_slice(self.secret.as_bytes()) else {
            return false;
        };
        mac.update(msg.as_bytes());
        mac.verify_slice(&bytes).is_ok()
    }
}

/// Probe R2 for each expected map key and record whether a real PNG is present.
async fn check_map_status(
    env: &Env,
    turso_url: &str,
    turso_token: &str,
    plan_id: &str,
    days: &[model::Day],
) -> Result<render::map::MapStatus> {
    let bucket = env.bucket("MAPS")?;
    // Every HEAD is independent: issue them together so a long plan's page waits
    // for one R2 round trip, not 4 + 3 × days of them.
    let keys = map_status_keys(plan_id, days);
    let mut versions = futures_util::future::join_all(keys.iter().map(|k| r2_map_version(&bucket, k)))
        .await
        .into_iter()
        .collect::<Result<Vec<_>>>()?
        .into_iter();
    let mut next = || versions.next().flatten();
    let (plan, plan_logistics, plan_excursion, plan_airport) = (next(), next(), next(), next());
    let mut day_status = HashMap::new();
    let mut day_logistics_status = HashMap::new();
    let mut day_away_status = HashMap::new();
    for d in days_with_variants(days) {
        day_status.insert(d.day_number, next());
        day_logistics_status.insert(d.day_number, next());
        day_away_status.insert(d.day_number, next());
    }
    let legends = load_map_legends(turso_url, turso_token, plan_id).await?;
    Ok(render::map::MapStatus {
        plan,
        plan_logistics,
        plan_excursion,
        plan_airport,
        days: day_status,
        day_logistics: day_logistics_status,
        day_away: day_away_status,
        legends,
    })
}

fn days_with_variants(days: &[model::Day]) -> impl Iterator<Item = &model::Day> {
    days.iter()
        .flat_map(|d| std::iter::once(d).chain(d.variants.iter()))
}

/// The R2 keys `check_map_status` HEADs, in the order it reads the results back:
/// the four overview maps (plan, logistics, excursion, airport), then (day,
/// logistics, away) per main day and its variants.
fn map_status_keys(plan_id: &str, days: &[model::Day]) -> Vec<String> {
    let mut keys = vec![
        format!("{plan_id}/plan.png"),
        format!("{plan_id}/plan-logistics.png"),
        format!("{plan_id}/plan-excursion.png"),
        format!("{plan_id}/plan-airport.png"),
    ];
    for d in days_with_variants(days) {
        for suffix in ["", "-logistics", "-away"] {
            keys.push(format!("{plan_id}/day-{}{suffix}.png", d.day_number));
        }
    }
    keys
}

/// Load the numbered-pin legend rows snapshot-maps wrote for this plan, grouped by
/// map key. The slug is `[a-z0-9_-]+`-validated before load_plan ever runs, same
/// trust level as every other load_plan query.
async fn load_map_legends(
    turso_url: &str,
    turso_token: &str,
    plan_id: &str,
) -> Result<HashMap<String, Vec<render::map::LegendStop>>> {
    let sql = format!(
        "SELECT map_key, seq, label, lat, lon, day_number, pin_no, color FROM map_legend_stops \
         WHERE plan_id = '{plan_id}' ORDER BY map_key, seq"
    );
    let rows = turso::pipeline(turso_url, turso_token, &[sql]).await?;
    let mut out: HashMap<String, Vec<render::map::LegendStop>> = HashMap::new();
    for row in rows.first().into_iter().flatten() {
        if let Some((map_key, stop)) = decode_legend_row(row) {
            out.entry(map_key).or_default().push(stop);
        }
    }
    Ok(out)
}

/// `place_names_zh` of the plan's destination: stop label → Chinese name.
/// `plan_id` is slug-validated like every other load_plan query.
async fn load_place_names(turso_url: &str, turso_token: &str, plan_id: &str) -> Result<HashMap<String, String>> {
    let sql = format!(
        "SELECT place, name_zh FROM place_names_zh WHERE destination = {}",
        dest_subquery(plan_id, "")
    );
    let rows = turso::pipeline(turso_url, turso_token, &[sql]).await?;
    let text = |r: &turso::Row, k: &str| r.get(k).and_then(|v| v.as_str()).map(str::to_string);
    Ok(rows
        .first()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((text(r, "place")?, text(r, "name_zh")?)))
        .collect())
}

/// Decode one map_legend_stops row into (map_key, LegendStop). Returns None on
/// missing/NULL required columns — a pin without coordinates has no link target.
/// `day_number` / `pin_no` / `color` are optional: NULL on rows written before
/// those columns existed (the legend then renders flat, numbered by seq).
fn decode_legend_row(row: &turso::Row) -> Option<(String, render::map::LegendStop)> {
    let int = |v: &serde_json::Value| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok()));
    let map_key = row.get("map_key")?.as_str()?.to_string();
    let label = row.get("label")?.as_str()?.to_string();
    let seq = row.get("seq").and_then(int)?;
    let lat = row.get("lat").and_then(model::json_f64)?;
    let lon = row.get("lon").and_then(model::json_f64)?;
    Some((
        map_key,
        render::map::LegendStop {
            seq,
            label,
            lat,
            lon,
            day_number: row.get("day_number").and_then(int),
            pin_no: row.get("pin_no").and_then(int),
            color: row.get("color").and_then(|v| v.as_str()).map(str::to_string),
        },
    ))
}

/// `Some(etag)` when the key holds a real PNG. The ETag is the cache-bust version:
/// it comes free with the HEAD we already do, and it changes exactly when the object
/// does — unlike the stable URL, which let a stale map survive its own replacement
/// for the full 24h `max-age`.
async fn r2_map_version(bucket: &worker::Bucket, key: &str) -> Result<Option<String>> {
    Ok(bucket.head(key).await?.and_then(|obj| {
        if obj.size() as usize > render::map::MIN_MAP_PNG_BYTES {
            Some(obj.etag())
        } else {
            None
        }
    }))
}

fn serve_placeholder() -> Result<Response> {
    let h = Headers::new();
    h.set("Content-Type", "image/png")?;
    h.set("Cache-Control", "public, max-age=300")?;
    Ok(Response::from_bytes(PLACEHOLDER_PNG.to_vec())?.with_headers(h))
}

/// The headers every non-plan HTML page carries: `private, no-store` only —
/// `X-TD-View` is the plan page's alone (`no_store_page_has_no_view_header`).
fn no_store_headers() -> [(&'static str, &'static str); 1] {
    [("Cache-Control", "private, no-store")]
}

fn html_no_store(body: String) -> Result<Response> {
    let h = Headers::new();
    for (k, v) in no_store_headers() {
        h.set(k, v)?;
    }
    Ok(Response::from_html(body)?.with_headers(h))
}

/// The plan page's HTML response: `private, no-store` (the Cache API is not
/// bound by it — the SW stores by explicit rule, spec §4) plus `X-TD-View`,
/// carrying the same view the body's `data-view` marker has.
fn html_plan_page(body: String, view: &str) -> Result<Response> {
    let h = Headers::new();
    for (k, v) in render::offline::plan_page_headers(view) {
        h.set(k, v.as_str())?;
    }
    Ok(Response::from_html(body)?.with_headers(h))
}

/// Reject anything that is not `[a-z0-9_-]+`. The slug is interpolated into SQL
/// in load_plan; even though it comes from a token-scoped match or the owner
/// (trusted), defense-in-depth.
fn is_safe_slug(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Login URL for an owner who opened `/?plan=<slug>` without a valid session.
/// Preserve the plan and language only; never carry a bad viewer token into
/// the post-OAuth owner view.
fn owner_login_href_for_plan(slug: &str, lang: &str) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("plan", slug);
    if lang == "en" {
        q.append_pair("lang", "en");
    }
    let next = format!("/?{}", q.finish());
    format!("/auth/login?next={}", render::urlencode(&next))
}

/// Load the full plan via a 27-statement Turso pipeline. Query order matches
/// model::assemble()'s argument order, followed by clothing tips, plan documents
/// and (appended last so no index shifts) the clothing tips' items.
async fn load_plan(turso_url: &str, token: &str, slug: &str) -> Result<model::Plan> {
    if !is_safe_slug(slug) {
        return Err(Error::RustError(format!("invalid plan slug: {slug}")));
    }
    // Fallback only for legacy plans without a plan_destinations row; the
    // authoritative dest is the plan_destinations subquery used in [8], [15], [16].
    let dest_fallback = slug.replace('-', "_");
    let dest_expr = dest_subquery(slug, &dest_fallback);
    // bookings_current falls back to matching its OWN destination column rather than
    // to a guessed slug, so it keeps a bespoke fallback.
    let dest_expr_own =
        format!("COALESCE((SELECT slug FROM plan_destinations WHERE plan_id = '{slug}' LIMIT 1), destination)");
    let sqls: Vec<String> = vec![
        format!(
            "SELECT p.plan_id, d.start_date, d.end_date, pd.display_name, \
             strftime('%Y-%m-%dT%H:%M:%SZ', p.updated_at) AS updated_at_utc \
             FROM plans p \
             JOIN date_anchors d ON d.plan_id = p.plan_id \
             LEFT JOIN plan_destinations pd ON pd.plan_id = p.plan_id \
             WHERE p.plan_id = '{slug}' AND p.deleted_at IS NULL"
        ),
        format!(
            "SELECT day_number, date, day_type, theme, theme_zh, weather_label, weather_code, \
             weather_source_id, temp_low_c, temp_high_c, precipitation_pct, feels_like_low_c, feels_like_high_c, \
             variant_of, variant_label, variant_label_zh, weather_sourced_at \
             FROM days WHERE plan_id = '{slug}' ORDER BY day_number"
        ),
        format!(
            "SELECT day_number, session_type, focus_zh, transit_notes_zh, \
             time_range_start, time_range_end, record_summary_zh \
             FROM timesofday WHERE plan_id = '{slug}'"
        ),
        activities_sql(slug),
        format!(
            "SELECT day_number, session_type, meal, source, record_status, record_note, sort_order \
             FROM session_meals WHERE plan_id = '{slug}' ORDER BY day_number, sort_order"
        ),
        format!(
            "SELECT direction, flight_number, airline, departure_code, departure_terminal, \
             departure_time, arrival_code, arrival_terminal, arrival_time, flight_date, \
             departure_airport, arrival_airport \
             FROM flight_legs WHERE plan_id = '{slug}' ORDER BY direction, leg_order"
        ),
        // `SELECT *` on purpose: the 常用資訊 card reads `address` / `phone`
        // (added by `travel db migrate`, written by `set-hotel --address/--phone`),
        // and a worker deployed before the migration must not fail the whole
        // pipeline on a missing column — absent keys render as empty.
        format!("SELECT * FROM hotels WHERE plan_id = '{slug}'"),
        format!(
            "SELECT direction, selected_title, selected_route, selected_duration_min, \
             selected_price_yen FROM airport_transfers WHERE plan_id = '{slug}'"
        ),
        format!(
            "SELECT poi_id, title, lat, lon, address, cost_estimate \
             FROM destination_pois WHERE slug = {dest_expr}"
        ),
        format!(
            "SELECT day_number, from_place, to_place, mode, duration_min, notes, start_time, source, record_status, record_note, sort_order \
             FROM day_route_segments WHERE plan_id = '{slug}' ORDER BY day_number, sort_order"
        ),
        // [10] transit cheat-sheet key lines (feature #4), keyed dest:lang at render time.
        format!(
            "SELECT destination, lang, line \
             FROM itinerary_transit_key_lines WHERE plan_id = '{slug}' \
             ORDER BY destination, lang, sort_order"
        ),
        // [11] itinerary metadata — home-base station (en + zh) for the cheat-sheet.
        format!(
            "SELECT transit_hotel_station, transit_hotel_station_zh \
             FROM itinerary_metadata WHERE plan_id = '{slug}'"
        ),
        // [12] selected package offer + its price at the selected date (falls back to
        // price_per_person when there is no date-specific row). Booking-summary package row.
        // The FIT rows (UNION half) are the offers curated in plan_fit_offers (set-fit-offer);
        // fit_booked is the set-fit-offer --booked marker (the selection half has none).
        format!(
            "SELECT o.source_id, o.product_code, o.price_per_person, o.currency, \
             o.title, '' AS hotel_name, '' AS airline, '' AS flight_outbound, \
             '' AS flight_return, 0 AS nights, '' AS departure_date, '' AS return_date, '' AS availability, \
             sel.selected_date, dp.price AS date_price, '1' AS is_selected, '0' AS is_fit, \
             '0' AS fit_recommended, '' AS fit_note_zh, '' AS fit_note_en, \
             '' AS fit_compare_zh, '' AS fit_compare_en, \
             '' AS fit_room_zh, '' AS fit_room_en, '' AS source_name, '0' AS fit_booked \
             FROM plan_offer_selection sel \
             JOIN plan_offers o ON o.plan_id = sel.plan_id AND o.destination = sel.destination \
               AND o.id = sel.selected_offer_id \
             LEFT JOIN plan_offer_date_pricing dp ON dp.plan_id = sel.plan_id \
               AND dp.destination = sel.destination AND dp.offer_id = sel.selected_offer_id \
               AND dp.date = sel.selected_date \
             WHERE sel.plan_id = '{slug}' \
             UNION ALL \
             SELECT o.source_id, '' AS product_code, o.price_per_person, o.currency, \
             o.name AS title, o.hotel_name, o.airline, o.flight_outbound, o.flight_return, \
             COALESCE(o.nights, 0), o.departure_date, o.return_date, o.availability, o.departure_date, \
             NULL AS date_price, '0' AS is_selected, '1' AS is_fit, \
             COALESCE(n.recommended, 0) AS fit_recommended, \
             COALESCE(n.body_zh, '') AS fit_note_zh, \
             COALESCE(n.body_en, '') AS fit_note_en, \
             COALESCE(c.body_zh, '') AS fit_compare_zh, \
             COALESCE(c.body_en, '') AS fit_compare_en, \
             COALESCE(n.room_zh, '') AS fit_room_zh, \
             COALESCE(n.room_en, '') AS fit_room_en, \
             COALESCE(os.name, '') AS source_name, f.booked AS fit_booked \
             FROM plan_fit_offers f \
             JOIN offers o ON o.id = f.offer_id \
             LEFT JOIN ota_sources os ON os.source_id = o.source_id \
             LEFT JOIN plan_fit_notes n ON n.plan_id = '{slug}' AND n.destination = {dest_expr} \
               AND n.source_id = o.source_id \
             LEFT JOIN plan_fit_notes c ON c.plan_id = '{slug}' AND c.destination = {dest_expr} \
               AND c.source_id = '' \
             WHERE f.plan_id = '{slug}' AND f.destination = {dest_expr} \
             ORDER BY is_selected DESC, price_per_person ASC"
        ),
        // [13] hotel access lines (transit directions to the hotel) — booking-summary hotel block.
        format!(
            "SELECT line FROM hotel_access_lines WHERE plan_id = '{slug}' ORDER BY sort_order"
        ),
        // [14] per-day map landmarks (waypoints listed under each day's map).
        format!(
            "SELECT day_number, landmark FROM day_landmarks WHERE plan_id = '{slug}' \
             ORDER BY day_number, sort_order"
        ),
        // [15] destination currency — JPY drives the Japan-only entry-info rows.
        // Use plan_destinations as authoritative dest, fallback to slug.replace for legacy.
        format!(
            "SELECT currency FROM destination_config WHERE slug = {dest_expr}"
        ),
        // [16] domestic accommodation stays (booked) for Booking Summary — jiufen et al.
        // Filter by authoritative dest when available; fallback to any dest for legacy plans.
        format!(
            "SELECT trip_id, destination, title, price_amount, price_currency, status, selected_date, \
             (SELECT value FROM bookings_current_payload p WHERE p.booking_key = bookings_current.booking_key AND p.key = 'hotel') AS payload_hotel, \
             (SELECT value FROM bookings_current_payload p WHERE p.booking_key = bookings_current.booking_key AND p.key = 'room_type') AS payload_room \
             FROM bookings_current WHERE trip_id = '{slug}' AND category = 'accommodation' AND status = 'booked' AND destination = {dest_expr_own}"
        ),
        // [17] domestic accommodation candidates (sea-view shortlist) — ranked
        // candidates first (ranking 1 = 首選), then price order for the unranked.
        // price_basis (2026-11-19): deploy order is FIXED — `travel db migrate`
        // (adds the column) BEFORE a worker deploy that selects it, else the
        // whole plan page fails on the explicit column list.
        format!(
            "SELECT id, hotel_name, room_type, price_twd, currency, sea_view, breakfast_included, image_url, booking_url, room_size_sqm, rooms_left, free_cancel_until, has_bathtub, price_source, price_checked_at, price_basis, source, ranking, notes, latitude, longitude FROM domestic_accommodations WHERE destination = {dest_expr} ORDER BY COALESCE(ranking, 999) ASC, price_twd ASC"
        ),
        // [18] P4 accommodation process status — drives booked vs selecting UI.
        format!(
            "SELECT status FROM process_statuses WHERE plan_id = '{slug}' AND destination = {dest_expr} AND process_id = 'process_4_accommodation'"
        ),
        // [19] candidate gallery images (per-room-type / area photos), joined by accommodation_id.
        format!(
            "SELECT g.accommodation_id, g.image_url, g.label, g.sort_order \
             FROM domestic_accommodation_images g \
             JOIN domestic_accommodations a ON a.id = g.accommodation_id \
             WHERE a.destination = {dest_expr} \
             ORDER BY g.accommodation_id, g.sort_order"
        ),
        // [20] candidate guest ratings, one row per review source (scales differ).
        format!(
            "SELECT t.accommodation_id, t.source, t.score, t.scale, t.review_count \
             FROM domestic_accommodation_ratings t \
             JOIN domestic_accommodations a ON a.id = t.accommodation_id \
             WHERE a.destination = {dest_expr} \
             ORDER BY t.accommodation_id, t.source"
        ),
        // [21] 同行方案 options (unconfirmed alternatives) — companion map data.
        format!(
            "SELECT option_key, title FROM companion_options WHERE plan_id = '{slug}' ORDER BY option_key"
        ),
        // [22] their ordered stops; NULL lat/lon renders chip-only.
        format!(
            "SELECT option_key, seq, label, lat, lon FROM companion_option_stops \
             WHERE plan_id = '{slug}' ORDER BY option_key, seq"
        ),
        // [23] clothing-advice bands — GLOBAL reference data (set-clothing-tip),
        // evaluated per day card by render::day::clothing_tip; tip_id joins [26].
        "SELECT tip_id, kind, threshold, text_zh, text_en FROM clothing_tips \
         ORDER BY sort_order, tip_id"
            .to_string(),
        format!(
            "SELECT doc_key, kind, label, label_zh, sort_order, r2_key, sha256 FROM plan_documents \
             WHERE plan_id = '{slug}' \
             ORDER BY CASE kind WHEN 'flight_eticket' THEN 0 WHEN 'hotel_voucher' THEN 1 \
                                WHEN 'rail_ticket' THEN 2 WHEN 'tour_voucher' THEN 3 ELSE 4 END, \
                      sort_order, doc_key"
        ),
        format!(
            "SELECT doc_key, day_number FROM plan_document_days \
             WHERE plan_id = '{slug}' ORDER BY doc_key, day_number"
        ),
        // [26] each clothing band's items to pack (GLOBAL, set-clothing-tip --item) —
        // the weather overview's 要帶的衣物 summary. A missing table (worker deployed
        // before `travel db migrate`) fails the whole pipeline loudly, like any query.
        "SELECT tip_id, sort_order, item_zh, item_en FROM clothing_tip_items \
         ORDER BY tip_id, sort_order"
            .to_string(),
        // [27] per-session weather (day_weather_sessions, `travel fetch-weather`).
        format!(
            "SELECT day_number, session, weather_code, precip_mm, precip_max_mm_h, source \
             FROM day_weather_sessions WHERE plan_id = '{slug}' \
             ORDER BY day_number, CASE session WHEN 'morning' THEN 0 WHEN 'noon' THEN 1 \
                                               WHEN 'afternoon' THEN 2 ELSE 3 END"
        ),
        // [28] weather attribution providers (GLOBAL, `travel set-weather-provider`).
        // `license_url` is added by the 2026-11 weather plan's migrate — deploy
        // order: migrate first, or this explicit column list fails the page loudly.
        "SELECT provider_id, name_zh, name_en, attribution_url, license, license_url FROM weather_providers"
            .to_string(),
        // [29] destination timezone (IANA) for the weather "updated" stamp.
        format!("SELECT timezone, lat, lon FROM destination_config WHERE slug = {dest_expr}"),
    ];
    let r = turso::pipeline(turso_url, token, &sqls).await?;
    if r.len() < 30 {
        return Err(Error::RustError(
            "Turso pipeline returned fewer than 30 results".into(),
        ));
    }
    let mut plan = model::assemble(
        &r[0], &r[1], &r[2], &r[3], &r[4], &r[5], &r[6], &r[7], &r[8], &r[9], &r[10], &r[11],
        &r[12], &r[13], &r[14], &r[15], &r[16], &r[17], &r[18], &r[19], &r[20], &r[21], &r[22],
    );
    plan.clothing_tips = model::clothing_tips(&r[23], &r[26]);
    plan.documents = model::plan_documents(&r[24], &r[25]);
    model::attach_session_weather(&mut plan.days, &r[27]);
    model::attach_weather_providers(&mut plan.days, &r[28], &r[27]);
    // Destination-aware "updated" stamp and now-clock timezone; missing tz /
    // unsupported zone / bad time -> stamp omitted, no live now card.
    let tz = r[29]
        .first()
        .and_then(|row| row.get("timezone"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    // Trimmed once here so SSR and the browser's Intl (data-now-tz) see the same zone.
    plan.timezone = tz.clone();
    plan.updated_at_ms = r[0]
        .first()
        .and_then(|row| row.get("updated_at_utc"))
        .and_then(|v| v.as_str())
        .and_then(tzfmt::iso_to_epoch_ms)
        .map(|ms| ms as i64);
    plan.dest_center = dest_center(&r[29]);
    for d in plan.days.iter_mut() {
        d.weather_updated = tzfmt::format_in_tz(&d.weather_sourced_at, &tz).unwrap_or_default();
    }
    Ok(plan)
}

/// `destination_config.lat/lon` of the first row; None unless both are present,
/// finite and in WGS84 range (|lat| <= 90, |lon| <= 180) — a bad center must
/// not decide the minimap hub, so the neighbor rule applies instead.
fn dest_center(rows: &[turso::Row]) -> Option<(f64, f64)> {
    let row = rows.first()?;
    let lat = model::json_f64(row.get("lat")?)?;
    let lon = model::json_f64(row.get("lon")?)?;
    (lat.is_finite() && lon.is_finite() && lat.abs() <= 90.0 && lon.abs() <= 180.0)
        .then_some((lat, lon))
}

/// The day-card activities query. `notes`/`lat`/`lon`/`requested_by` are the
/// editing-lane columns (notes display, own map pin, 「誰指定」 chip).
fn activities_sql(slug: &str) -> String {
    format!(
        "SELECT day_number, session_type, title, poi_id, \
         book_by, booking_status, booking_url, source, record_status, record_note, id, \
         notes, lat, lon, requested_by \
         FROM activities WHERE plan_id = '{slug}' ORDER BY day_number, sort_order"
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn activities_select_carries_notes_pin_and_requester() {
        let sql = super::activities_sql("p-1");
        for col in ["notes", "lat", "lon", "requested_by"] {
            assert!(sql.contains(&format!(" {col}")) || sql.contains(&format!("{col},")), "{col} missing: {sql}");
        }
        assert!(sql.contains("notes, lat, lon, requested_by"), "{sql}");
        assert!(sql.contains("WHERE plan_id = 'p-1'"), "{sql}");
    }

    use super::*;

    #[test]
    fn dest_center_needs_both_coordinates() {
        let row = |lat: serde_json::Value, lon: serde_json::Value| {
            let mut r = turso::Row::new();
            r.insert("lat".into(), lat);
            r.insert("lon".into(), lon);
            vec![r]
        };
        let s = |v: &str| serde_json::Value::String(v.into());
        assert_eq!(
            dest_center(&row(s("24.8592"), s("121.8233"))),
            Some((24.8592, 121.8233))
        );
        assert_eq!(dest_center(&row(serde_json::Value::Null, s("121.8"))), None);
        assert_eq!(dest_center(&row(s("24.8"), serde_json::Value::Null)), None);
        assert_eq!(dest_center(&[]), None);
    }

    #[test]
    fn dest_center_rejects_non_finite_and_out_of_range() {
        let row = |lat: &str, lon: &str| {
            let mut r = turso::Row::new();
            r.insert("lat".into(), serde_json::Value::String(lat.into()));
            r.insert("lon".into(), serde_json::Value::String(lon.into()));
            vec![r]
        };
        for (lat, lon) in [
            ("NaN", "121.8"),
            ("24.8", "inf"),
            ("-inf", "121.8"),
            ("90.5", "121.8"),
            ("-91", "121.8"),
            ("24.8", "180.5"),
            ("24.8", "-181"),
        ] {
            assert_eq!(dest_center(&row(lat, lon)), None, "{lat},{lon}");
        }
        assert_eq!(dest_center(&row("90", "-180")), Some((90.0, -180.0)));
    }

    #[test]
    fn no_store_page_has_no_view_header() {
        // Only the plan page carries X-TD-View (the SW's save gate, spec §5);
        // every other HTML page keeps the bare no-store header set.
        assert_eq!(no_store_headers(), [("Cache-Control", "private, no-store")]);
        assert!(!no_store_headers().iter().any(|(k, _)| *k == "X-TD-View"));
    }

    #[test]
    fn batch_deactivate_decision_paths() {
        let csrf = GrantCsrf::test();
        let csrf_val = csrf.deactivate_batch("jiufen-2026");
        let tokens = vec!["0123456789abcdef0123456789abcdef".to_string()];
        assert!(matches!(
            decide_grant_post(
                "/grants/deactivate-batch",
                "jiufen-2026",
                &csrf_val,
                "",
                &tokens,
                &csrf
            ),
            GrantDecision::DeactivateBatch { .. }
        ));
        // Nothing checked → its own 400-shaped decision, not a silent ok.
        assert!(matches!(
            decide_grant_post(
                "/grants/deactivate-batch",
                "jiufen-2026",
                &csrf_val,
                "",
                &[],
                &csrf
            ),
            GrantDecision::NoTokens
        ));
        // Bad csrf.
        assert!(matches!(
            decide_grant_post(
                "/grants/deactivate-batch",
                "jiufen-2026",
                "forged",
                "",
                &tokens,
                &csrf
            ),
            GrantDecision::BadCsrf
        ));
        // One malformed token invalidates the batch.
        let bad = vec![
            "0123456789abcdef0123456789abcdef".to_string(),
            "NOT-A-TOKEN".to_string(),
        ];
        assert!(matches!(
            decide_grant_post(
                "/grants/deactivate-batch",
                "jiufen-2026",
                &csrf_val,
                "",
                &bad,
                &csrf
            ),
            GrantDecision::InvalidToken
        ));
    }

    #[test]
    fn batch_deactivate_sql_guards_status_and_escapes_owner() {
        let sql = build_deactivate_batch_sql(
            "jiufen-2026",
            &[
                "0123456789abcdef0123456789abcdef".to_string(),
                "fedcba9876543210fedcba9876543210".to_string(),
            ],
            "o'brien",
        );
        assert!(sql.contains("token IN ('0123456789abcdef0123456789abcdef', 'fedcba9876543210fedcba9876543210')"), "{sql}");
        assert!(sql.contains("status = 'active'"), "{sql}");
        assert!(sql.contains("deactivated_by='o''brien'"), "{sql}");
        assert!(sql.contains("plan_id = 'jiufen-2026'"), "{sql}");
        // RETURNING is how the route counts the grants actually flipped.
        assert!(sql.ends_with("RETURNING token"), "{sql}");
    }

    #[test]
    fn single_deactivate_sql_returns_flipped_token() {
        let sql = build_deactivate_grant_sql("jiufen-2026", TEST_TOKEN, "owner");
        assert!(sql.contains("status = 'active'"), "{sql}");
        assert!(sql.ends_with("RETURNING token"), "{sql}");
    }

    #[test]
    fn decode_legend_row_accepts_turso_string_scalars() {
        // Turso's pipeline returns INTEGER/REAL as strings; the legend rows must
        // decode from that shape (and from plain JSON numbers), NULL coords drop.
        use serde_json::json;
        use turso::Row;
        let stringly: Row = [
            ("map_key", json!("plan.png")),
            ("seq", json!("1")),
            ("label", json!("金閣寺")),
            ("lat", json!("35.0394")),
            ("lon", json!("135.7292")),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let got = decode_legend_row(&stringly).expect("string-typed row must decode");
        assert_eq!(got.0, "plan.png");
        assert_eq!(got.1.seq, 1);
        assert_eq!(got.1.label, "金閣寺");
        assert_eq!(got.1.lat, 35.0394);
        let numeric: Row = [
            ("map_key", json!("day-1.png")),
            ("seq", json!(2)),
            ("label", json!("京都駅")),
            ("lat", json!(34.9853)),
            ("lon", json!(135.7588)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert_eq!(decode_legend_row(&numeric).unwrap().1.seq, 2);
        let nulled: Row = [
            ("map_key", json!("plan.png")),
            ("seq", json!("3")),
            ("label", json!("x")),
            ("lat", serde_json::Value::Null),
            ("lon", serde_json::Value::Null),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert!(decode_legend_row(&nulled).is_none());
    }

    #[test]
    fn decode_legend_row_reads_the_day_columns_and_tolerates_null() {
        use serde_json::json;
        use turso::Row;
        let row = |extra: [(&str, serde_json::Value); 3]| -> Row {
            [
                ("map_key", json!("plan-airport.png")),
                ("seq", json!("4")),
                ("label", json!("関西空港")),
                ("lat", json!("34.432")),
                ("lon", json!("135.2304")),
            ]
            .into_iter()
            .chain(extra)
            .map(|(k, v)| (k.to_string(), v))
            .collect()
        };
        // Turso's string scalars, as the pipeline returns them.
        let got = decode_legend_row(&row([
            ("day_number", json!("3")),
            ("pin_no", json!("1")),
            ("color", json!("#4363d8")),
        ]))
        .expect("decodes")
        .1;
        assert_eq!((got.seq, got.day_number, got.pin_no), (4, Some(3), Some(1)));
        assert_eq!(got.color.as_deref(), Some("#4363d8"));
        // A row written before the columns existed: NULLs, still a legend row.
        let old = decode_legend_row(&row([
            ("day_number", serde_json::Value::Null),
            ("pin_no", serde_json::Value::Null),
            ("color", serde_json::Value::Null),
        ]))
        .expect("NULL day columns must not drop the row")
        .1;
        assert_eq!((old.seq, old.day_number, old.pin_no, old.color), (4, None, None, None));
    }

    #[test]
    fn map_status_keys_include_variants() {
        let day = |n| model::Day { day_number: n, ..Default::default() };
        let mut day1 = day(1);
        day1.variants.push(day(3));
        let keys = map_status_keys("kyoto-2026", &[day1, day(2)]);
        assert_eq!(
            keys,
            [
                "kyoto-2026/plan.png",
                "kyoto-2026/plan-logistics.png",
                "kyoto-2026/plan-excursion.png",
                "kyoto-2026/plan-airport.png",
                "kyoto-2026/day-1.png",
                "kyoto-2026/day-1-logistics.png",
                "kyoto-2026/day-1-away.png",
                "kyoto-2026/day-3.png",
                "kyoto-2026/day-3-logistics.png",
                "kyoto-2026/day-3-away.png",
                "kyoto-2026/day-2.png",
                "kyoto-2026/day-2-logistics.png",
                "kyoto-2026/day-2-away.png",
            ]
        );
    }

    #[test]
    fn map_status_heads_the_airport_inset_with_the_overview_maps() {
        let day = |n| model::Day { day_number: n, ..Default::default() };
        let keys = map_status_keys("kyoto-2026", &[day(1), day(2)]);
        // check_map_status reads the results back in exactly this order.
        assert_eq!(
            keys,
            [
                "kyoto-2026/plan.png",
                "kyoto-2026/plan-logistics.png",
                "kyoto-2026/plan-excursion.png",
                "kyoto-2026/plan-airport.png",
                "kyoto-2026/day-1.png",
                "kyoto-2026/day-1-logistics.png",
                "kyoto-2026/day-1-away.png",
                "kyoto-2026/day-2.png",
                "kyoto-2026/day-2-logistics.png",
                "kyoto-2026/day-2-away.png",
            ]
        );
    }

    #[test]
    fn oauth_callback_follows_request_origin() {
        // Both deployed hosts must round-trip their own origin: redirect_uri is
        // sent to GitHub at login-start and must match the callback URL
        // registered on the OAuth App for that host.
        for host in ["travel.ahexagram.com", "trip-dashboard-rs.yanggf.workers.dev"] {
            let u = url::Url::parse(&format!("https://{host}/?plan=kyoto-2026")).unwrap();
            assert_eq!(
                request_origin(&u),
                format!("https://{host}")
            );
        }
    }

    #[test]
    fn dest_subquery_reads_the_slug_column() {
        let q = dest_subquery("jiufen-2026", "jiufen_2026");
        assert_eq!(
            q,
            "COALESCE((SELECT slug FROM plan_destinations WHERE plan_id = 'jiufen-2026' LIMIT 1), 'jiufen_2026')"
        );
        // plan_destinations has no `destination` column, and where an outer table has
        // one the name silently binds to THAT instead of erroring.
        assert!(!q.contains("SELECT destination"), "must not select a destination column: {q}");
    }

    #[test]
    fn safe_slug_accepts_valid() {
        assert!(is_safe_slug("okinawa-2026"));
        assert!(is_safe_slug("tokyo_2026"));
        assert!(is_safe_slug("a-b_c"));
    }

    #[test]
    fn safe_slug_rejects_invalid() {
        assert!(!is_safe_slug(""));
        assert!(!is_safe_slug("Tokyo")); // uppercase
        assert!(!is_safe_slug("plan;DROP")); // injection
        assert!(!is_safe_slug("a b")); // space
        assert!(!is_safe_slug("a.b")); // dot
        assert!(!is_safe_slug("'or'1'='1")); // SQL injection
    }

    #[test]
    fn grant_token_validator_accepts_lower_hex_only() {
        assert!(is_grant_token("0123456789abcdef0123456789abcdef"));
        assert!(!is_grant_token("0123456789ABCDEF0123456789ABCDEF"));
        assert!(!is_grant_token("short"));
        assert!(!is_grant_token("0123456789abcdef0123456789abcdeg"));
    }

    #[test]
    fn grant_csrf_verifies_action_and_token_scope() {
        let csrf = GrantCsrf::test();
        let create = csrf.create("okinawa-2026");
        assert!(csrf.verify_create("okinawa-2026", &create));
        assert!(!csrf.verify_create("tokyo-2026", &create));

        let token = "0123456789abcdef0123456789abcdef";
        let deactivate = csrf.deactivate("okinawa-2026", token);
        assert!(csrf.verify_deactivate("okinawa-2026", token, &deactivate));
        assert!(!csrf.verify_deactivate(
            "okinawa-2026",
            "ffffffffffffffffffffffffffffffff",
            &deactivate
        ));
    }

    // A valid 32-lowercase-hex token reused across the builder/decision tests.
    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn sql_quote_doubles_single_quotes() {
        assert_eq!(sql_quote("o'brien"), "o''brien");
        assert_eq!(sql_quote("plain"), "plain");
        assert_eq!(sql_quote("a'b'c"), "a''b''c");
        assert_eq!(sql_quote("'; DROP TABLE x;--"), "''; DROP TABLE x;--");
    }

    #[test]
    fn create_sql_has_where_exists_guard() {
        let sql = build_create_grant_sql("okinawa-2026", TEST_TOKEN, "yanggf8");
        assert!(sql.contains(
            "WHERE EXISTS (SELECT 1 FROM plans WHERE plan_id = 'okinawa-2026' \
             AND deleted_at IS NULL)"
        ));
        // Insert path sets the new row active and records the owner.
        assert!(sql.contains("'active'"));
        assert!(sql.contains("'yanggf8'"));
        assert!(sql.contains(&format!("'{TEST_TOKEN}'")));
    }

    #[test]
    fn deactivate_sql_keeps_active_guard() {
        let sql = build_deactivate_grant_sql("okinawa-2026", TEST_TOKEN, "yanggf8");
        assert!(sql.contains("status='inactive'"));
        // The guard that prevents re-deactivating an already-inactive row.
        assert!(sql.contains("AND status = 'active'"));
        assert!(sql.contains(&format!("token = '{TEST_TOKEN}'")));
    }

    #[test]
    fn create_sql_escapes_owner_login() {
        let sql = build_create_grant_sql("p", TEST_TOKEN, "o'brien");
        // sql_quote must be wired into the builder: the escaped form is present...
        assert!(sql.contains("'o''brien'"));
        // ...and the un-escaped bare form (which would break out of the string) is not.
        assert!(!sql.contains("'o'brien'"));
    }

    #[test]
    fn mint_grant_token_is_32_lowercase_hex() {
        // NOTE: host-side this exercises NATIVE getrandom. The WASM Web-Crypto (js
        // feature) path is proven by the live create smoke test, NOT by this test.
        let tok = mint_grant_token();
        assert!(
            is_grant_token(&tok),
            "minted token must pass is_grant_token: {tok}"
        );
    }

    #[test]
    fn decide_rejects_unsafe_slug() {
        let csrf = GrantCsrf::test();
        assert_eq!(
            decide_grant_post("/grants/create", "bad slug", "", "", &[], &csrf),
            GrantDecision::InvalidSlug
        );
        assert_eq!(
            decide_grant_post("/grants/deactivate", "bad slug", "", TEST_TOKEN, &[], &csrf),
            GrantDecision::InvalidSlug
        );
    }

    #[test]
    fn decide_rejects_bad_csrf_on_create() {
        let csrf = GrantCsrf::test();
        assert_eq!(
            decide_grant_post("/grants/create", "okinawa-2026", "wrong", "", &[], &csrf),
            GrantDecision::BadCsrf
        );
        let good = csrf.create("okinawa-2026");
        assert_eq!(
            decide_grant_post("/grants/create", "okinawa-2026", &good, "", &[], &csrf),
            GrantDecision::PlanCheckThenCreate {
                plan: "okinawa-2026".to_string()
            }
        );
    }

    #[test]
    fn decide_rejects_bad_token_format_on_deactivate() {
        let csrf = GrantCsrf::test();
        // Token format is checked before CSRF (matches source order).
        assert_eq!(
            decide_grant_post("/grants/deactivate", "okinawa-2026", "", "short", &[], &csrf),
            GrantDecision::InvalidToken
        );
    }

    #[test]
    fn decide_rejects_bad_csrf_on_deactivate() {
        let csrf = GrantCsrf::test();
        assert_eq!(
            decide_grant_post(
                "/grants/deactivate",
                "okinawa-2026",
                "wrong",
                TEST_TOKEN,
                &[],
                &csrf
            ),
            GrantDecision::BadCsrf
        );
        let good = csrf.deactivate("okinawa-2026", TEST_TOKEN);
        assert_eq!(
            decide_grant_post(
                "/grants/deactivate",
                "okinawa-2026",
                &good,
                TEST_TOKEN,
                &[],
                &csrf
            ),
            GrantDecision::Deactivate {
                plan: "okinawa-2026".to_string(),
                token: TEST_TOKEN.to_string()
            }
        );
    }

    #[test]
    fn decide_unknown_path_is_not_found() {
        let csrf = GrantCsrf::test();
        assert_eq!(
            decide_grant_post("/grants/wat", "okinawa-2026", "", "", &[], &csrf),
            GrantDecision::NotFound
        );
    }

    #[test]
    fn placeholder_png_decodes() {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = !0u32;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
                }
            }
            !crc
        }
        fn adler32(bytes: &[u8]) -> u32 {
            let (mut a, mut b) = (1u32, 0u32);
            for &x in bytes {
                a = (a + u32::from(x)) % 65521;
                b = (b + a) % 65521;
            }
            (b << 16) | a
        }
        let be = |s: &[u8]| u32::from_be_bytes([s[0], s[1], s[2], s[3]]);

        let png = PLACEHOLDER_PNG;
        assert_eq!(&png[..8], &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
        // Walk the chunks: every CRC must match its type + data.
        let mut chunks = Vec::new();
        let mut at = 8;
        while at < png.len() {
            let len = be(&png[at..]) as usize;
            let body = &png[at + 4..at + 8 + len];
            assert_eq!(be(&png[at + 8 + len..]), crc32(body), "CRC of {:?}", &body[..4]);
            chunks.push((&body[..4], &body[4..]));
            at += 12 + len;
        }
        assert_eq!(at, png.len(), "trailing bytes after IEND");
        let types: Vec<&[u8]> = chunks.iter().map(|(t, _)| *t).collect();
        assert_eq!(types, [&b"IHDR"[..], b"IDAT", b"IEND"]);

        // IHDR: 1×1, 8-bit RGBA, no interlace.
        assert_eq!(chunks[0].1, &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
        // IDAT: zlib header, ONE final stored block holding exactly the 1×1
        // RGBA scanline (filter byte + 4 bytes), then its adler32.
        let z = chunks[1].1;
        assert_eq!(&z[..2], &[0x78, 0x01]);
        assert_eq!(u16::from_be_bytes([z[0], z[1]]) % 31, 0, "zlib FCHECK");
        assert_eq!(z[2], 0x01, "BFINAL=1, BTYPE=00 (stored)");
        let len = u16::from_le_bytes([z[3], z[4]]);
        assert_eq!(u16::from_le_bytes([z[5], z[6]]), !len);
        let raw = &z[7..7 + len as usize];
        assert_eq!(raw, &[0, 0, 0, 0, 0], "filter 0 + transparent pixel");
        assert_eq!(be(&z[7 + len as usize..]), adler32(raw));
        assert_eq!(z.len(), 7 + len as usize + 4);
    }

    #[test]
    fn owner_login_href_preserves_plan_target() {
        assert_eq!(
            owner_login_href_for_plan("okinawa-2026", "zh"),
            "/auth/login?next=%2F%3Fplan%3Dokinawa-2026"
        );
    }

    #[test]
    fn owner_login_href_preserves_language_but_not_token() {
        assert_eq!(
            owner_login_href_for_plan("okinawa-2026", "en"),
            "/auth/login?next=%2F%3Fplan%3Dokinawa-2026%26lang%3Den"
        );
    }
}
