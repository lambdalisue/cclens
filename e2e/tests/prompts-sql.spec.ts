import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, apiHeaders, type WebServer } from "../helpers/server.js";
import { gotoWithExchange, exchangeDirectly } from "../helpers/auth.js";

let srv!: WebServer;

test.beforeAll(async () => {
  const home = await makeTempHome("promptssql");
  srv = await startWeb(home);
});

test.afterAll(async () => {
  await stopWeb(srv);
});

test("prompts and sql tabs render", async ({ page }) => {
  await gotoWithExchange(page, srv.launchUrl);
  await page.locator("#nav-tab-prompts").click();
  await expect(page.locator("#app")).not.toBeEmpty();
  await page.locator("#nav-tab-sql").click();
  await expect(page.locator("#app")).not.toBeEmpty();
});

test("read-only SQL schema reachable; writes rejected", async () => {
  const fresh = await makeTempHome("sqlapi");
  const s2 = await startWeb(fresh);
  try {
    const token = await exchangeDirectly(s2.port, s2.exchangeCode);
    const schema = await fetch(`http://127.0.0.1:${s2.port}/api/sql/schema`, { headers: apiHeaders(token) });
    expect(schema.status).toBe(200);
    const bad = await fetch(`http://127.0.0.1:${s2.port}/api/sql`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: `http://127.0.0.1:${s2.port}` },
      body: JSON.stringify({ query: "DROP TABLE sessions", limit: 5 }),
    });
    expect([400, 403, 422]).toContain(bad.status);
  } finally {
    await stopWeb(s2);
  }
});
