import { expect, test, type WebSocketRoute } from '@playwright/test';

const notification = (id: number, provider_id = 'fixture') => ({
  id, kind: 'model_new', payload: { model_id: `live-model-${id}`, provider_id },
  created_at: '2026-11-29T02:00:00Z', read_at: null, archived_at: null,
  provider_id, dedup_key: null,
});

test('open notifications stay current across initial loading, duplicate events and reconnect', async ({ page, baseURL }) => {
  await page.addInitScript(() => {
    Object.assign(globalThis, { __OP_PAYMENTS__: false });
    localStorage.setItem('openproxy_admin_token', 'fixture');
    localStorage.setItem('openproxy_user_profile', JSON.stringify({ is_admin: true, scopes: ['manage'] }));
  });
  let rows = [notification(10)];
  let reads = 0;
  let release = () => {};
  const initialBlocked = new Promise<void>(resolve => { release = resolve; });
  const sockets: WebSocketRoute[] = [];
  await page.route('**/esbuild', route => route.abort());
  await page.route('**/admin/health', route => route.fulfill({ json: { status: 'ok' } }));
  await page.routeWebSocket('**/admin/ws?*', socket => { sockets.push(socket); });
  await page.route('**/admin/api/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith('/ws-ticket')) return route.fulfill({ json: { ticket: 'fixture' } });
    if (path.endsWith('/notifications/unread-count')) return route.fulfill({ json: { count: rows.length } });
    if (path.endsWith('/notifications')) {
      const snapshot = rows;
      if (++reads === 1) await initialBlocked;
      return route.fulfill({ json: snapshot });
    }
    return route.fulfill({ json: [] });
  });
  const cards = page.locator('.notification-card');
  const card = (id: number) => page.locator(`.notification-card[data-id="${id}"]`);
  try {
    await page.goto(`${baseURL}/admin/#/notifications`);
    await expect.poll(() => reads).toBe(1);
    await expect.poll(() => sockets.length).toBe(1);
    const send = (data: ReturnType<typeof notification>) => sockets.at(-1)!.send(JSON.stringify({ type: 'notification', data }));
    rows = [notification(11), ...rows];
    send(rows[0]!);
    await expect(card(11)).toBeVisible();
    release();
    await expect(card(10)).toBeVisible();
    await expect(cards).toHaveCount(2);
    await expect(cards.first()).toHaveAttribute('data-id', '11');

    await page.locator('.notification-provider-filter').selectOption('fixture');
    await card(10).focus();
    rows = [notification(12), ...rows];
    send(rows[0]!);
    send(rows[0]!);
    await expect(cards.first()).toHaveAttribute('data-id', '12');
    await expect(card(12)).toHaveCount(1);
    await expect(card(10)).toBeFocused();

    rows = [notification(13), ...rows];
    sockets.at(-1)!.send(JSON.stringify({ type: 'lag_warning', channel: 'notifications', skipped: 1 }));
    await expect(card(13)).toBeVisible();
    rows = [notification(14), ...rows];
    sockets.at(-1)!.close();
    await expect.poll(() => sockets.length).toBeGreaterThan(1);
    await expect(cards.first()).toHaveAttribute('data-id', '14');
    await expect(page.locator('.notification-provider-filter')).toHaveValue('fixture');
  } finally { release(); }
});
