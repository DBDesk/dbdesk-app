import { defineConfig } from '@playwright/test'

// The tests drive the real window against the real sidecar, not a mocked API: the grid is HTML, the API is
// loopback, and a mock would not have caught the display-order / payload-order cell bug.
export default defineConfig({
  testDir: './e2e',
  timeout: 60_000,
  fullyParallel: false,
  workers: 1,
  reporter: 'list',
  use: {
    baseURL: 'http://127.0.0.1:8970',
    trace: 'retain-on-failure'
  },
  webServer: {
    command: 'bash ../scripts/e2e-server.sh',
    url: 'http://127.0.0.1:8970/api/health',
    reuseExistingServer: false,
    timeout: 180_000
  }
})
