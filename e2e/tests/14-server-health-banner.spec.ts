import { test, expect, type Page, type Route } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

/**
 * PBI 2026-12-01-04: the server-fault health banner carries a time fact.
 *
 * The health log is process-wide state of the spawned server, and no API
 * action deterministically records a fault, so the specs inject synthetic
 * `health` entries into the real `/api/meta` response (`route.fetch` +
 * patch): the server, auth, boot and render stay real, only the health
 * records are synthetic. An injected age is also the only way to reach the
 * ten-minute-old case without waiting ten minutes.
 *
 * The elapsed claim is clock math against the browser's own clock, with ages
 * picked far from a bucket edge (2 min, 11 min) so page-load latency cannot
 * flip the bucket.
 */

interface SyntheticFault {
  category: "server_fault";
  action: "restart_server";
  retryable: boolean;
  cause: string;
  recorded_at_ms?: number;
}

const CAUSE = "synthetic listener accept error under test";

function faultWithAge(ageMs: number): SyntheticFault {
  return {
    category: "server_fault",
    action: "restart_server",
    retryable: false,
    cause: CAUSE,
    recorded_at_ms: Date.now() - ageMs,
  };
}

async function injectHealth(page: Page, health: SyntheticFault[]): Promise<void> {
  // The trailing star is load-bearing: loadAllViews re-fetches meta with
  // `?harness=`, and an unpatched response would overwrite the boot one.
  await page.route("**/api/meta*", async (route: Route) => {
    const response = await route.fetch();
    const json = (await response.json()) as Record<string, unknown>;
    json.health = health;
    await route.fulfill({
      status: response.status(),
      contentType: "application/json",
      body: JSON.stringify(json),
    });
  });
}

let srv!: WebServer;

test.beforeEach(async () => {
  const home = await makeTempHome("health-banner");
  srv = await startWeb(home);
});

test.afterEach(async () => {
  await stopWeb(srv);
});

test("health banner shows how long ago the latest fault was recorded", async ({ page }) => {
  await injectHealth(page, [faultWithAge(2 * 60_000)]);
  await gotoWithExchange(page, srv.launchUrl);

  const banner = page.locator(".server-health-banner");
  await expect(banner).toBeVisible();
  await expect(banner).toContainText(CAUSE);
  await expect(banner).toContainText("2m ago");
  // The elapsed fact must keep the framing that names restart as an option
  // for a persistent problem, never an immediate instruction.
  await expect(banner).toContainText("If the page stops responding, restart saniwalens web");

  // The ja banner carries the same time fact.
  const ja = page.locator(".lang-toggle button", { hasText: "JA" });
  if ((await ja.count()) > 0) {
    await ja.first().click();
    await expect(banner).toContainText("2 分前");
  }
});

test("a fault older than ten minutes reads as 10m+ ago", async ({ page }) => {
  await injectHealth(page, [faultWithAge(11 * 60_000)]);
  await gotoWithExchange(page, srv.launchUrl);

  const banner = page.locator(".server-health-banner");
  await expect(banner).toBeVisible();
  await expect(banner).toContainText("10m+ ago");
  await expect(banner).not.toContainText("11m ago");
});

test("a health record without a record time still renders the banner", async ({ page }) => {
  // An old server binary may send failures without recorded_at_ms: the
  // client must keep the count/cause banner and never paint undefined.
  await injectHealth(page, [
    { category: "server_fault", action: "restart_server", retryable: false, cause: CAUSE },
  ]);
  await gotoWithExchange(page, srv.launchUrl);

  const banner = page.locator(".server-health-banner");
  await expect(banner).toBeVisible();
  await expect(banner).toContainText(CAUSE);
  const text = (await banner.textContent()) ?? "";
  expect(text).not.toContain("undefined");
  expect(text).not.toContain("NaN");
  expect(text).not.toContain("()");
});

test("no health banner when the server recorded no faults", async ({ page }) => {
  await gotoWithExchange(page, srv.launchUrl);
  await expect(page.locator("#nav-tab-overview")).toBeVisible();
  await expect(page.locator(".server-health-banner")).toHaveCount(0);
});
