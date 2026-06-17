# e2e — hosted checkout Playwright tests (WS-G)

End-to-end tests that drive a real Chromium browser through zebrafish's fake
hosted checkout page (spec §10).

`global-setup.ts` spawns the built binary against an ephemeral in-memory world
on a random port (`--ephemeral --port 0`), scrapes the `listening on http://…`
line, and shares the resolved URL with the tests. The binary is killed on
teardown.

## Run locally

```sh
cargo build -p zebrafish-server --bin zebrafish   # build the binary under test
cd e2e
npm install
npx playwright install --with-deps chromium       # first run only
npm test
```

By default the suite runs `../target/debug/zebrafish`. Point it elsewhere with
`ZEBRAFISH_BIN=/path/to/zebrafish npm test`.

## What's covered

- **Happy path** — pay with `4242 4242 4242 4242`, assert the 303 redirect to
  `success_url` (with `{CHECKOUT_SESSION_ID}` substituted) and that the session
  reads back `complete` / `paid`.
- **Decline** — pay with `4000 0000 0000 0002`, assert the page re-renders with
  the Stripe-worded error and does not redirect.
- **Quick-fill** — the test-card buttons populate the card field.
