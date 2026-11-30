import { test, expect } from "@playwright/test";
import { promises as fs } from "node:fs";
import { join } from "node:path";
import { makeTempHome } from "../helpers/seed.js";
import { seedOpencodeDb, bumpOpencodeSessions } from "../helpers/opencode-seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

/**
 * Two thousand seeded sessions make the re-analyze a multi-second run, long
 * enough for the read stage's counted digest to be observable in the band.
 */
const SEEDED_SESSIONS = 2000;

/** The longest silence the running display may show, per the PBI. */
const MAX_SILENCE_MS = 2000;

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
    // observer lives in the page so the gaps are measured where the user
    // sees them, not across the Playwright round trip.
    await page.evaluate(() => {
      const w = window as unknown as {
        __digest: { at: number; text: string }[];
        __digestDone: boolean;
      };
      w.__digest = [];
      w.__digestDone = false;
      const read = () => {
        const running = document.querySelector(".workflow-progress");
        if (!running) {
          if (w.__digest.length > 0) w.__digestDone = true;
          return;
        }
        const text = running.textContent ?? "";
        const last = w.__digest[w.__digest.length - 1];
        if (!last || last.text !== text) {
          w.__digest.push({ at: performance.now(), text });
        }
      };
      new MutationObserver(read).observe(document.body, {
        subtree: true,
        childList: true,
        characterData: true,
      });
    });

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

    const samples = await page.evaluate(
      () => (window as unknown as { __digest: { at: number; text: string }[] }).__digest,
    );
    expect(samples.length).toBeGreaterThan(1);
    let worst = 0;
    for (let i = 1; i < samples.length; i += 1) {
      worst = Math.max(worst, samples[i].at - samples[i - 1].at);
    }
    expect(worst, JSON.stringify(samples.slice(0, 20))).toBeLessThanOrEqual(MAX_SILENCE_MS);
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
