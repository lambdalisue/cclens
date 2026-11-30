import { test, expect, type Page, type Route } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

let srv!: WebServer;

test.beforeEach(async () => {
  const home = await makeTempHome("directives");
  srv = await startWeb(home);
});

test.afterEach(async () => {
  await stopWeb(srv);
});

const NOTE = "skills look unused but must stay enabled";

async function stubBriefing(page: Page, requests: unknown[]) {
  await page.route("**/api/optimize/briefing", async (route: Route) => {
    const body = (route.request().postDataJSON() ?? {}) as { directives?: unknown };
    requests.push(body);
    const dirs = Array.isArray(body.directives) ? (body.directives as string[]) : [];
    const lines = dirs.map((d) => `- ${d}`).join("\n");
    const briefing = `# saniwalens analysis\n\n## User directives\n${lines}\n`;
    const cli = `saniwalens optimize --harness opencode${dirs.map((d) => ` --directive '${d}'`).join("")}`;
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        harness: "opencode",
        mode: "headless",
        scope: "all",
        language: "en",
        briefing,
        directives: dirs,
        summary: { projects: [], global: { friction: 0, unused: 0, always_on_heavy: 0 } },
        cli_command: cli,
      }),
    });
  });
}

async function openOptimize(page: Page) {
  await gotoWithExchange(page, srv.launchUrl);
  await page.locator("#nav-tab-optimize").click();
  await expect(page.locator(".directives-box")).toBeVisible();
}

test("directive add rebuilds preview and carries into plan request and cli command", async ({
  page,
}) => {
  const briefingRequests: { directives?: unknown }[] = [];
  await stubBriefing(page, briefingRequests);
  const planRequests: { directives?: unknown }[] = [];
  await page.route("**/api/optimize/plan", async (route) => {
    planRequests.push((route.request().postDataJSON() ?? {}) as { directives?: unknown });
    await route.abort();
  });
  await openOptimize(page);
  await page.getByRole("button", { name: "Generate briefing" }).click();
  await expect(page.locator(".briefing-text")).toBeVisible();

  const input = page.locator(".directive-input");
  await expect(input).toHaveAttribute("maxlength", "2000");
  await input.fill(NOTE);
  await input.press("Enter");

  await expect(page.locator(".directives-list .directive-text")).toHaveText(NOTE);
  await expect(input).toHaveValue("");
  await expect
    .poll(() => briefingRequests.filter((b) => Array.isArray(b.directives) && b.directives.length > 0).length)
    .toBeGreaterThan(0);
  const withNote = briefingRequests.find(
    (b) => Array.isArray(b.directives) && (b.directives as string[]).includes(NOTE),
  );
  expect(withNote).toBeDefined();
  await expect(page.locator(".briefing-text")).toContainText(NOTE);
  await expect(page.locator(".cli-code")).toContainText("--directive");

  await page.getByRole("button", { name: "Generate plan" }).click();
  await expect
    .poll(() => planRequests.length)
    .toBeGreaterThan(0);
  expect(planRequests[0].directives).toEqual([NOTE]);

  const emptyCount = () =>
    briefingRequests.filter((b) => !Array.isArray(b.directives) || b.directives.length === 0).length;
  const beforeRemove = emptyCount();
  await page.getByRole("button", { name: "Remove" }).click();
  await expect(page.locator(".directives-list .directive-row")).toHaveCount(0);
  await expect.poll(() => emptyCount()).toBeGreaterThan(beforeRemove);
});

test("directive edges: empty ignored, long passes through, twenty is the ceiling", async ({
  page,
}) => {
  const briefingRequests: { directives?: unknown }[] = [];
  await stubBriefing(page, briefingRequests);
  await openOptimize(page);
  await page.getByRole("button", { name: "Generate briefing" }).click();
  await expect(page.locator(".briefing-text")).toBeVisible();

  const input = page.locator(".directive-input");
  const add = page.getByRole("button", { name: "Add and rebuild" });
  await expect(add).toBeDisabled();

  const long = `n${"o".repeat(597)}te`;
  expect(long.length).toBe(600);
  await input.fill(long);
  await add.click();
  await input.press("Enter");
  await expect(page.locator(".directives-list .directive-row")).toHaveCount(1);
  await expect
    .poll(() => briefingRequests.filter((b) => Array.isArray(b.directives) && b.directives.length > 0).length)
    .toBeGreaterThan(0);
  const withLong = briefingRequests.find(
    (b) => Array.isArray(b.directives) && (b.directives as string[]).some((d) => d.length === 600),
  );
  expect(withLong).toBeDefined();
  await expect(page.locator(".briefing-text")).toContainText(`- ${long}`);

  for (let i = 2; i <= 20; i += 1) {
    await input.fill(`note ${i}`);
    await add.click();
    await expect(page.locator(".briefing-text")).toContainText(`- note ${i}`);
    await expect(page.locator(".directives-list .directive-row")).toHaveCount(i);
  }
  await expect(page.locator(".directives-list .directive-row")).toHaveCount(20);
  await expect(add).toBeDisabled();
  const last = briefingRequests[briefingRequests.length - 1];
  expect(Array.isArray(last.directives) && (last.directives as string[]).length).toBe(20);
});

test("typing an order keeps focus and every character lands", async ({ page }) => {
  const briefingRequests: { directives?: unknown }[] = [];
  await stubBriefing(page, briefingRequests);
  await openOptimize(page);
  const input = page.locator(".directive-input");
  const add = page.getByRole("button", { name: "Add and rebuild" });
  await input.click();
  await input.pressSequentially("keep skills on");
  await expect(input).toBeFocused();
  await expect(input).toHaveValue("keep skills on");
  await expect(add).toBeEnabled();
  await add.click();
  await expect(page.locator(".directives-list .directive-text")).toHaveText("keep skills on");
  // The settle of the briefing the add queued must not strand typing:
  // focus is back in the emptied field, ready for the next order.
  await expect(input).toBeFocused();
  await expect(input).toHaveValue("");
});

test("an IME confirm Enter never adds the order, a plain Enter does", async ({ page }) => {
  const briefingRequests: { directives?: unknown }[] = [];
  await stubBriefing(page, briefingRequests);
  await openOptimize(page);
  const input = page.locator(".directive-input");
  const rows = page.locator(".directives-list .directive-row");
  await input.click();
  await input.fill("skills stay enabled");
  // Chrome/Firefox style: the commit keydown still reports the composition.
  await input.evaluate((el) => {
    el.dispatchEvent(new CompositionEvent("compositionstart"));
    el.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", cancelable: true, isComposing: true }),
    );
  });
  await expect(rows).toHaveCount(0);
  // Some browsers report the composition as already ended when the commit
  // keydown lands; the tracked flag must still hold it.
  await input.evaluate((el) => {
    el.dispatchEvent(new CompositionEvent("compositionend"));
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", cancelable: true }));
  });
  await expect(rows).toHaveCount(0);
  // The composition is over: a plain Enter adds the order.
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(resolve)));
  await input.press("Enter");
  await expect(page.locator(".directives-list .directive-text")).toHaveText("skills stay enabled");
});
