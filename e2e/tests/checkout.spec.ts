import { expect, test } from '@playwright/test';

import { apiGet, createPaymentSession, serverUrl } from '../lib/server';

test('pays with 4242 and redirects to success_url', async ({ page }) => {
  const successUrl = `${serverUrl()}/_config/clock?cs={CHECKOUT_SESSION_ID}`;
  const { id, url } = await createPaymentSession(successUrl);

  await page.goto(url);
  await expect(page.getByText('$29.00').first()).toBeVisible();

  await page.fill('#card_number', '4242 4242 4242 4242');
  await page.click('button[type=submit]');

  // The 303 lands the browser on the merchant success_url with the session id
  // substituted for {CHECKOUT_SESSION_ID}. Match with a predicate so the `?` in
  // the query is not treated as a glob wildcard.
  await page.waitForURL((u) => u.pathname === '/_config/clock' && u.searchParams.get('cs') === id);

  // And the session reads back complete/paid.
  const session = await apiGet(`/v1/checkout/sessions/${id}`);
  expect(session.status).toBe('complete');
  expect(session.payment_status).toBe('paid');
});

test('declines with 0002 and re-renders the error without redirecting', async ({ page }) => {
  const successUrl = `${serverUrl()}/_config/clock?cs={CHECKOUT_SESSION_ID}`;
  const { id, url } = await createPaymentSession(successUrl);

  await page.goto(url);
  await page.fill('#card_number', '4000 0000 0000 0002');
  await page.click('button[type=submit]');

  await expect(page.getByText('Your card was declined.')).toBeVisible();
  // Still on the checkout page — no redirect.
  await expect(page).toHaveURL(new RegExp(`/checkout/${id}`));

  const session = await apiGet(`/v1/checkout/sessions/${id}`);
  expect(session.status).toBe('open');
});

test('quick-fill buttons populate the card field', async ({ page }) => {
  const { url } = await createPaymentSession(`${serverUrl()}/_config/clock`);

  await page.goto(url);
  await expect(page.locator('#card_number')).toHaveValue('');

  await page.getByRole('button', { name: 'Success' }).click();
  await expect(page.locator('#card_number')).toHaveValue('4242 4242 4242 4242');

  await page.getByRole('button', { name: 'Generic decline' }).click();
  await expect(page.locator('#card_number')).toHaveValue('4000 0000 0000 0002');
});
