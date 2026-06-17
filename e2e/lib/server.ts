// Shared helpers for spawning and talking to the zebrafish binary.
//
// global-setup spawns the process and writes its resolved base URL to a state
// file (the listening port is ephemeral, `--port 0`); the test workers — which
// run in separate processes — read the URL back from that file.

import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));

/** Where global-setup records the running server's URL + pid. */
export const stateFile = join(here, '..', '.server.json');

/** Any `sk_test_*` credential is accepted (spec §1); the suite uses this one. */
export const API_KEY = 'sk_test_zebrafish';

/** The binary under test: `$ZEBRAFISH_BIN` (CI) or the debug build. */
export function binPath(): string {
  return process.env.ZEBRAFISH_BIN
    ? resolve(process.env.ZEBRAFISH_BIN)
    : resolve(here, '..', '..', 'target', 'debug', 'zebrafish');
}

interface ServerState {
  url: string;
  pid: number;
}

function readState(): ServerState {
  return JSON.parse(readFileSync(stateFile, 'utf8')) as ServerState;
}

/** The base URL of the running server, e.g. `http://127.0.0.1:54321`. */
export function serverUrl(): string {
  return readState().url;
}

/** POST a Stripe form body to the v1 API and return the parsed JSON. */
export async function apiPost(
  path: string,
  form: Record<string, string>,
): Promise<any> {
  const res = await fetch(serverUrl() + path, {
    method: 'POST',
    headers: {
      Authorization: `Bearer ${API_KEY}`,
      'Content-Type': 'application/x-www-form-urlencoded',
    },
    body: new URLSearchParams(form).toString(),
  });
  const text = await res.text();
  if (!res.ok) {
    throw new Error(`POST ${path} -> ${res.status}: ${text}`);
  }
  return JSON.parse(text);
}

/** GET a v1 resource as JSON. */
export async function apiGet(path: string): Promise<any> {
  const res = await fetch(serverUrl() + path, {
    headers: { Authorization: `Bearer ${API_KEY}` },
  });
  const text = await res.text();
  if (!res.ok) {
    throw new Error(`GET ${path} -> ${res.status}: ${text}`);
  }
  return JSON.parse(text);
}

/** Create a payment-mode checkout session with a $29.00 line item. */
export async function createPaymentSession(
  successUrl: string,
): Promise<{ id: string; url: string }> {
  const product = await apiPost('/v1/products', { name: 'Pro Plan' });
  const price = await apiPost('/v1/prices', {
    product: product.id,
    currency: 'usd',
    unit_amount: '2900',
  });
  const session = await apiPost('/v1/checkout/sessions', {
    mode: 'payment',
    success_url: successUrl,
    'line_items[0][price]': price.id,
    customer_email: 'buyer@example.com',
  });
  return { id: session.id, url: session.url };
}
