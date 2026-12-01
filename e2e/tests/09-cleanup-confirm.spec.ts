import { test, expect } from "@playwright/test";
import { promises as fs } from "node:fs";
import { join } from "node:path";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

/**
 * PBI 20: the confirm banner counts what the preview counted, so a changed
 * keep must retire the preview, and the applied delete must land exactly the
 * banner's count. Both counts here are checked against the seeded files on
 * disk (what remains after the sweep), never against an API response field.
 */
const PLAN_FILES = 5;
const BACKUP_GENS = 3;
const MTIME_BASE = 1_700_000_000_000;

interface CleanupAreas {
  plans: string;
  backups: string;
}

/**
 * Synthetic saved plans (files) and backup generations (dirs) with distinct
 * mtimes under the isolated state home — the two areas the web cleanup lists
 * and sweeps. Every name is invented; nothing real enters the tree.
 */
async function seedCleanupAreas(stateHome: string): Promise<CleanupAreas> {
  const plans = join(stateHome, "saniwalens", "plans");
  const backups = join(stateHome, "saniwalens", "backups");
  await fs.mkdir(plans, { recursive: true });
  await fs.mkdir(backups, { recursive: true });
  for (let i = 0; i < PLAN_FILES; i += 1) {
    const file = join(plans, `plan-synth-${String(i + 1).padStart(2, "0")}.md`);
    await fs.writeFile(file, `synthetic plan ${i + 1}\n`);
    const at = new Date(MTIME_BASE + i * 3_600_000);
    await fs.utimes(file, at, at);
  }
  for (let i = 0; i < BACKUP_GENS; i += 1) {
    const gen = join(backups, `gen-synth-${i + 1}`);
    await fs.mkdir(gen, { recursive: true });
    await fs.writeFile(join(gen, "snapshot.json"), `{"gen":${i + 1}}\n`);
    const at = new Date(MTIME_BASE + i * 3_600_000);
    await fs.utimes(gen, at, at);
  }
  return { plans, backups };
}

test("cleanup confirm flow: keep change retires the preview and the banner count matches the real deletion", async ({
  page,
}) => {
  const home = await makeTempHome("cleanupconfirm");
  const areas = await seedCleanupAreas(join(home.dir, "state"));
  const srv: WebServer = await startWeb(home);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    await page.locator(".cleanup-btn").click();
    const panel = page.locator(".cleanup-panel");
    await expect(panel).toBeVisible();
    await expect(panel).toContainText(`plans (${PLAN_FILES})`);
    await expect(panel).toContainText(`backups (${BACKUP_GENS})`);

    // Preview under the default keep=2: (5-2) plans + (3-2) backups = 4.
    await panel.getByRole("button", { name: "Preview" }).click();
    await expect(panel.locator(".cleanup-preview")).toContainText(
      "4 entries would be removed",
    );

    // First press only arms: the confirm banner repeats the preview count.
    await panel.getByRole("button", { name: "Delete 4 entries" }).click();
    const confirm = panel.locator(".banner-warn");
    await expect(confirm).toContainText("This permanently deletes 4 entries");

    // Changing keep retires the armed preview: the banner counted 4 under the
    // old condition, so it must die with it, and typing must continue.
    const keep = page.locator("#cleanup-keep");
    await keep.fill("0");
    await expect(panel.locator(".banner-warn")).toHaveCount(0);
    await expect(panel.locator(".cleanup-preview")).toHaveCount(0);
    await expect(panel.locator(".banner-danger")).toContainText(
      "Keep changed, then preview again under the new condition",
    );
    await expect(keep).toBeFocused();

    // Re-preview under the new condition, then arm and apply. keep=0 sweeps
    // all 8 seeded entries: the banner count must equal what leaves the disk.
    await panel.getByRole("button", { name: "Preview" }).click();
    await expect(panel.locator(".cleanup-preview")).toContainText(
      "8 entries would be removed",
    );
    await panel.getByRole("button", { name: "Delete 8 entries" }).click();
    const finalConfirm = panel.locator(".banner-warn");
    await expect(finalConfirm).toContainText("This permanently deletes 8 entries");
    const bannerCount = Number(/deletes (\d+) entries/.exec((await finalConfirm.textContent()) ?? "")?.[1]);
    await panel.getByRole("button", { name: "Delete 8 entries" }).click();

    const done = panel.locator(".banner-info");
    await expect(done).toContainText("Removed 8 entries");
    // The panel's own refreshed listing must agree with the sweep too: an
    // empty total renders the empty-state copy, not per-area subheads.
    await expect(panel).toContainText("No saved plans or backups.");

    // Real-data count match: every seeded entry is gone from disk, so the
    // actually deleted count equals the confirm banner's count.
    const remainingPlans = (await fs.readdir(areas.plans)).length;
    const remainingBackups = (await fs.readdir(areas.backups)).length;
    expect(remainingPlans).toBe(0);
    expect(remainingBackups).toBe(0);
    const reallyDeleted = PLAN_FILES + BACKUP_GENS - remainingPlans - remainingBackups;
    expect(reallyDeleted).toBe(bannerCount);
  } finally {
    await stopWeb(srv);
  }
});
