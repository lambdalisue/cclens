import { test, expect } from "@playwright/test";
import { promises as fs } from "node:fs";
import { join } from "node:path";
import { makeTempHome } from "../helpers/seed.js";
import { seedOpencodeDb, bumpOpencodeSessions } from "../helpers/opencode-seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";
import {
  MAX_SILENCE_MS,
  agedRunningAnalyze,
  collectTextSamples,
  installTextSampler,
  samplerPaintedBeforeInstall,
  worstGapMs,
} from "../helpers/progress.js";
import { attachFirstPaint } from "../helpers/first-paint.js";

/**
 * Two thousand seeded sessions make the re-analyze a multi-second run, long
 * enough for the read stage's counted digest to be observable in the band.
 */
const SEEDED_SESSIONS = 2000;

test("the analyze band shows a stage digest that never stays silent for over 2s", async ({
  page,
}) => {
  test.setTimeout(180_000);
  const home = await makeTempHome("progress-digest");
  const ocDir = join(home.dir, ".local", "share", "opencode");
  await fs.mkdir(ocDir, { recursive: true });
  const dbPath = join(ocDir, "opencode.db");
  await seedOpencodeDb(dbPath, { sessions: SEEDED_SESSIONS });

  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    const band = page.locator(".workflow-band");
    await expect(band).toBeVisible();
    const again = band.locator(".workflow-reanalyze");
    await expect(again).toBeVisible();

    await bumpOpencodeSessions(dbPath);

    // Record every repaint of the running display with a timestamp. The
    // shared sampler observes in the page so the gaps are measured where the
    // user sees them, not across the Playwright round trip.
    await installTextSampler(page, ".workflow-progress");

    await again.click();
    const progress = page.locator(".workflow-progress");
    await expect(progress).toBeVisible({ timeout: 10_000 });
    // The read stage names its unit and counts: "reading sessions 12/2000".
    await expect(progress).toContainText(/sessions \d+\/\d+/, { timeout: 30_000 });

    const summary = page.locator(".workflow-summary");
    await expect(summary).toBeVisible({ timeout: 120_000 });
    await expect(summary).toContainText(`${SEEDED_SESSIONS} sessions`);
    await expect(summary).toContainText("events");
    await expect(summary).toContainText("surfaces");

    const samples = await collectTextSamples(page);
    expect(samples.length).toBeGreaterThan(1);
    expect(worstGapMs(samples), JSON.stringify(samples.slice(0, 20))).toBeLessThanOrEqual(
      MAX_SILENCE_MS,
    );
  } finally {
    await stopWeb(srv);
  }
});

test("the digest reads in Japanese with the same stage and count shape", async ({ page }) => {
  test.setTimeout(180_000);
  const home = await makeTempHome("progress-digest-ja");
  const ocDir = join(home.dir, ".local", "share", "opencode");
  await fs.mkdir(ocDir, { recursive: true });
  const dbPath = join(ocDir, "opencode.db");
  await seedOpencodeDb(dbPath, { sessions: SEEDED_SESSIONS });

  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    await page.locator(".lang-btn", { hasText: "JA" }).click();
    const again = page.locator(".workflow-band .workflow-reanalyze");
    await expect(again).toHaveText("再解析");
    await bumpOpencodeSessions(dbPath);
    await again.click();
    await expect(page.locator(".workflow-progress")).toContainText(/sessions 読込 \d+\/\d+/, {
      timeout: 30_000,
    });
    await expect(page.locator(".workflow-summary")).toContainText("sessions", {
      timeout: 120_000,
    });
  } finally {
    await stopWeb(srv);
  }
});

/** A temp home whose opencode db holds enough sessions for a multi-second analyze. */
async function slowAnalyzeHome(prefix: string) {
  const home = await makeTempHome(prefix);
  const ocDir = join(home.dir, ".local", "share", "opencode");
  await fs.mkdir(ocDir, { recursive: true });
  const dbPath = join(ocDir, "opencode.db");
  await seedOpencodeDb(dbPath, { sessions: SEEDED_SESSIONS });
  return { home, dbPath };
}

test("starting an analyze another client already runs joins it with the real elapsed time", async ({
  page,
}) => {
  test.setTimeout(180_000);
  const { home, dbPath } = await slowAnalyzeHome("progress-digest-join");
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    const again = page.locator(".workflow-band .workflow-reanalyze");
    await expect(again).toBeVisible();

    // Another client starts the run after this page booted, so the page
    // only learns about it from the 409 its own start request gets. The run
    // is aged from the server's own start time, not by a fixed sleep: if a
    // faster build finishes first, the helper starts another run instead of
    // assuming this one is still going.
    await bumpOpencodeSessions(dbPath);
    const token = await page.evaluate(() => window.sessionStorage.getItem("saniwalens:session"));
    const origin = `http://127.0.0.1:${srv.port}`;
    const aged = await agedRunningAnalyze(origin, token ?? "", 3_000);

    await again.click();
    const progress = page.locator(".workflow-progress");
    await expect(progress).toContainText(/ · \d+s/, { timeout: 10_000 });
    await expect(page.locator(".workflow-notice")).toHaveCount(0);
    const status = page.locator(".workflow-status-running");
    const seconds = Number(/\((\d+)s\)/.exec((await status.textContent()) ?? "")?.[1] ?? -1);
    const ageSeconds = Math.floor((Date.now() - aged.started_at_ms) / 1000);
    expect(seconds, "elapsed counts from the server's start").toBeGreaterThanOrEqual(
      ageSeconds - 1,
    );
    await expect(page.locator(".workflow-summary")).toBeVisible({ timeout: 120_000 });
  } finally {
    await stopWeb(srv);
  }
});

test("the locator on another tab shows the running digest, not a static hint", async ({
  page,
}) => {
  test.setTimeout(180_000);
  const { home, dbPath } = await slowAnalyzeHome("progress-digest-locator");
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    const again = page.locator(".workflow-band .workflow-reanalyze");
    await expect(again).toBeVisible();
    await bumpOpencodeSessions(dbPath);
    await again.click();
    await expect(page.locator(".workflow-progress")).toBeVisible({ timeout: 10_000 });

    await page.locator("#nav-tab-trend").click();
    const next = page.locator(".workflow-locator .workflow-next");
    await expect(next).toHaveAttribute("data-next", "wait_analyze");
    const digest = next.locator(".workflow-next-digest");
    await expect(digest).toContainText(/sessions \d+\/\d+ · \d+s/, { timeout: 30_000 });
    const first = await digest.textContent();
    await expect
      .poll(async () => digest.textContent(), { timeout: MAX_SILENCE_MS + 500, intervals: [100] })
      .not.toBe(first);
  } finally {
    await stopWeb(srv);
  }
});

test("a server stopped mid-analyze lands on the reconnect screen", async ({ page }) => {
  test.setTimeout(180_000);
  const { home, dbPath } = await slowAnalyzeHome("progress-digest-stopped");
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    const again = page.locator(".workflow-band .workflow-reanalyze");
    await expect(again).toBeVisible();
    await bumpOpencodeSessions(dbPath);
    await again.click();
    await expect(page.locator(".workflow-progress")).toContainText(/sessions \d+\/\d+/, {
      timeout: 30_000,
    });
  } finally {
    await stopWeb(srv);
  }
  const screen = page.locator(".reconnect-card");
  await expect(screen).toBeVisible({ timeout: 15_000 });
  await expect(screen).toContainText("The server is not reachable");
  await expect(page.locator(".workflow-failure")).toHaveCount(0);
});

test("one failed request while the server is up keeps the dashboard", async ({ page }) => {
  const { home } = await slowAnalyzeHome("progress-digest-blip");
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    await expect(page.locator("#nav-tab-overview")).toBeVisible();
    let aborted = false;
    await page.route("**/api/views/doctor**", async (route) => {
      if (!aborted) {
        aborted = true;
        await route.abort("connectionreset");
        return;
      }
      await route.continue();
    });
    await page.locator("#control-window").selectOption("30d");
    await expect.poll(() => aborted).toBe(true);
    // The probe finds the server alive: no reconnect screen for a blip.
    await page.waitForTimeout(2_000);
    await expect(page.locator(".reconnect-card")).toHaveCount(0);
    await expect(page.locator("#nav-tab-overview")).toBeVisible();
  } finally {
    await stopWeb(srv);
  }
});

test("a reload mid-analyze resumes the digest within 2s without a click", async (
  { page },
  testInfo,
) => {
  test.setTimeout(180_000);
  const { home, dbPath } = await slowAnalyzeHome("progress-digest-resume");
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    const again = page.locator(".workflow-band .workflow-reanalyze");
    await expect(again).toBeVisible();
    await bumpOpencodeSessions(dbPath);
    await again.click();
    await expect(page.locator(".workflow-progress")).toContainText(/sessions \d+\/\d+/, {
      timeout: 30_000,
    });
    // Age the run from the server's own start time (no fixed sleep): the
    // reload's elapsed check needs an old run, and a faster build that
    // finished early would start another one instead of assuming.
    const origin = `http://127.0.0.1:${srv.port}`;
    const token = await page.evaluate(() => window.sessionStorage.getItem("saniwalens:session"));
    const aged = await agedRunningAnalyze(origin, token ?? "", 3_000);
    const status = page.locator(".workflow-status-running");
    const secondsOf = async () => Number(/\((\d+)s\)/.exec((await status.textContent()) ?? "")?.[1] ?? -1);
    const beforeReload = Math.floor((Date.now() - aged.started_at_ms) / 1000);
    expect(beforeReload).toBeGreaterThanOrEqual(3);

    await page.reload();
    // No interaction: the boot rejoins the run on its own. The 2s promise is
    // measured from the progress line's first paint (docs/specs/web.md), so
    // the first appearance gets a generous window; every gap after it is
    // capped by the shared sampler.
    await installTextSampler(page, ".workflow-progress");
    const progress = page.locator(".workflow-progress");
    await expect(progress).toContainText(/ · \d+s/, { timeout: 15_000 });
    await expect
      .poll(async () => (await collectTextSamples(page)).length, { timeout: 5_000, intervals: [100] })
      .toBeGreaterThan(1);
    const samples = await collectTextSamples(page);
    expect(worstGapMs(samples), JSON.stringify(samples.slice(0, 20))).toBeLessThanOrEqual(
      MAX_SILENCE_MS,
    );
    // Measurement only (docs/specs/web.md): the reload → first-paint wait is
    // recorded as a junit annotation, never asserted.
    attachFirstPaint(testInfo, samples, {
      paintedBeforeInstall: await samplerPaintedBeforeInstall(page),
    });
    // The overall elapsed seconds count from the server's start time.
    expect(await secondsOf()).toBeGreaterThanOrEqual(beforeReload);
    await expect(page.locator(".workflow-summary")).toBeVisible({ timeout: 120_000 });
  } finally {
    await stopWeb(srv);
  }
});
