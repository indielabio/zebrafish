//! `POST /_config/checkout/{id}/complete` (spec §9, WS-G #70).
//!
//! The headless twin of the hosted page's confirm flow: it resolves a card and
//! runs the same `checkout.complete` cascade, but returns JSON instead of HTML.
//! Integration tests and WS-I's emulator-target runner drive checkout this way,
//! without a browser.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::header::CONTENT_TYPE;
use serde_json::{Value, json};
use zebrafish_core::{ChargeContext, RequestCtx, card_outcome};

use crate::cascades::complete_checkout;
use crate::error::{ApiResult, StripeError};
use crate::form::parse_body;
use crate::resource::resource_missing;
use crate::state::AppState;

/// `POST /_config/checkout/{id}/complete` — body `{ card_number, email? }`.
/// Resolves the card, fires the `checkout.complete` cascade, and returns the
/// resolved outcome, the fixture that ran, the emitted event ids, and the
/// post-cascade session.
pub async fn complete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let content_type = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
    let input =
        parse_body(content_type, &body).map_err(|e| StripeError::invalid_request(e.to_string()))?;
    let pan = input
        .get("card_number")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let outcome = card_outcome(pan, ChargeContext::Initial);

    let mut world = state.world();
    let ctx = RequestCtx {
        request_id: Some(world.new_id("req")),
        idempotency_key: None,
    };
    let cascade = complete_checkout(&mut world, &id, &outcome, &ctx)?;

    let session = world
        .get_live_object(&id)?
        .ok_or_else(|| resource_missing("checkout.session", &id))?;
    let events_emitted: Vec<&str> = cascade.events.iter().map(|e| e.type_.as_str()).collect();

    Ok(Json(json!({
        "outcome": outcome.label(),
        "fixture": cascade.fixture_id,
        "events_emitted": events_emitted,
        "session": session,
    })))
}
