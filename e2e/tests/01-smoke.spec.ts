import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange, exchangeDirectly } from "../helpers/auth.js";

let home!: Awaited<ReturnType<typeof makeTempHome>>;
let srv!: WebServer;

test.beforeAll(async () => {
  home = await makeTempHome("smoke");
  srv = await startWeb(home);
});

test.afterAll(async () => {
  await stopWeb(srv);
});

test("launch, exchange, overview, EN/JA toggle", async ({ page }) => {
  await gotoWithExchange(page, srv.launchUrl);
  await expect(page.locator("#nav-tab-overview")).toBeVisible();
  await expect(page.locator("#app")).toContainText(/saniwalens|Health|Overview/i);
  await expect(page.locator(".boot-loading")).toHaveCount(0);

  const reused = await exchangeDirectly(srv.port, srv.exchangeCode).catch(() => null);
  expect(reused).toBeNull();

  const ja = page.locator(".lang-toggle button", { hasText: "JA" });
  const en = page.locator(".lang-toggle button", { hasText: "EN" });
  if ((await ja.count()) > 0) {
    await ja.first().click();
    await expect(page.locator("#app")).not.toBeEmpty();
  }
  if ((await en.count()) > 0) {
    await en.first().click();
    await expect(page.locator("#nav-tab-overview")).toBeVisible();
  }

  const metaRes = await page.request.get(`http://127.0.0.1:${srv.port}/api/meta`, {
    headers: { "X-Saniwalens-Token": "invalid-probe-token" },
  });
  expect(metaRes.status()).toBe(401);
});
