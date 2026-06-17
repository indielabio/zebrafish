# Vendored Stripe OpenAPI document

`spec3.sdk.json` is the reference of record for every hand-rolled response
shape in zebrafish (spec §3): contract tests in `crates/server/tests/contract.rs`
validate emulator responses against the component schemas in this file with
required properties enforced.

| | |
| --- | --- |
| Source | <https://raw.githubusercontent.com/stripe/openapi/v2315/openapi/spec3.sdk.json> |
| Upstream tag | `v2315` |
| `info.version` | `2026-05-27.dahlia` |
| Retrieved | 2026-06-16 |

## Keeping the pin and this document in sync

`info.version` here MUST equal `STRIPE_API_VERSION` in `crates/core/src/lib.rs`.
That version is a real, published Stripe version (`2026-05-27.dahlia`) — the same
one pinned by stripe-go v86 and stripe-node v22 — so the CI SDK verifiers in
`ci/sdk-verifiers/` accept zebrafish webhooks without an api-version-mismatch
override. To bump: pick the `stripe/openapi` tag whose `info.version` is the
target version, re-vendor `spec3.sdk.json` from it, update the table above, set
`STRIPE_API_VERSION`, and bump the SDK verifier pins to majors that pin the same
version.

No build-script codegen consumes this file (spec §3 permits hand-rolled
`serde_json` shapes for v1); it is read only by tests and tooling.
