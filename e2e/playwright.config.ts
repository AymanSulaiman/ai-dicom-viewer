import { defineConfig, devices } from '@playwright/test';

// DEMO=1 slows every action down and records a video of each test (see README: "Watch the tests").
const demo = !!process.env.DEMO;

export default defineConfig({
  testDir: 'tests',
  timeout: demo ? 120_000 : 30_000,
  expect: { timeout: 8_000, toHaveScreenshot: { maxDiffPixelRatio: 0.02 } },
  reporter: process.env.CI ? 'github' : 'list',
  use: { baseURL: 'http://localhost:1420', viewport: { width: 1440, height: 860 }, trace: 'retain-on-failure', video: demo ? { mode: 'on', size: { width: 1440, height: 860 } } : 'off', launchOptions: { slowMo: demo ? 350 : 0 } },
  // WebKit is what the macOS app runs on; Chromium approximates WebView2 on Windows.
  projects: [
    { name: 'webkit', use: { ...devices['Desktop Safari'], viewport: { width: 1440, height: 860 } } },
    { name: 'chromium', use: { ...devices['Desktop Chrome'], viewport: { width: 1440, height: 860 } } },
  ],
  webServer: { command: 'cd ../frontend && trunk serve', url: 'http://localhost:1420', reuseExistingServer: true, timeout: 600_000 },
});
