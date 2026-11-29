import { defineConfig } from '@playwright/test';

export default defineConfig({
  testDir: './tests/e2e',
  testMatch: ['combo-subcombo-drag.spec.ts', 'notifications-live.spec.ts', 'systemone-live-log.spec.ts'],
  reporter: 'list',
  use: { baseURL: 'http://127.0.0.1:5194', locale: 'en-US' },
  webServer: {
    command: 'node dev.mjs',
    url: 'http://127.0.0.1:5194/admin/',
    reuseExistingServer: true,
    env: { DEV_HOST: '127.0.0.1', DEV_PORT: '5194', DEV_BACKEND: 'http://127.0.0.1:9' },
  },
});
