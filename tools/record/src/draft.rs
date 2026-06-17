//! Assemble a draft `*.cascade.json` from captured events + fetched object
//! states, then validate it against `fixtures/cascade.schema.json`.
//!
//! The output is a *draft*: it lays out a `create` step per recorded object and
//! an `emit` step per recorded event, in order, with every id/timestamp/PII
//! field already templated. A human then curates it — converting some `create`s
//! into `update`s, filling `when` clauses, and trimming fields — before it lands
//! in `fixtures/cascades/`. This tool deliberately never emits `update` steps:
//! deciding which mutations matter is the judgment a human recording brings.

use serde_json::{Map, Value, json};
use zebrafish_core::cascade::fixture::CascadeFixture;

use crate::sanitize::{self, IdMap, TimeBase};

/// A fetched final object state, already keyed by its real id.
pub struct RecordedObject {
    pub id: String,
    pub state: Value,
}

/// Everything needed to assemble one draft fixture.
pub struct DraftInput<'a> {
    pub id: &'a str,
    pub trigger: &'a str,
    pub api_version: &'a str,
    pub recorded_at: Option<&'a str>,
    /// Captured events, in delivery order.
    pub events: &'a [Value],
    /// Final object states to render as `create` steps, in the order they
    /// should appear.
    pub objects: &'a [RecordedObject],
}

/// Build the draft fixture document.
#[must_use]
pub fn assemble(input: &DraftInput) -> Value {
    // Discover every id across both the objects and the events so references in
    // one resolve to bindings defined by another.
    let mut ids = IdMap::default();
    for obj in input.objects {
        ids.discover(&obj.state);
    }
    for ev in input.events {
        ids.discover(ev);
    }

    // Timestamps rewrite against the earliest moment anywhere in the recording.
    let mut time_root = Value::Array(input.objects.iter().map(|o| o.state.clone()).collect());
    if let Value::Array(arr) = &mut time_root {
        arr.extend(input.events.iter().cloned());
    }
    let time = TimeBase::from(&time_root);

    let mut steps: Vec<Value> = Vec::new();

    // One create step per fetched object.
    for obj in input.objects {
        let binding = ids
            .binding_of(&obj.id)
            .map_or_else(|| fallback_binding(&obj.id), str::to_string);
        let type_ = obj
            .state
            .get("object")
            .and_then(Value::as_str)
            .unwrap_or("object")
            .to_string();
        let state = sanitize::templatize(&obj.state, Some(&obj.id), &ids, &time);
        steps.push(json!({
            "op": "create",
            "type": type_,
            "bind": binding,
            "state": state,
        }));
    }

    // One emit step per captured event, bound to its primary object.
    for ev in input.events {
        let event_type = ev
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("unknown.event");
        let object_id = ev
            .pointer("/data/object/id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let binding = ids
            .binding_of(object_id)
            .map_or_else(|| fallback_binding(object_id), str::to_string);
        steps.push(json!({
            "op": "emit",
            "event": event_type,
            "object": binding,
        }));
    }

    let mut recorded = Map::new();
    recorded.insert("source".into(), json!("stripe-test-mode"));
    recorded.insert("stripe_api_version".into(), json!(input.api_version));
    if let Some(at) = input.recorded_at {
        recorded.insert("recorded_at".into(), json!(at));
    }

    json!({
        "id": input.id,
        "trigger": input.trigger,
        "when": {},
        "recorded": Value::Object(recorded),
        "steps": steps,
    })
}

/// A schema-legal binding (`^[a-z][a-z0-9_]*$`) for an id with an unknown
/// prefix, so a draft is never structurally invalid — the human renames it.
fn fallback_binding(id: &str) -> String {
    let prefix = id.split('_').next().unwrap_or("object");
    let cleaned: String = prefix
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    match cleaned.chars().next() {
        Some(c) if c.is_ascii_lowercase() => cleaned,
        _ => format!("obj_{cleaned}"),
    }
}

/// Validate a draft both ways: it must parse via the strict serde model AND
/// satisfy the JSON schema. Returns the list of problems (empty = valid).
#[must_use]
pub fn validate(draft: &Value, schema: &Value) -> Vec<String> {
    let mut problems = Vec::new();

    let text = draft.to_string();
    if let Err(e) = CascadeFixture::parse("draft", &text) {
        problems.push(format!("serde parse: {e}"));
    }

    match jsonschema::validator_for(schema) {
        Ok(validator) => {
            for err in validator.iter_errors(draft) {
                problems.push(format!("schema: {} @ {}", err, err.instance_path()));
            }
        }
        Err(e) => problems.push(format!("schema failed to compile: {e}")),
    }

    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real cascade schema, vendored at build time so the test is hermetic.
    fn schema() -> Value {
        let raw = include_str!("../../../fixtures/cascade.schema.json");
        serde_json::from_str(raw).expect("schema parses")
    }

    fn sample_input() -> (Vec<RecordedObject>, Vec<Value>) {
        let objects = vec![RecordedObject {
            id: "in_123".to_string(),
            state: json!({
                "id": "in_123",
                "object": "invoice",
                "customer": "cus_9",
                "subscription": "sub_5",
                "created": 1_700_000_000,
                "amount_paid": 5800,
                "status": "paid",
            }),
        }];
        let events = vec![
            json!({ "type": "invoice.paid", "data": { "object": { "id": "in_123" } } }),
            json!({ "type": "customer.subscription.updated", "data": { "object": { "id": "sub_5" } } }),
        ];
        (objects, events)
    }

    #[test]
    fn assembled_draft_validates_against_schema_and_serde() {
        let (objects, events) = sample_input();
        let input = DraftInput {
            id: "subscription.renew.payment_success",
            trigger: "subscription.renew",
            api_version: "2026-05-27.dahlia",
            recorded_at: Some("2026-06-16T00:00:00Z"),
            events: &events,
            objects: &objects,
        };
        let draft = assemble(&input);
        let problems = validate(&draft, &schema());
        assert!(problems.is_empty(), "draft invalid: {problems:?}");
    }

    #[test]
    fn draft_templatizes_ids_and_timestamps_and_orders_steps() {
        let (objects, events) = sample_input();
        let input = DraftInput {
            id: "subscription.renew.payment_success",
            trigger: "subscription.renew",
            api_version: "2026-05-27.dahlia",
            recorded_at: None,
            events: &events,
            objects: &objects,
        };
        let draft = assemble(&input);
        let steps = draft["steps"].as_array().unwrap();
        // create (invoice) then two emits, in order.
        assert_eq!(steps[0]["op"], json!("create"));
        assert_eq!(steps[0]["type"], json!("invoice"));
        assert_eq!(steps[0]["bind"], json!("invoice"));
        assert_eq!(steps[0]["state"]["id"], json!("{{id:in}}"));
        assert_eq!(steps[0]["state"]["customer"], json!("{{customer.id}}"));
        assert_eq!(steps[0]["state"]["created"], json!("{{now}}"));
        assert_eq!(steps[1]["op"], json!("emit"));
        assert_eq!(steps[1]["event"], json!("invoice.paid"));
        assert_eq!(steps[1]["object"], json!("invoice"));
        assert_eq!(steps[2]["object"], json!("subscription"));
        // recorded_at omitted when not provided.
        assert!(draft["recorded"].get("recorded_at").is_none());
    }
}
