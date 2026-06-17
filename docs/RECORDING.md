# Recording cascade fixtures

zebrafish reproduces Stripe's behavior by **replaying declarative JSON fixtures
that were recorded from real Stripe test mode** — not by hand-coding business
logic. This is how coverage grows: you record a cascade once against your own
Stripe sandbox, sanitize it into a `*.cascade.json`, and land it. No Rust
required (Contributing **Tier 1**).

This document is the end-to-end pipeline: capture → sanitize → curate →
validate → land. It pairs with the `tools/record` binary, which does the
mechanical capture-and-sanitize and leaves you a **draft** to curate.

> A "cascade" is the storm of object mutations + events that one trigger
> produces — e.g. completing a checkout attaches a payment method, creates a
> subscription, pays an invoice, and emits `checkout.session.completed`,
> `customer.subscription.created`, `invoice.paid`, … The fixture is that storm,
> captured as data. See the fixture format in
> [`fixtures/cascade.schema.json`](../fixtures/cascade.schema.json).

---

## 1. Prerequisites

- **A Stripe sandbox** (test mode). Never use a live account or live keys.
- **The [Stripe CLI](https://stripe.com/docs/stripe-cli)**, logged in:
  `stripe login`. The recorder shells out to `stripe listen --print-json`.
- **[Test clocks](https://stripe.com/docs/billing/testing/test-clocks)** for the
  renewal/period-end cascades (so you can advance time on demand).
- **A Rust toolchain** to run `cargo run -p record` and validate the result.

Copy the env template and fill in a **restricted, test-mode** secret key (read
access is enough — the recorder only uses it to re-fetch final object states):

```bash
cp .env.example .env        # .env is git-ignored
# edit .env: STRIPE_SECRET_KEY=sk_test_...
set -a; source .env; set +a # export it for this shell
```

The key is optional. Without it, object states come straight from the captured
event snapshots; with it, the recorder re-GETs each object so the fixture
reflects its settled final state.

---

## 2. Capture + sanitize with `tools/record`

Run the recorder, then drive the scenario in your sandbox while it listens:

```bash
cargo run -p record -- \
  --id subscription.renew.payment_success \
  --trigger subscription.renew \
  --expect 4                      # stop after N events (optional)
```

- `--id` is the fixture id (also the output filename); use the canonical names
  in §5.
- `--trigger` is one of `checkout.complete`, `subscription.renew`,
  `subscription.cancel` (the hardcoded triggers — see the schema).
- `--expect N` stops live capture after N events. Omit it to capture until the
  stream ends (Ctrl-C the tool).
- `--out DIR` overrides the output directory (default: `fixtures/cascades/`).

It writes two files:

| File | What it is |
| --- | --- |
| `<id>.recording.json` | the **raw** captured event stream (keep for re-runs / debugging) |
| `<id>.cascade.json` | the **draft** fixture, sanitized and schema-validated |

You can re-run the sanitize/assemble step offline from a saved recording — handy
while iterating on curation:

```bash
cargo run -p record -- --id <id> --trigger <trigger> \
  --from-recording fixtures/cascades/<id>.recording.json --force
```

### What sanitization does automatically

- **IDs → bindings.** Every real id (`cus_…`, `sub_…`, `in_…`, …) becomes a
  binding: an object's own id becomes `{{id:<prefix>}}` (a fresh id minted from
  the seeded RNG at replay); references to other objects become
  `{{<binding>.id}}` (`{{customer.id}}`, `{{subscription.id}}`, …).
- **Timestamps → `{{now}}`-relative.** Unix-second integers are rewritten
  against the earliest one seen, which becomes `{{now}}`; later ones become
  `{{now + <delta>s}}`.
- **PII / Connect ids stripped.** Emails → `{{faker.email(customer.name)}}`,
  `client_secret` → `{{faker.client_secret(...)}}`, and `acct_…` ids → `null`.

The recorder lays out one `create` step per object followed by one `emit` step
per event, in capture order. It **never** emits `update` steps — deciding which
mutations are the meaningful ones is the human judgment a recording brings (§3).

---

## 3. Curate the draft into a real fixture

The draft is a faithful but verbose transcript. Turn it into a tight fixture:

1. **Pick the `{{now}}` anchor.** The recorder makes the *earliest* timestamp
   `{{now}}`, so later moments come out as large `+<delta>s` offsets. Re-anchor
   so the moment the cascade *fires* is `{{now}}`, and rewrite offsets in human
   units — `{{now + 30d}}`, `{{now + price.interval}}` (months are 30d, years
   365d; units are `s`/`m`/`h`/`d`).
2. **Convert settled state into `update` steps.** Objects that already existed
   before the trigger (the subscription being renewed, the checkout session)
   should not be re-`create`d. Replace their `create` with an `update` on the
   binding that the trigger context provides (`subscription`, `session`), setting
   only the fields that actually changed. The engine computes
   `previous_attributes` for you on `*.updated` events — never write it.
3. **Trim fields.** Drop fields that are constant defaults or noise; keep what a
   consuming app or SDK actually reads.
4. **Fill `when` clauses.** This is how the engine selects between fixtures that
   share a trigger (§4). Leave `when` empty only if the trigger has exactly one
   fixture.
5. **Verify template references resolve.** Every `{{binding.path}}` must point at
   a binding that exists at that step — a context entry, an earlier `create`'s
   `bind`, or a faker/helper call. Unresolvable paths are hard errors at replay.
6. **Check ids you couldn't auto-map.** Checkout session ids are `cs_test_…`;
   `{{id:cs}}` mints a `cs_…` id, so adjust if the exact format matters.

Move the finished `<id>.cascade.json` into `fixtures/cascades/` (it is embedded
at build time and auto-loads; it then appears in `GET /_config/coverage`). The
`.recording.json` is a working artifact — keep it out of `fixtures/cascades/`.

### Trigger selection: `when` clauses

Each trigger can have many fixtures; the engine requires **exactly one** to
match a given context (zero or >1 is a loud packaging error). Disambiguate with
`when`:

- Card outcome (success vs decline) is exposed as `card.outcome`
  (`"success"` / `"declined"`), resolved from the magic test cards.
- Immediate vs scheduled cancel share the `subscription.cancel` trigger —
  disambiguate on `subscription.cancel_at_period_end`.

---

## 4. Validate

The recorder validates the draft against the schema before writing it. After
curating, re-validate by running the test suite (the schema test scans
`fixtures/cascades/`, and the engine/flow tests replay fixtures):

```bash
cargo test -p zebrafish-server cascade   # schema + flow tests
cargo test --workspace                   # full suite
```

For a stronger guarantee, register a webhook against a running `zebrafish`,
fire the trigger, and confirm the delivered events verify with the real SDKs —
the same job CI runs (`ci/sdk-verifiers/`). Because the build is pinned to a
real Stripe API version, stripe-go's strict `ConstructEvent` accepts the
signatures with no workaround.

---

## 5. The v1 cascades

The six fixtures shipped in v1 (epic WS-E). Record each from your sandbox:

| Fixture id | Trigger | Scenario to perform |
| --- | --- | --- |
| `checkout.complete.card_success` | `checkout.complete` | Subscription-mode Checkout paid with `4242 4242 4242 4242`. Captures pm attach → subscription → invoice paid → payment_intent/charge → session complete. |
| `checkout.complete.card_declined` | `checkout.complete` | Checkout attempted with `4000 0000 0000 0002` (generic decline). No redirect; a Stripe-worded error. |
| `subscription.renew.payment_success` | `subscription.renew` | Active subscription on a test clock; advance to `current_period_end` with a card that succeeds. |
| `subscription.renew.payment_failed` | `subscription.renew` | Renewal where the card fails: subscription → `past_due`, invoice → `open`; emits `invoice.payment_failed` + `payment_intent.payment_failed` + `charge.failed` + `customer.subscription.updated`. |
| `subscription.cancel.immediate` | `subscription.cancel` | `DELETE /v1/subscriptions/:id` — immediate cancellation. |
| `subscription.cancel.at_period_end` | `subscription.cancel` | Set `cancel_at_period_end=true`, then advance the test clock to the period end. |

### Authoring constraints to know

- **`subscription.renew.payment_failed` must still move time forward.** The
  renewal scheduler errors if a renew cascade leaves the subscription due at the
  same virtual instant. A failed renewal must still advance the billing period
  (or change `status`) so the clock makes progress.
- **Immediate vs at-period-end cancel share one trigger.** Both are
  `subscription.cancel`; the engine picks between them by
  `when: { "subscription.cancel_at_period_end": true | false }`.
- **Declined checkout selection depends on `card.outcome` in context.** The
  declined cascade selects on `when: { "card.outcome": "declined" }`. The
  checkout trigger gains the `card.outcome` context fragment in WS-G; until then
  the fixture is authorable but may not be selectable by the live checkout flow.

---

## 6. How it fits together

```
stripe listen --print-json   ──▶  tools/record  ──▶  <id>.cascade.json (draft)
   (you drive the sandbox)         capture +              │
                                   sanitize               ▼
                                                     human curation  ──▶  fixtures/cascades/<id>.cascade.json
                                                                              │
                                                          embedded at build, replayed by the cascade engine,
                                                          delivered as signed webhooks (verified by real SDKs)
```

The fixture format, the template grammar, and the trigger/selection rules are
specified in [`fixtures/cascade.schema.json`](../fixtures/cascade.schema.json)
and the cascade engine under `crates/core/src/cascade/`.
