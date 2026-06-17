//! The hosted-checkout page, confirm flow, headless complete hook, and session
//! expiry over HTTP (spec §10, WS-G). These drive the *packaged* cascade
//! fixtures (`fixtures/cascades/`) — the same set the shipped binary embeds.

mod common;

use axum::http::StatusCode;
use axum::http::header::LOCATION;
use common::{create, get_ok, packaged_fixtures_dir, server_with_cascades};
use serde_json::{Value, json};

/// Create a payment-mode checkout session with a `$29.00` line item and the
/// given `success_url`, returning its id.
async fn payment_session(server: &axum_test::TestServer, success_url: &str) -> String {
    let product = create(server, "/v1/products", &[("name", "Pro Plan")]).await;
    let product_id = product["id"].as_str().unwrap().to_string();
    let price = create(
        server,
        "/v1/prices",
        &[
            ("product", &product_id),
            ("currency", "usd"),
            ("unit_amount", "2900"),
        ],
    )
    .await;
    let price_id = price["id"].as_str().unwrap().to_string();
    let session = create(
        server,
        "/v1/checkout/sessions",
        &[
            ("mode", "payment"),
            ("success_url", success_url),
            ("line_items[0][price]", &price_id),
            ("customer_email", "buyer@example.com"),
        ],
    )
    .await;
    session["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn checkout_page_renders_for_an_open_session() {
    let server = server_with_cascades(packaged_fixtures_dir());
    let id = payment_session(&server, "https://shop.test/done").await;

    let res = server.get(&format!("/checkout/{id}")).await;
    assert_eq!(res.status_code(), StatusCode::OK, "{}", res.text());
    let ct = res.header("content-type");
    assert!(
        ct.to_str().unwrap().starts_with("text/html"),
        "content-type: {ct:?}"
    );
    let html = res.text();
    assert!(html.contains("$29.00"), "shows the total: {html}");
    assert!(html.contains("buyer@example.com"), "prefills email");
    assert!(
        html.contains(&format!("/checkout/{id}/confirm")),
        "posts to confirm"
    );
    assert!(html.contains("4242 4242 4242 4242"), "quick-fill buttons");
}

#[tokio::test]
async fn checkout_page_404s_for_missing_session() {
    let server = server_with_cascades(packaged_fixtures_dir());
    let res = server.get("/checkout/cs_does_not_exist").await;
    assert_eq!(res.status_code(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn confirm_with_success_card_redirects_and_completes() {
    let server = server_with_cascades(packaged_fixtures_dir());
    let id = payment_session(&server, "https://shop.test/done?cs={CHECKOUT_SESSION_ID}").await;

    let res = server
        .post(&format!("/checkout/{id}/confirm"))
        .form(&[("card_number", "4242 4242 4242 4242")])
        .await;
    assert_eq!(res.status_code(), StatusCode::SEE_OTHER, "{}", res.text());
    let location = res.headers().get(LOCATION).unwrap().to_str().unwrap();
    assert_eq!(location, format!("https://shop.test/done?cs={id}"));

    // The session reads back complete/paid with a succeeded payment_intent.
    let session = get_ok(&server, &format!("/v1/checkout/sessions/{id}")).await;
    assert_eq!(session["status"], json!("complete"));
    assert_eq!(session["payment_status"], json!("paid"));
    let pi_id = session["payment_intent"].as_str().unwrap().to_string();
    let pi = get_ok(&server, &format!("/v1/payment_intents/{pi_id}")).await;
    assert_eq!(pi["status"], json!("succeeded"));
    assert_eq!(pi["amount"], json!(2900));
    let charge_id = pi["latest_charge"].as_str().unwrap().to_string();
    let charge = get_ok(&server, &format!("/v1/charges/{charge_id}")).await;
    assert_eq!(charge["status"], json!("succeeded"));
}

#[tokio::test]
async fn confirm_with_declined_card_re_renders_with_the_message() {
    let server = server_with_cascades(packaged_fixtures_dir());
    let id = payment_session(&server, "https://shop.test/done").await;

    let res = server
        .post(&format!("/checkout/{id}/confirm"))
        .form(&[("card_number", "4000 0000 0000 0002")])
        .await;
    assert_eq!(res.status_code(), StatusCode::OK, "no redirect on decline");
    assert!(
        res.text().contains("Your card was declined."),
        "shows the Stripe-worded decline"
    );

    // The session is untouched — still open and payable.
    let session = get_ok(&server, &format!("/v1/checkout/sessions/{id}")).await;
    assert_eq!(session["status"], json!("open"));
    assert_eq!(session["payment_status"], json!("unpaid"));
}

#[tokio::test]
async fn headless_complete_succeeds_with_4242() {
    let server = server_with_cascades(packaged_fixtures_dir());
    let id = payment_session(&server, "https://shop.test/done").await;

    let res = server
        .post(&format!("/_config/checkout/{id}/complete"))
        .json(&json!({ "card_number": "4242424242424242" }))
        .await;
    assert_eq!(res.status_code(), StatusCode::OK, "{}", res.text());
    let body = res.json::<Value>();
    assert_eq!(body["outcome"], json!("success"));
    assert_eq!(body["fixture"], json!("checkout.complete.card_success"));
    assert_eq!(
        body["events_emitted"],
        json!(["checkout.session.completed"])
    );
    assert_eq!(body["session"]["status"], json!("complete"));
}

#[tokio::test]
async fn headless_complete_declines_with_0002() {
    let server = server_with_cascades(packaged_fixtures_dir());
    let id = payment_session(&server, "https://shop.test/done").await;

    let res = server
        .post(&format!("/_config/checkout/{id}/complete"))
        .json(&json!({ "card_number": "4000000000000002" }))
        .await;
    assert_eq!(res.status_code(), StatusCode::OK, "{}", res.text());
    let body = res.json::<Value>();
    assert_eq!(body["outcome"], json!("declined"));
    assert_eq!(body["fixture"], json!("checkout.complete.card_declined"));
    assert_eq!(
        body["events_emitted"],
        json!(["payment_intent.payment_failed", "charge.failed"]),
    );
    // The declined path leaves the session open (no completion).
    assert_eq!(body["session"]["status"], json!("open"));
}

#[tokio::test]
async fn unpaid_session_expires_on_clock_advance() {
    let server = server_with_cascades(packaged_fixtures_dir());
    let id = payment_session(&server, "https://shop.test/done").await;
    let session = get_ok(&server, &format!("/v1/checkout/sessions/{id}")).await;
    let expires_at = session["expires_at"].as_i64().unwrap();

    // Advance just past the 24-hour expiry window.
    let res = server
        .post("/_config/clock/advance")
        .json(&json!({ "to_unix": expires_at + 1 }))
        .await;
    assert_eq!(res.status_code(), StatusCode::OK, "{}", res.text());
    let report = res.json::<Value>();
    assert_eq!(
        report["events_emitted"].as_array().unwrap().len(),
        1,
        "exactly one expiry event"
    );

    // The session now reads expired.
    let after = get_ok(&server, &format!("/v1/checkout/sessions/{id}")).await;
    assert_eq!(after["status"], json!("expired"));

    // And the event is visible with the right type.
    let events = get_ok(&server, "/v1/events").await;
    let types: Vec<&str> = events["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert!(
        types.contains(&"checkout.session.expired"),
        "expired event emitted: {types:?}"
    );
}

#[tokio::test]
async fn completed_session_does_not_expire() {
    let server = server_with_cascades(packaged_fixtures_dir());
    let id = payment_session(&server, "https://shop.test/done").await;
    server
        .post(&format!("/_config/checkout/{id}/complete"))
        .json(&json!({ "card_number": "4242424242424242" }))
        .await;
    let session = get_ok(&server, &format!("/v1/checkout/sessions/{id}")).await;
    let expires_at = session["expires_at"].as_i64().unwrap();

    let res = server
        .post("/_config/clock/advance")
        .json(&json!({ "to_unix": expires_at + 1 }))
        .await;
    // A completed session is no longer open, so nothing expires.
    assert_eq!(res.json::<Value>()["events_emitted"], json!([]));
    let after = get_ok(&server, &format!("/v1/checkout/sessions/{id}")).await;
    assert_eq!(after["status"], json!("complete"));
}
