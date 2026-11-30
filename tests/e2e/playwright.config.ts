import { defineConfig } from '@playwright/test'
import { Effect } from 'effect'
import { loadE2ERunConfig } from './config'

const environment = Effect.runSync(loadE2ERunConfig())

export default defineConfig({
  testDir: './tests',
  fullyParallel: false,
  forbidOnly: environment.ci,
  retries: environment.ci ? 1 : 0,
  workers: environment.workers,
  reporter: [['html', { outputFolder: 'tests/e2e/playwright-report' }]],
  outputDir: 'tests/e2e/test-results',
  timeout: 30_000,
  use: {
    baseURL: environment.baseUrl,
    trace: 'on-first-retry',
    screenshot: 'only-on-failure',
    video: 'off',
    actionTimeout: 10_000,
    navigationTimeout: 15_000,
  },
  projects: [
    {
      name: 'chromium',
      use: { browserName: 'chromium' },
    },
  ],
})
