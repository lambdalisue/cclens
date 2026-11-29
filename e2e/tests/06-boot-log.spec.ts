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
