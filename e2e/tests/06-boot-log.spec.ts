import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

let srv!: WebServer;

test.beforeEach(async () => {
  const home = await makeTempHome("bootlog");
  srv = await startWeb(home);
});

test.afterEach(async () => {
  await stopWeb(srv);
});

test("boot banner streams a tail of real steps, then clears", async ({ page }) => {
  await page.route("**/api/meta", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 1200));
    await route.continue();
  });
  await gotoWithExchange(page, srv.launchUrl);

  const tail = page.locator(".boot-log");
  await expect(tail).toBeVisible({ timeout: 15000 });
  await expect(tail).toContainText("Launch code accepted");
  const lines = await tail.locator("li").count();
  expect(lines).toBeGreaterThanOrEqual(2);

  await expect(page.locator(".boot-banner")).toHaveCount(0, { timeout: 30000 });
});

test("boot progress ticks and advances data-boot-phase while app.js is still loading", async ({
  page,
}) => {
  // Hold the app module so the static boot screen (boot.js) stays in charge:
  // the phase marker must move on its own, while no app code runs yet. This
  // is the window where a CSP-blocked boot script would freeze the display.
  await page.route("**/assets/app.js", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 5200));
    await route.continue();
  });
  await page.goto(srv.launchUrl, { waitUntil: "commit" });

  const loading = page.locator(".boot-loading");
  await expect(loading).toBeVisible({ timeout: 15000 });
  const phaseText = page.locator("#boot-phase-text");
  // boot.js paints over the static HTML text: proof the external boot script
  // actually runs under the strict CSP.
  await expect(phaseText).toContainText("Connecting...", { timeout: 15000 });
  const order = ["connect", "exchange", "views"];
  const startPhase = (await loading.getAttribute("data-boot-phase")) ?? "";
  const startText = await phaseText.textContent();

  // The elapsed-seconds counter ticks every second without any app code.
  await expect.poll(() => phaseText.textContent(), { timeout: 10_000 }).not.toBe(startText);

  // The phase marker advances exactly one step on its 4s cadence.
  await expect
    .poll(() => loading.getAttribute("data-boot-phase"), { timeout: 15_000 })
    .not.toBe(startPhase);
  const advancedPhase = (await loading.getAttribute("data-boot-phase")) ?? "";
  expect(order.indexOf(advancedPhase)).toBe((order.indexOf(startPhase) + 1) % order.length);

  // The 15s slow hint stays dormant well before its threshold.
  await expect(page.locator("#boot-slow-hint")).toBeHidden();

  // The app takes over and the static boot screen retires cleanly.
  await expect(page.locator("#nav-tab-overview")).toBeVisible({ timeout: 30000 });
  await expect(loading).toHaveCount(0);
});

test("boot failure shows Try again and retry recovers", async ({ page }) => {
  let metaCalls = 0;
  await page.route("**/api/meta", async (route) => {
    metaCalls += 1;
    // Fail only the first boot's meta: the retry must reach the server.
    if (metaCalls <= 1) {
      await route.fulfill({
        status: 500,
        contentType: "application/json",
        body: JSON.stringify({ error: { code: "boom", message: "boot failed" } }),
      });
      return;
    }
    await route.continue();
  });
  await gotoWithExchange(page, srv.launchUrl);

  const retry = page.getByRole("button", { name: "Try again" });
  await expect(retry).toBeVisible({ timeout: 15000 });
  await retry.click();
  await expect(page.locator(".boot-banner")).toHaveCount(0, { timeout: 30000 });
});
