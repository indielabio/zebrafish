//! `tools/record` — capture a real Stripe test-mode cascade and sanitize it
//! into a draft `*.cascade.json` (WS-E, spec §7.4).
//!
//! Pipeline: capture the event stream (`stripe listen --print-json`) → derive
//! each object's final state (optionally re-fetched from the Stripe API) →
//! sanitize ids/timestamps/PII into cascade-template form → emit a draft fixture
//! validated against `fixtures/cascade.schema.json`, plus the raw recording.
//!
//! The draft is a starting point, not a finished fixture: a human curates it
//! (converting `create`s to `update`s, filling `when`, trimming fields) before
//! it lands in `fixtures/cascades/`. See `docs/RECORDING.md`.
//!
//! Run: `cargo run -p record -- --id <fixture-id> --trigger <trigger> [--expect N]`

mod capture;
mod draft;
mod sanitize;
mod stripe;

use std::path::{Path, PathBuf};

use clap::Parser;
use serde_json::Value;
use zebrafish_core::STRIPE_API_VERSION;

use draft::{DraftInput, RecordedObject};

/// The cascade schema, vendored at build time so validation needs no disk read.
const SCHEMA: &str = include_str!("../../../fixtures/cascade.schema.json");

#[derive(Parser)]
#[command(
    name = "record",
    about = "Capture a real Stripe test-mode cascade into a draft *.cascade.json (WS-E)."
)]
struct Args {
    /// Fixture id, e.g. `subscription.renew.payment_success`.
    #[arg(long)]
    id: String,
    /// Trigger the cascade answers, e.g. `subscription.renew`.
    #[arg(long)]
    trigger: String,
    /// Output directory (default: `fixtures/cascades/` at the repo root).
    #[arg(long)]
    out: Option<PathBuf>,
    /// Replay a saved raw recording instead of capturing live.
    #[arg(long)]
    from_recording: Option<String>,
    /// Stop live capture after this many events.
    #[arg(long)]
    expect: Option<usize>,
    /// Stripe secret key for re-fetching authoritative final object states.
    /// Optional: without it, states come from the captured event snapshots.
    #[arg(long, env = "STRIPE_SECRET_KEY")]
    api_key: Option<String>,
    /// `recorded_at` timestamp to stamp (RFC3339). Omitted when unset.
    #[arg(long)]
    recorded_at: Option<String>,
    /// Overwrite existing output files.
    #[arg(long)]
    force: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    let events = match &args.from_recording {
        Some(path) => capture::load_recording(path)?,
        None => {
            eprintln!("listening for Stripe events — perform your scenario now…");
            capture::capture_live(args.expect)?
        }
    };
    if events.is_empty() {
        return Err("captured no events; nothing to record".into());
    }
    eprintln!("captured {} event(s)", events.len());

    let out_dir = match &args.out {
        Some(dir) => dir.clone(),
        None => repo_root()?.join("fixtures/cascades"),
    };
    std::fs::create_dir_all(&out_dir)?;

    // Persist the raw recording (only meaningful for a fresh live capture).
    if args.from_recording.is_none() {
        let raw_path = out_dir.join(format!("{}.recording.json", args.id));
        write_file(&raw_path, &Value::Array(events.clone()), args.force)?;
        eprintln!("wrote {}", raw_path.display());
    }

    let objects = derive_objects(&events, args.api_key.as_deref());
    let input = DraftInput {
        id: &args.id,
        trigger: &args.trigger,
        api_version: STRIPE_API_VERSION,
        recorded_at: args.recorded_at.as_deref(),
        events: &events,
        objects: &objects,
    };
    let document = draft::assemble(&input);

    let schema: Value = serde_json::from_str(SCHEMA)?;
    let problems = draft::validate(&document, &schema);
    if !problems.is_empty() {
        eprintln!("draft failed validation:");
        for p in &problems {
            eprintln!("  - {p}");
        }
        return Err("draft is not schema-valid; not writing it".into());
    }

    let draft_path = out_dir.join(format!("{}.cascade.json", args.id));
    write_file(&draft_path, &document, args.force)?;
    eprintln!("wrote {}", draft_path.display());
    eprintln!(
        "\nThis is a DRAFT. Curate it before committing: convert settled mutations \
         to `update` steps, fill `when` clauses, and trim fields. See docs/RECORDING.md."
    );
    Ok(())
}

/// Derive each object's final state from the events (last snapshot wins), in
/// first-seen order. When a key is supplied, re-fetch authoritative state from
/// the Stripe API, falling back to the event snapshot on any failure.
fn derive_objects(events: &[Value], api_key: Option<&str>) -> Vec<RecordedObject> {
    let mut order: Vec<String> = Vec::new();
    let mut latest: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();

    for ev in events {
        let Some(object) = ev.pointer("/data/object") else {
            continue;
        };
        let Some(id) = object.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !latest.contains_key(id) {
            order.push(id.to_string());
        }
        latest.insert(id.to_string(), object.clone());
    }

    let client = api_key.map(|_| reqwest::blocking::Client::new());
    order
        .into_iter()
        .map(|id| {
            let mut state = latest.remove(&id).unwrap_or(Value::Null);
            if let (Some(key), Some(client)) = (api_key, client.as_ref()) {
                let object_type = state
                    .get("object")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(fetched) = stripe::fetch_object(client, key, object_type, &id) {
                    state = fetched;
                }
            }
            RecordedObject { id, state }
        })
        .collect()
}

/// The repo root: `tools/record` sits two levels below it.
fn repo_root() -> Result<PathBuf, Box<dyn std::error::Error>> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .ok_or_else(|| "tools/record must sit two levels under the repo root".into())
}

fn write_file(path: &Path, value: &Value, force: bool) -> Result<(), Box<dyn std::error::Error>> {
    if path.exists() && !force {
        return Err(format!("{} exists (pass --force to overwrite)", path.display()).into());
    }
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    std::fs::write(path, text)?;
    Ok(())
}
