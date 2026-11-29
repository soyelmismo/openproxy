import { expect, test } from '@playwright/test';

for (const mode of ['strict', 'weighted']) {
  for (const compact of [false, true]) {
    test(`subcombo + target drag: ${mode}, ${compact ? 'compact' : 'extended'}`, async ({ page, baseURL }) => {
      await page.setViewportSize({ width: compact ? 740 : 1650, height: 1000 });
      await page.addInitScript(() => {
        Object.assign(globalThis, { __OP_PAYMENTS__: false });
        localStorage.setItem('openproxy_admin_token', 'fixture');
        localStorage.setItem('openproxy_user_profile', JSON.stringify({ is_admin: true, scopes: ['manage'] }));
        localStorage.removeItem('openproxy:workspace:v1');
      });
      const model = 'long-model-name-for-nested-target-without-truncating-actions';
      const target = (id: number, priority_order: number) => ({ id, priority_order, active: true, provider_active: true, provider_id: 'fixture', model_id: `model-${id}`, model_row_id: id, context_length: 32768 });
      let targets = [target(11, 1), { ...target(12, 2), sub_combo_id: 52, sub_combo_name: 'Nested combo' }, target(13, 3)];
      const calls: number[][] = [];
      let reads = 0;
      let reject = false;
      let unblock = () => {};
      const errors: string[] = [];
      page.on('pageerror', error => errors.push(error.message));
      await page.route('**/esbuild', route => route.abort());
      await page.route('**/admin/health', route => route.fulfill({ json: { status: 'ok' } }));
      await page.routeWebSocket('**/admin/ws?*', () => {});
      await page.route('**/admin/api/**', async route => {
        const path = new URL(route.request().url()).pathname.replace('/admin/api', '');
        let json: unknown = [];
        if (path === '/combos/51') json = { id: 51, name: 'Parent', strategy: 'priority', priority_mode: mode };
        if (path === '/combos/52') json = { id: 52, name: 'Nested combo', strategy: 'priority', priority_mode: 'strict' };
        if (path === '/combos/51/targets') { reads++; json = targets; }
        if (path === '/combos/52/targets') json = [{ ...target(21, 1), model_id: model }];
        if (path === '/ws-ticket') json = { ticket: 'fixture' };
        if (path === '/combos/51/targets/reorder') {
          const ids = route.request().postDataJSON().target_ids as number[];
          calls.push(ids);
          await new Promise<void>(resolve => { unblock = resolve; });
          if (reject) return route.fulfill({ status: 409, json: { error: 'fixture conflict' } });
          targets = ids.map((id, i) => ({ ...targets.find(t => t.id === id)!, priority_order: i + 1 }));
          json = { reordered: ids.length };
        }
        await route.fulfill({ json });
      });
      await page.goto(`${baseURL}/admin/#/combos/51`);
      const table = page.locator('.combo-targets-table');
      const rows = table.locator(':scope > tbody > tr[data-drag-id]');
      await expect(rows).toHaveCount(3);
      await expect.poll(() => rows.first().evaluate(row => getComputedStyle(row).display)).toBe(compact ? 'grid' : 'table-row');
      const toggle = table.locator('.subcombo-toggle-btn');
      const accordion = table.locator(':scope > tbody > .subcombo-accordion-row > td');
      await toggle.click();
      await expect(toggle).toHaveAttribute('aria-expanded', 'true');
      await expect(accordion).toHaveAttribute('colspan', mode === 'weighted' ? '12' : '11');
      const child = accordion.locator('.subcombo-child-row');
      await expect(child.locator('.sub-model-name')).toHaveText(model);
      await expect(child.locator('.sub-actions-wrap button').first()).toBeVisible();
      const geometry = await accordion.evaluate(cell => {
        const available = (getComputedStyle(cell).display === 'block' ? cell.parentElement! : cell.closest('table')!).getBoundingClientRect();
        const inset = getComputedStyle(cell).display === 'block' ? parseFloat(getComputedStyle(cell.parentElement!).borderLeftWidth) : 0;
        const bounds = cell.getBoundingClientRect();
        const row = cell.querySelector('.subcombo-child-row')!.getBoundingClientRect();
        const actions = cell.querySelector('.sub-actions-wrap')!.getBoundingClientRect();
        return { widthDelta: Math.round(Math.abs(bounds.width + inset - available.width)), actionsInside: actions.right <= row.right + 2 && actions.bottom <= row.bottom + 2 };
      });
      expect(geometry.actionsInside).toBe(true);
      expect(geometry.widthDelta).toBeLessThanOrEqual(2);
      await toggle.click();
      await expect(toggle).toHaveAttribute('aria-expanded', 'false');
      await expect(accordion).toHaveCount(0);
      const order = () => rows.evaluateAll(elements => elements.map(row => Number(row.getAttribute('data-drag-id'))));
      const row = (id: number) => table.locator(`:scope > tbody > [data-drag-id="${id}"]`);
      try {
        await row(11).locator('.drag-handle').dragTo(row(12).locator('.col-target-model'));
        await expect.poll(order).toEqual([12, 11, 13]);
        await expect.poll(() => calls).toEqual([[12, 11, 13]]);
        expect(reads).toBe(1);
        const saved = page.waitForResponse(response => response.url().endsWith('/targets/reorder'));
        unblock();
        expect((await saved).ok()).toBe(true);
        reject = true;
        await row(11).locator('.drag-handle').dragTo(row(12).locator('.col-target-model'));
        await expect.poll(order).toEqual([11, 12, 13]);
        await expect.poll(() => calls).toEqual([[12, 11, 13], [11, 12, 13]]);
        unblock();
        await expect.poll(order).toEqual([12, 11, 13]);
        await expect(table.locator('[data-target-dragging], [data-target-drop]')).toHaveCount(0);
        expect(errors).toEqual([]);
      } finally { unblock(); }
    });
  }
}
