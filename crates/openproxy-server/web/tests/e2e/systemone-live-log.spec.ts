import { expect, test } from '@playwright/test';

for (const width of [390, 1280]) {
  test(`SystemOne request and response stay within the live log modal at ${width}px`, async ({ page, baseURL }) => {
    await page.setViewportSize({ width, height: 844 });
    await page.addInitScript(() => {
      Object.assign(globalThis, { __OP_PAYMENTS__: false });
      localStorage.setItem('openproxy_admin_token', 'fixture');
      localStorage.setItem('openproxy_user_profile', JSON.stringify({ is_admin: true, scopes: ['manage'] }));
    });
    const id = 'question'.repeat(60);
    const option = 'RouteA'.repeat(70);
    const row = {
      id: 321, request_id: 'systemone-req', trace_id: 'systemone-trace', endpoint_kind: 'systemone',
      created_at: new Date().toISOString(), provider_id: 'gemini', upstream_model_id: 'decision-fixture',
      status_code: 200, prompt_tokens: 10, completion_tokens: 0, total_tokens: 10, total_ms: 100,
      request_body_json: { state: { input: option }, questions: { [id]: { type: 'choice', criteria: { [option]: 'A route' } } } },
      response_body_json: { answers: {
        [id]: { type: 'choice', choice: option, probabilities: { [option]: 0.75, ...Object.fromEntries(Array.from({ length: 32 }, (_, i) => [`option-${i}`, 0])) } },
        tail: { type: 'score', score: 0 },
      }, usage: { input_tokens: 10, output_tokens: 0 } },
    };
    await page.route('**/esbuild', route => route.abort());
    await page.routeWebSocket('**/admin/ws**', () => {});
    await page.route('**/admin/health', route => route.fulfill({ json: { status: 'ok' } }));
    await page.route('**/admin/api/**', route => {
      const path = new URL(route.request().url()).pathname;
      return route.fulfill({ json: path.endsWith('/usage/detail') ? { row } : path.endsWith('/ws-ticket') ? { ticket: 'fixture' } : [] });
    });
    await page.goto(`${baseURL}/admin/#/logs`);
    await expect(page.locator("#logs")).toBeVisible();
    await page.waitForFunction(() => typeof Reflect.get(window, "__openproxyRequestUpdate") === "function");
    await page.evaluate(data => {
      const w = window as unknown as { __liveLogsStore: { applyUsageRow: (r: unknown) => void }; __openproxyRequestUpdate: () => void };
      w.__liveLogsStore.applyUsageRow(data);
      w.__openproxyRequestUpdate();
    }, row);
    await page.locator('#logs .log-row[data-id="321"]').click();
    const modal = page.locator('.log-detail-modal .modal');
    const request = modal.locator('[data-log-tab="request"]');
    await expect(request.getByText('A route', { exact: true })).toBeVisible();
    await modal.locator('.detail-tab[data-arg1="response"]').click();
    const response = modal.locator('[data-log-tab="response"]');
    const meters = response.getByRole('meter');
    await expect(meters).toHaveCount(33);
    await expect(meters.first()).toHaveAttribute('aria-valuenow', '0.75');
    await expect(meters.first()).toHaveCSS('height', '6px');
    await expect(meters.first()).toHaveCSS('border-radius', '0px');
    const fill = meters.first().locator('.quota-bar-fill');
    expect(await fill.evaluate(el => el.getBoundingClientRect().width / (el.parentElement?.clientWidth ?? 1))).toBeCloseTo(0.75, 2);
    const raw = response.getByText('Raw response', { exact: true });
    await raw.click();
    await expect(response.locator('pre.json-viewer')).toBeVisible();
    await raw.scrollIntoViewIfNeeded();
    await expect(raw).toBeInViewport();
    const fit = await response.evaluate(panel => {
      const rect = panel.closest('.modal')!.getBoundingClientRect();
      return [panel, ...panel.querySelectorAll('.decision-log-card, .decision-log-fraction, pre')].every(el => {
        const box = el.getBoundingClientRect();
        return box.left >= rect.left - 1 && box.right <= rect.right + 1 && el.scrollWidth <= el.clientWidth + 1;
      });
    });
    expect(fit).toBe(true);
    await expect(modal.locator('.close-btn')).toBeInViewport();
    await modal.locator('.close-btn').click();
    await expect(modal).toHaveCount(0);
  });
}
