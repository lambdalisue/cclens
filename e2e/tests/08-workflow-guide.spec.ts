import { test, expect } from "@playwright/test";
import { promises as fs } from "node:fs";
import { execFile } from "node:child_process";
import { join } from "node:path";
import { makeTempHome } from "../helpers/seed.js";
import { seedOpencodeDb, bumpOpencodeSessions } from "../helpers/opencode-seed.js";
import { startWeb, stopWeb, repoBinary, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

/**
 * The workflow band needs an analyze run slow enough for its running state
 * (elapsed-seconds copy) to be observable. Two thousand seeded sessions give
 * a multi-second run on any dev machine; the fingerprint bump below is what
 * forces the re-analyze to re-parse instead of skipping as unchanged.
 */
const SEEDED_SESSIONS = 2000;

test("the band runs an in-page re-analyze to completion and tracks position across tabs", async ({
  page,
}) => {
  // The 2000-session re-parse is multi-second by design; the budget here
  // covers a slow CI machine finishing it, not the happy path.
  test.setTimeout(180_000);
  const home = await makeTempHome("workflow");
  const ocDir = join(home.dir, ".local", "share", "opencode");
  await fs.mkdir(ocDir, { recursive: true });
  const dbPath = join(ocDir, "opencode.db");
  await seedOpencodeDb(dbPath, { sessions: SEEDED_SESSIONS });

  // The opencode harness keeps the web start inside the temp home; the claude
  // default would follow the real transcript directory.
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);

    // The startup refresh already analyzed, so step 1 is done and offers the
    // re-entry button instead of the first-run one.
    const band = page.locator(".workflow-band");
    await expect(band).toBeVisible();
    await expect(band).toContainText("Analyzed ");
    const again = band.locator(".workflow-reanalyze");
    await expect(again).toBeVisible();

    // Make the next run re-parse everything and ingest one more session, so
    // the completion reload must land in fresh data, not a re-stamped time.
    await bumpOpencodeSessions(dbPath);
    await seedOpencodeDb(dbPath, { sessions: 1, startIndex: SEEDED_SESSIONS });

    await again.click();
    const running = page.locator(".workflow-status-running");
    await expect(running).toBeVisible({ timeout: 10_000 });
    // Elapsed seconds are client-side: the run only emits started/done, so a
    // ticking counter is the proof the copy updates while the job streams.
    // Waiting for any *change* — not a fixed "2s" — binds the proof to the
    // 1s interval tick instead of to how long the seeded run lasts on this
    // machine; if the run ends inside the wait, the done copy differs just
    // the same.
    const status = page.locator(".workflow-status-running, .workflow-status-done");
    const firstRead = (await status.textContent()) ?? "";
    await expect
      .poll(() => status.textContent(), { timeout: 30_000 })
      .not.toBe(firstRead);

    const done = page.locator(".workflow-status-done");
    await expect(done).toBeVisible({ timeout: 120_000 });
    await expect(page.locator(".meta-badges")).toContainText(
      `${SEEDED_SESSIONS + 1} sessions`,
      { timeout: 15_000 },
    );

    // Off Overview the band hands over to the one-line locator; step 4 marks
    // the optimize tab as the current position.
    await page.locator("#nav-tab-optimize").click();
    const locator = page.locator(".workflow-locator");
    await expect(locator).toBeVisible();
    await expect(locator).toContainText("④(here) Optimize and apply");
    await expect(band).toHaveCount(0);

    await locator.locator(".workflow-locator-back").click();
    await expect(band).toBeVisible();
    await expect(page.locator(".workflow-locator")).toHaveCount(0);
  } finally {
    await stopWeb(srv);
  }
});

test("frozen mode disables the in-page analyze and points at the CLI, in both languages", async ({
  page,
}) => {
  const home = await makeTempHome("workflow-frozen");
  const ocDir = join(home.dir, ".local", "share", "opencode");
  await fs.mkdir(ocDir, { recursive: true });
  const dbPath = join(ocDir, "opencode.db");
  await seedOpencodeDb(dbPath, { sessions: 5 });

  // --frozen cannot create a store: one CLI analyze must run first.
  await new Promise<void>((resolve, reject) => {
    execFile(
      repoBinary,
      ["--harness", "opencode", "analyze"],
      { env: { ...process.env, ...home.env } },
      (err) => (err ? reject(err) : resolve()),
    );
  });

  const srv: WebServer = await startWeb(home, ["--harness", "opencode", "--frozen"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);

    const band = page.locator(".workflow-band");
    await expect(band).toBeVisible();
    const again = band.locator(".workflow-reanalyze");
    await expect(again).toBeDisabled();
    await expect(band).toContainText("Unavailable: the server runs with --frozen.");
    await expect(band).toContainText(
      "Or analyze from a terminal: saniwalens --harness opencode analyze",
    );

    // The frozen guard and the CLI way out read the same in Japanese.
    await page.locator(".lang-btn", { hasText: "JA" }).click();
    await expect(again).toBeDisabled();
    await expect(again).toHaveText("再解析");
    await expect(band).toContainText("利用できません: サーバが --frozen で起動しています。");
    await expect(band).toContainText("ターミナルから解析する場合: saniwalens --harness opencode analyze");

    // The locator keeps the ja labels on the other tabs too.
    await page.locator("#nav-tab-optimize").click();
    const locator = page.locator(".workflow-locator");
    await expect(locator).toBeVisible();
    await expect(locator).toContainText("④(ここ) 最適化して適用");
    await expect(locator).toContainText("Overview に戻る");
  } finally {
    await stopWeb(srv);
  }
});
