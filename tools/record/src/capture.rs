//! Capture a Stripe test-mode event stream.
//!
//! Live capture wraps `stripe listen --print-json` (the Stripe CLI authenticates
//! itself; it reads `STRIPE_API_KEY`/its own config), reading the JSON events it
//! prints to stdout. A saved recording can also be replayed from disk so the
//! sanitize/assemble stages are testable and re-runnable without Stripe.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use serde_json::Value;

/// Read a previously-saved raw recording: a JSON array of event objects.
pub fn load_recording(path: &str) -> Result<Vec<Value>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    let value: Value = serde_json::from_str(&raw).map_err(|e| format!("parse {path}: {e}"))?;
    match value {
        Value::Array(items) => Ok(items),
        _ => Err(format!("{path} must contain a JSON array of events")),
    }
}

/// Spawn `stripe listen --print-json` and collect events until `expect` of them
/// arrive (or the stream ends). The caller performs the scenario in their Stripe
/// sandbox while this runs.
pub fn capture_live(expect: Option<usize>) -> Result<Vec<Value>, String> {
    let mut child = Command::new("stripe")
        .args(["listen", "--print-json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| {
            format!("spawn `stripe listen` (is the Stripe CLI installed and logged in?): {e}")
        })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "no stdout from `stripe listen`".to_string())?;

    let mut events = Vec::new();
    for line in BufReader::new(stdout).lines() {
        let line = line.map_err(|e| format!("read stripe listen output: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // --print-json emits one event object per line; ignore any non-JSON
        // status chatter that lands on stdout.
        if let Ok(value) = serde_json::from_str::<Value>(trimmed)
            && is_event(&value)
        {
            eprintln!(
                "captured {} ({})",
                value.get("type").and_then(Value::as_str).unwrap_or("?"),
                value.get("id").and_then(Value::as_str).unwrap_or("?"),
            );
            events.push(value);
            if expect.is_some_and(|n| events.len() >= n) {
                break;
            }
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    Ok(events)
}

/// An event object carries a `type` and a `data.object`.
fn is_event(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str).is_some() && value.pointer("/data/object").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn is_event_distinguishes_events_from_noise() {
        assert!(is_event(
            &json!({ "type": "invoice.paid", "data": { "object": {} } })
        ));
        assert!(!is_event(&json!({ "status": "ready" })));
        assert!(!is_event(&json!({ "type": "x" }))); // no data.object
    }
}
