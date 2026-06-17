//! The fake hosted Checkout page + confirm flow (spec §10, WS-G #68/#69).
//!
//! These are the only browser-facing, `text/html` routes in zebrafish. They are
//! mounted on the *outer* router (`lib.rs`), so — unlike `/v1` — they are
//! unauthenticated by construction: a real browser following a session `url`
//! carries no `sk_test_*` key.
//!
//! The page is dependency-free HTML built with `format!`; the confirm POST
//! resolves the entered PAN through the one [`card_outcome`] resolver (spec §9)
//! and runs the `checkout.complete` cascade with the outcome in context. A
//! success redirects (303) to the merchant's `success_url`; a decline
//! re-renders the page with Stripe's customer-facing wording.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::header::CONTENT_TYPE;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use serde_json::Value;
use zebrafish_core::{CardOutcome, ChargeContext, RequestCtx, World, card_outcome};

use crate::cascades::complete_checkout;
use crate::error::{ApiResult, StripeError};
use crate::form::parse_body;
use crate::resource::resource_missing;
use crate::state::AppState;

/// Mount the browser-facing checkout routes (nested under `/checkout`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/{id}", get(page))
        .route("/{id}/confirm", post(confirm))
}

/// `GET /checkout/{id}` (#68) — the hosted checkout page for an open session.
async fn page(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Html<String>> {
    let world = state.world();
    let session = open_session(&world, &id)?;
    Ok(Html(render_page(&id, &session, None)))
}

/// `POST /checkout/{id}/confirm` (#69) — resolve the entered card and either
/// complete the session (303 → `success_url`) or re-render with the decline.
async fn confirm(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    let content_type = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
    let form =
        parse_body(content_type, &body).map_err(|e| StripeError::invalid_request(e.to_string()))?;
    let pan = form
        .get("card_number")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let outcome = card_outcome(pan, ChargeContext::Initial);

    let mut world = state.world();
    let session = open_session(&world, &id)?;
    let ctx = RequestCtx {
        request_id: Some(world.new_id("req")),
        idempotency_key: None,
    };

    // Run the cascade for both outcomes: success completes the session, decline
    // records the failed payment_intent/charge (its fixture makes no session
    // change). The card outcome rides in the context so the right fixture wins.
    complete_checkout(&mut world, &id, &outcome, &ctx)?;

    match &outcome {
        CardOutcome::Success => {
            let dest = session
                .get("success_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .replace("{CHECKOUT_SESSION_ID}", &id);
            // No success_url configured: show a minimal confirmation rather than
            // redirect to an empty location.
            if dest.is_empty() {
                Ok(Html(render_paid(&id)).into_response())
            } else {
                Ok(Redirect::to(&dest).into_response())
            }
        }
        CardOutcome::Decline { message, .. } => {
            Ok(Html(render_page(&id, &session, Some(message))).into_response())
        }
    }
}

/// Load a session that exists and is still `open`; 404 otherwise (a missing,
/// completed, or expired session has no payable page).
// StripeError is the WS-B error model, built once per request (same rationale
// as the Resource trait's allow).
#[allow(clippy::result_large_err)]
fn open_session(world: &World, id: &str) -> ApiResult<Value> {
    world
        .get_live_object(id)?
        .filter(|s| s.get("object").and_then(Value::as_str) == Some("checkout.session"))
        .filter(|s| s.get("status").and_then(Value::as_str) == Some("open"))
        .ok_or_else(|| resource_missing("checkout.session", id))
}

/// The magic test cards surfaced as quick-fill buttons (spec §9). Labels are
/// the buyer-facing behaviour, not the PAN.
const QUICK_FILL: &[(&str, &str)] = &[
    ("4242 4242 4242 4242", "Success"),
    ("4000 0000 0000 0002", "Generic decline"),
    ("4000 0000 0000 9995", "Insufficient funds"),
    ("4000 0000 0000 0341", "Fails on renewal"),
];

/// Render the checkout page. `error`, when present, is the Stripe-worded
/// decline message shown above the form.
fn render_page(id: &str, session: &Value, error: Option<&str>) -> String {
    let amount = session.get("amount_total").and_then(Value::as_i64);
    let currency = session
        .get("currency")
        .and_then(Value::as_str)
        .unwrap_or("usd");
    let email = session
        .get("customer_email")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let total = format_amount(amount, currency);
    let error_html = error
        .map(|msg| format!(r#"<p class="error" role="alert">{}</p>"#, escape(msg)))
        .unwrap_or_default();
    let quick_fill = QUICK_FILL
        .iter()
        .map(|(pan, label)| {
            format!(
                r#"<button type="button" class="quick" data-pan="{pan}" onclick="fill('{pan}')">{label}</button>"#,
                pan = escape(pan),
                label = escape(label),
            )
        })
        .collect::<String>();

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>zebrafish test checkout</title>
  <style>
    :root {{ color-scheme: light dark; }}
    body {{ font-family: system-ui, sans-serif; margin: 0; background: #f6f8fa;
            display: flex; justify-content: center; padding: 2rem; }}
    main {{ background: #fff; border-radius: 12px; box-shadow: 0 1px 6px rgba(0,0,0,.1);
            max-width: 26rem; width: 100%; padding: 1.5rem 1.75rem; }}
    .banner {{ font-size: .75rem; font-weight: 600; letter-spacing: .04em;
               text-transform: uppercase; color: #635bff; margin: 0 0 .5rem; }}
    .total {{ font-size: 2rem; font-weight: 700; margin: 0 0 1.25rem; }}
    label {{ display: block; font-size: .8rem; font-weight: 600; margin: .75rem 0 .25rem; }}
    input {{ width: 100%; box-sizing: border-box; padding: .6rem .7rem; font-size: 1rem;
             border: 1px solid #d0d4d9; border-radius: 8px; }}
    .row {{ display: flex; gap: .75rem; }}
    .row > div {{ flex: 1; }}
    button[type=submit] {{ margin-top: 1.25rem; width: 100%; padding: .7rem; font-size: 1rem;
            font-weight: 600; color: #fff; background: #635bff; border: 0; border-radius: 8px;
            cursor: pointer; }}
    .quick {{ font-size: .75rem; padding: .35rem .55rem; margin: .25rem .25rem 0 0;
              border: 1px solid #d0d4d9; border-radius: 999px; background: #fff; cursor: pointer; }}
    .quick-fill {{ margin-top: 1rem; }}
    .quick-fill p {{ font-size: .75rem; color: #6b7280; margin: 0 0 .25rem; }}
    .error {{ background: #fdecea; color: #b3261e; padding: .6rem .7rem; border-radius: 8px;
              font-size: .85rem; margin: 0 0 1rem; }}
  </style>
</head>
<body>
  <main>
    <p class="banner">zebrafish test checkout</p>
    <p class="total">{total}</p>
    {error_html}
    <form method="post" action="/checkout/{id}/confirm">
      <label for="email">Email</label>
      <input id="email" name="email" type="email" value="{email}" autocomplete="email">

      <label for="card_number">Card number</label>
      <input id="card_number" name="card_number" inputmode="numeric" autocomplete="cc-number"
             placeholder="4242 4242 4242 4242" required>

      <div class="row">
        <div>
          <label for="exp">Expiry</label>
          <input id="exp" name="exp" placeholder="12 / 34" autocomplete="cc-exp">
        </div>
        <div>
          <label for="cvc">CVC</label>
          <input id="cvc" name="cvc" inputmode="numeric" placeholder="123" autocomplete="cc-csc">
        </div>
      </div>

      <button type="submit">Pay {total}</button>
    </form>

    <div class="quick-fill">
      <p>Test cards</p>
      {quick_fill}
    </div>
  </main>
  <script>
    function fill(pan) {{ document.getElementById('card_number').value = pan; }}
  </script>
</body>
</html>
"#,
        total = escape(&total),
        error_html = error_html,
        id = escape(id),
        email = escape(email),
        quick_fill = quick_fill,
    )
}

/// A minimal confirmation page for a successful session with no `success_url`.
fn render_paid(id: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Payment complete</title></head>
<body style="font-family:system-ui,sans-serif;text-align:center;padding:3rem">
  <h1>Payment complete</h1>
  <p>Checkout session <code>{id}</code> is now paid.</p>
</body></html>
"#,
        id = escape(id),
    )
}

/// Format a minor-unit amount for display (`2900`, `"usd"` → `"$29.00"`).
/// Unknown currencies fall back to a `CODE 12.34` shape; a missing amount reads
/// as the currency code alone.
fn format_amount(amount: Option<i64>, currency: &str) -> String {
    let Some(amount) = amount else {
        return currency.to_uppercase();
    };
    let symbol = match currency {
        "usd" | "cad" | "aud" => "$",
        "eur" => "€",
        "gbp" => "£",
        "jpy" => "¥",
        _ => "",
    };
    // JPY and friends are zero-decimal; everything else here is two-decimal.
    if currency == "jpy" {
        return format!("{symbol}{amount}");
    }
    let whole = amount / 100;
    let cents = (amount % 100).abs();
    if symbol.is_empty() {
        format!("{} {whole}.{cents:02}", currency.to_uppercase())
    } else {
        format!("{symbol}{whole}.{cents:02}")
    }
}

/// Minimal HTML-attribute/text escaping for interpolated session values.
fn escape(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&#39;".to_string(),
            other => other.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn amount_formats_by_currency() {
        assert_eq!(format_amount(Some(2900), "usd"), "$29.00");
        assert_eq!(format_amount(Some(2900), "eur"), "€29.00");
        assert_eq!(format_amount(Some(500), "jpy"), "¥500");
        assert_eq!(format_amount(Some(1234), "sek"), "SEK 12.34");
        assert_eq!(format_amount(None, "usd"), "USD");
    }

    #[test]
    fn page_shows_total_email_and_quick_fill() {
        let session = json!({
            "object": "checkout.session",
            "status": "open",
            "amount_total": 2900,
            "currency": "usd",
            "customer_email": "buyer@example.com",
            "success_url": "https://shop.test/done",
        });
        let html = render_page("cs_test_1", &session, None);
        assert!(html.contains("$29.00"));
        assert!(html.contains("buyer@example.com"));
        assert!(html.contains(r#"action="/checkout/cs_test_1/confirm""#));
        assert!(html.contains("4242 4242 4242 4242"));
        assert!(
            !html.contains("role=\"alert\""),
            "no error banner by default"
        );
    }

    #[test]
    fn page_renders_decline_message() {
        let session = json!({
            "object": "checkout.session", "status": "open",
            "amount_total": 2900, "currency": "usd",
        });
        let html = render_page("cs_x", &session, Some("Your card was declined."));
        assert!(html.contains("Your card was declined."));
        assert!(html.contains("role=\"alert\""));
    }

    #[test]
    fn escape_neutralizes_markup() {
        assert_eq!(escape(r#"<b>"x"</b>"#), "&lt;b&gt;&quot;x&quot;&lt;/b&gt;");
    }
}
