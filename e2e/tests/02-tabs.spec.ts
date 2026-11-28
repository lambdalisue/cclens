import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

let srv!: WebServer;

test.beforeAll(async () => {
  const home = await makeTempHome("tabs");
  srv = await startWeb(home);
});

test.afterAll(async () => {
  await stopWeb(srv);
});

test("trend, friction and usage tabs render", async ({ page }) => {
  await gotoWithExchange(page, srv.launchUrl);
  for (const tab of ["trend", "friction", "usage"] as const) {
    await page.locator(`#nav-tab-${tab}`).click();
    await expect(page.locator(`#nav-tab-${tab}`)).toBeVisible();
    await expect(page.locator("#app")).not.toBeEmpty();
  }
});
