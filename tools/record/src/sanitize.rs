//! Turn real Stripe JSON into cascade-template form (spec §7.4).
//!
//! Three transforms, all deterministic so a recording sanitizes the same way
//! every run:
//!
//! 1. **IDs → bindings.** Every real prefixed id (`cus_…`, `sub_…`, …) maps to a
//!    stable binding name derived from its object type. An object's *own* id
//!    becomes `{{id:<prefix>}}` (a fresh id from the world RNG at replay); every
//!    *reference* to another object becomes `{{<binding>.id}}`.
//! 2. **Timestamps → `{{now}}`-relative.** Unix-second integers are rewritten
//!    against the earliest timestamp seen (which becomes `{{now}}`); later ones
//!    become `{{now + <delta>s}}`. The human curates `s` into `30d`/intervals.
//! 3. **PII / account ids stripped.** Emails become `{{faker.email(...)}}`,
//!    `client_secret` becomes `{{faker.client_secret(...)}}`, and `acct_…`
//!    Connect ids become `null` (zebrafish never emits them).

use std::collections::BTreeMap;

use serde_json::{Map, Value};

/// Known Stripe id prefixes → the canonical binding base for that object type.
/// Covers every prefix zebrafish emits, plus read-only ones a recording may
/// reference. The prefix is the substring before the first `_`.
const PREFIX_BINDINGS: &[(&str, &str)] = &[
    ("cus", "customer"),
    ("sub", "subscription"),
    ("si", "item"),
    ("in", "invoice"),
    ("pi", "payment_intent"),
    ("ch", "charge"),
    ("pm", "payment_method"),
    ("cs", "session"),
    ("price", "price"),
    ("prod", "product"),
    ("we", "webhook_endpoint"),
];

/// Object keys whose value is an email address (PII).
const EMAIL_KEYS: &[&str] = &["email", "customer_email", "receipt_email"];

/// Plausible window for a unix-second timestamp: 2014-05..2033-05. Stripe
/// monetary amounts are in cents and never reach 1.4e9, so a bare range check
/// distinguishes timestamps from amounts without needing per-key allowlists.
const TS_MIN: i64 = 1_400_000_000;
const TS_MAX: i64 = 2_000_000_000;

/// The binding base for an id's prefix, or `None` if the prefix is unknown.
#[must_use]
pub fn binding_base(id: &str) -> Option<&'static str> {
    let prefix = id.split('_').next()?;
    PREFIX_BINDINGS
        .iter()
        .find(|(p, _)| *p == prefix)
        .map(|(_, base)| *base)
}

/// The `{{id:<prefix>}}` prefix for an id, or `None` if unknown.
fn id_prefix(id: &str) -> Option<&str> {
    let prefix = id.split('_').next()?;
    PREFIX_BINDINGS
        .iter()
        .any(|(p, _)| *p == prefix)
        .then_some(prefix)
}

/// A real-id → binding-name map, assigned in first-seen order. Multiple objects
/// of one type get numeric suffixes (`charge`, `charge_2`, …).
#[derive(Debug, Default)]
pub struct IdMap {
    by_id: BTreeMap<String, String>,
    type_counts: BTreeMap<String, usize>,
}

impl IdMap {
    /// Register every Stripe id found anywhere in `value`, in document order.
    pub fn discover(&mut self, value: &Value) {
        match value {
            Value::String(s) => self.register(s),
            Value::Array(items) => items.iter().for_each(|v| self.discover(v)),
            Value::Object(map) => map.values().for_each(|v| self.discover(v)),
            _ => {}
        }
    }

    fn register(&mut self, id: &str) {
        if self.by_id.contains_key(id) {
            return;
        }
        let Some(base) = binding_base(id) else { return };
        let count = self.type_counts.entry(base.to_string()).or_default();
        *count += 1;
        let binding = if *count == 1 {
            base.to_string()
        } else {
            format!("{base}_{count}")
        };
        self.by_id.insert(id.to_string(), binding);
    }

    /// The binding assigned to a real id, if any.
    #[must_use]
    pub fn binding_of(&self, id: &str) -> Option<&str> {
        self.by_id.get(id).map(String::as_str)
    }
}

/// Rewrites unix-second timestamps relative to the earliest one seen.
#[derive(Debug, Clone, Copy)]
pub struct TimeBase {
    base: i64,
}

impl TimeBase {
    /// Build a base from the smallest plausible timestamp anywhere in `value`.
    /// Falls back to `0` (so every timestamp becomes a positive offset) when a
    /// recording contains none.
    #[must_use]
    pub fn from(value: &Value) -> Self {
        let mut min: Option<i64> = None;
        Self::scan(value, &mut min);
        Self {
            base: min.unwrap_or(0),
        }
    }

    fn scan(value: &Value, min: &mut Option<i64>) {
        match value {
            Value::Number(n) => {
                if let Some(t) = n.as_i64()
                    && is_timestamp(t)
                {
                    *min = Some(min.map_or(t, |m| m.min(t)));
                }
            }
            Value::Array(items) => items.iter().for_each(|v| Self::scan(v, min)),
            Value::Object(map) => map.values().for_each(|v| Self::scan(v, min)),
            _ => {}
        }
    }

    /// The template for a timestamp: `{{now}}` at the base, else `{{now + Ns}}`.
    #[must_use]
    pub fn template_for(&self, t: i64) -> String {
        let delta = t - self.base;
        if delta <= 0 {
            "{{now}}".to_string()
        } else {
            format!("{{{{now + {delta}s}}}}")
        }
    }
}

#[must_use]
fn is_timestamp(t: i64) -> bool {
    (TS_MIN..=TS_MAX).contains(&t)
}

/// Sanitize one object's state into templated form. `own_id` is the object's own
/// id (its `id` field), which becomes `{{id:<prefix>}}` instead of a reference.
#[must_use]
pub fn templatize(value: &Value, own_id: Option<&str>, ids: &IdMap, time: &TimeBase) -> Value {
    walk(value, None, own_id, ids, time)
}

fn walk(
    value: &Value,
    key: Option<&str>,
    own_id: Option<&str>,
    ids: &IdMap,
    time: &TimeBase,
) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), walk(v, Some(k), own_id, ids, time));
            }
            Value::Object(out)
        }
        // Arrays carry the parent key down so element-level decisions (e.g. a
        // list of ids under `payment_method_types`) keep their context.
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| walk(v, key, own_id, ids, time))
                .collect(),
        ),
        Value::String(s) => walk_string(s, key, own_id, ids),
        Value::Number(n) => match n.as_i64() {
            Some(t) if is_timestamp(t) => Value::String(time.template_for(t)),
            _ => value.clone(),
        },
        _ => value.clone(),
    }
}

fn walk_string(s: &str, key: Option<&str>, own_id: Option<&str>, ids: &IdMap) -> Value {
    // Connect account ids: zebrafish never emits them — strip to null.
    if s.starts_with("acct_") {
        return Value::Null;
    }
    // The object's own id becomes a fresh RNG id at replay.
    if own_id == Some(s)
        && let Some(prefix) = id_prefix(s)
    {
        return Value::String(format!("{{{{id:{prefix}}}}}"));
    }
    // A reference to any known object becomes that binding's id.
    if let Some(binding) = ids.binding_of(s) {
        return Value::String(format!("{{{{{binding}.id}}}}"));
    }
    // PII: emails and client secrets become faker calls (human verifies the
    // referenced binding exists when finalizing).
    if key.is_some_and(|k| EMAIL_KEYS.contains(&k)) && s.contains('@') {
        return Value::String("{{faker.email(customer.name)}}".to_string());
    }
    if key == Some("client_secret") {
        return Value::String("{{faker.client_secret(payment_intent.id)}}".to_string());
    }
    Value::String(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn binding_base_maps_known_prefixes_and_ignores_others() {
        assert_eq!(binding_base("cus_abc123"), Some("customer"));
        assert_eq!(binding_base("cs_test_xyz"), Some("session"));
        assert_eq!(binding_base("price_123"), Some("price"));
        assert_eq!(binding_base("prod_123"), Some("product"));
        assert_eq!(binding_base("evt_123"), None); // events aren't bound objects
        assert_eq!(binding_base("usd"), None);
        assert_eq!(binding_base("Pro Plan"), None);
    }

    #[test]
    fn idmap_assigns_stable_suffixed_bindings_in_order() {
        let mut ids = IdMap::default();
        ids.discover(&json!({
            "customer": "cus_1",
            "charges": ["ch_1", "ch_2"],
            "dup": "cus_1",
        }));
        assert_eq!(ids.binding_of("cus_1"), Some("customer"));
        assert_eq!(ids.binding_of("ch_1"), Some("charge"));
        assert_eq!(ids.binding_of("ch_2"), Some("charge_2"));
        // An unregistered id has no binding.
        assert_eq!(ids.binding_of("ch_9"), None);
    }

    #[test]
    fn own_id_becomes_fresh_id_and_references_become_bindings() {
        let mut ids = IdMap::default();
        let state = json!({
            "id": "in_self",
            "object": "invoice",
            "customer": "cus_42",
            "subscription": "sub_7",
        });
        ids.discover(&state);
        let time = TimeBase::from(&state);
        let out = templatize(&state, Some("in_self"), &ids, &time);
        assert_eq!(out["id"], json!("{{id:in}}"));
        assert_eq!(out["customer"], json!("{{customer.id}}"));
        assert_eq!(out["subscription"], json!("{{subscription.id}}"));
        assert_eq!(out["object"], json!("invoice"));
    }

    #[test]
    fn timestamps_rewrite_relative_to_the_earliest() {
        let state = json!({
            "created": 1_700_000_000,
            "period_start": 1_700_000_000,
            "period_end": 1_700_000_000 + 2_592_000, // +30d
            "amount_due": 5800, // not a timestamp
        });
        let ids = IdMap::default();
        let time = TimeBase::from(&state);
        let out = templatize(&state, None, &ids, &time);
        assert_eq!(out["created"], json!("{{now}}"));
        assert_eq!(out["period_start"], json!("{{now}}"));
        assert_eq!(out["period_end"], json!("{{now + 2592000s}}"));
        assert_eq!(out["amount_due"], json!(5800));
    }

    #[test]
    fn pii_and_account_ids_are_stripped() {
        let state = json!({
            "id": "cus_1",
            "object": "customer",
            "email": "jenny.rosen@example.com",
            "name": "Pro Plan", // a name key that is not obviously PII stays
            "on_behalf_of": "acct_connected",
        });
        let mut ids = IdMap::default();
        ids.discover(&state);
        let time = TimeBase::from(&state);
        let out = templatize(&state, Some("cus_1"), &ids, &time);
        assert_eq!(out["email"], json!("{{faker.email(customer.name)}}"));
        assert_eq!(out["on_behalf_of"], Value::Null);
        assert_eq!(out["name"], json!("Pro Plan"));
    }
}
