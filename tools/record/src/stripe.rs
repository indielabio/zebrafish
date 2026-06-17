//! Fetch authoritative final object states from the real Stripe API.
//!
//! The captured events already embed object snapshots, but the *last* event for
//! an object isn't always its final state. When a secret key is available we
//! re-GET each object so the `create` steps reflect the settled object.

use serde_json::Value;

/// Map a Stripe object type to its `/v1` collection path.
fn collection_path(object_type: &str) -> Option<&'static str> {
    Some(match object_type {
        "customer" => "customers",
        "subscription" => "subscriptions",
        "invoice" => "invoices",
        "payment_intent" => "payment_intents",
        "charge" => "charges",
        "payment_method" => "payment_methods",
        "checkout.session" => "checkout/sessions",
        "price" => "prices",
        "product" => "products",
        _ => return None,
    })
}

/// GET `https://api.stripe.com/v1/<collection>/<id>` with the secret key.
/// Returns `None` (and warns) for unsupported types or any request failure, so
/// the caller falls back to the event-embedded snapshot.
pub fn fetch_object(
    client: &reqwest::blocking::Client,
    secret_key: &str,
    object_type: &str,
    id: &str,
) -> Option<Value> {
    let collection = collection_path(object_type)?;
    let url = format!("https://api.stripe.com/v1/{collection}/{id}");
    let resp = client
        .get(&url)
        .bearer_auth(secret_key)
        .send()
        .inspect_err(|e| eprintln!("warning: fetch {id} failed: {e}"))
        .ok()?;
    if !resp.status().is_success() {
        eprintln!("warning: fetch {id} returned {}", resp.status());
        return None;
    }
    resp.json::<Value>()
        .inspect_err(|e| eprintln!("warning: decode {id} failed: {e}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_path_covers_recorded_types() {
        assert_eq!(collection_path("subscription"), Some("subscriptions"));
        assert_eq!(
            collection_path("checkout.session"),
            Some("checkout/sessions")
        );
        assert_eq!(collection_path("event"), None);
    }
}
