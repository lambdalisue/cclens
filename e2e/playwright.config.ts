import { defineConfig } from "@playwright/test";

export default defineConfig({
  testDir: "tests",
  timeout: 60_000,
  expect: { timeout: 10_000 },
  retries: 1,
  workers: 1,
  use: {
    baseURL: process.env.SANIWALENS_E2E_BASE ?? "http://127.0.0.1:1",
    screenshot: "only-on-failure",
    video: "retain-on-failure",
    trace: "retain-on-failure",
  },
  projects: [{ name: "chromium", use: { browserName: "chromium" } }],
  // includeRetries makes the junit output distinguish retried tests: a test
  // that passed after retry gets <flakyFailure> children (no <failure>), one
  // that failed everything gets <rerunFailure> children. Without it 1.65.1
  // collapses retries into an unmarked testcase with a summed time, so flaky
  // runs would be invisible in the machine-readable record.
  reporter: [
    ["list"],
    ["html", { open: "never" }],
    ["junit", { outputFile: "test-results/junit.xml", includeRetries: true }],
  ],
});
