import { test, expect, type Page } from "@playwright/test";
import { promises as fs } from "node:fs";
import { spawn, type ChildProcess } from "node:child_process";
import { join } from "node:path";
import { makeTempHome } from "../helpers/seed.js";
import { seedOpencodeDb } from "../helpers/opencode-seed.js";
import { startWeb, stopWeb, apiHeaders, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

/**
 * The web UI must never dead-end on "go read the terminal": a failed analyze
 * explains itself and offers a retry, and a reload after the launch code
 * expired gets the session back. Every fixture is synthetic.
 */

const SESSION_KEY = "saniwalens:session";

async function storedToken(page: Page): Promise<string> {
  const token = await page.evaluate((key) => window.sessionStorage.getItem(key), SESSION_KEY);
  if (!token) throw new Error("the tab holds no session token");
  return token;
}

async function storePath(srv: WebServer, token: string): Promise<string> {
  const res = await fetch(`http://127.0.0.1:${srv.port}/api/meta`, { headers: apiHeaders(token) });
  const meta = (await res.json()) as { store_path?: string };
  if (!meta.store_path) throw new Error("meta carried no store path");
  return meta.store_path;
}

/**
 * Hold a write lock on the store from another process — the same state a
 * concurrent CLI `analyze` leaves the store in. Resolves once the lock is
 * actually held; `release` commits and lets the process exit.
 */
async function lockStore(dbPath: string): Promise<{ release: () => Promise<void> }> {
  const proc: ChildProcess = spawn("sqlite3", [dbPath], { stdio: ["pipe", "pipe", "pipe"] });
  let out = "";
  const locked = new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`lock not taken: ${out}`)), 10_000);
    proc.stdout?.on("data", (chunk: Buffer) => {
      out += chunk.toString();
      if (out.includes("locked")) {
        clearTimeout(timer);
        resolve();
      }
    });
  });
  proc.stdin?.write("BEGIN EXCLUSIVE;\nSELECT 'locked';\n");
  await locked;
  return {
    release: async () => {
      const exited = new Promise<void>((resolve) => proc.on("exit", () => resolve()));
      proc.stdin?.write("COMMIT;\n");
      proc.stdin?.end();
      await exited;
    },
  };
}

/**
 * A temp home whose opencode source db holds `sessions` synthetic sessions.
 * Every test runs the opencode harness: the claude default would follow the
 * real transcript directory of the machine running the suite.
 */
async function opencodeHome(prefix: string, sessions: number) {
  const home = await makeTempHome(prefix);
  const ocDir = join(home.dir, ".local", "share", "opencode");
  await fs.mkdir(ocDir, { recursive: true });
  await seedOpencodeDb(join(ocDir, "opencode.db"), { sessions });
  return home;
}

test("a locked store names the cause, the next step, and retries to completion", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const home = await opencodeHome("terminal-free-lock", 3);

  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    const band = page.locator(".workflow-band");
    await expect(band).toContainText("Analyzed ");

    const lock = await lockStore(await storePath(srv, await storedToken(page)));
    let released = false;
    try {
      await band.locator(".workflow-reanalyze").click();
      const failure = band.locator(".workflow-failure");
      // The writer waits out SQLite's 5 s busy timeout before failing.
      await expect(failure).toBeVisible({ timeout: 30_000 });
      await expect(failure.locator(".workflow-failure-cause")).toContainText(
        "The store is in use by another process",
      );
      await expect(failure.locator(".workflow-failure-action")).toContainText(
        "Wait for the other analyze",
      );
      // The redacted technical detail rides along, without a local path.
      const detail = (await failure.locator(".workflow-failure-detail").textContent()) ?? "";
      expect(detail).toContain("locked");
      expect(detail).not.toContain(home.dir);

      // Japanese reads the same cause.
      await page.locator(".lang-btn", { hasText: "JA" }).click();
      await expect(failure.locator(".workflow-failure-cause")).toContainText("store が使用中です");
      await page.locator(".lang-btn", { hasText: "EN" }).click();

      // A retryable failure makes the retry the page's one next step.
      await expect(page.locator(".workflow-cta")).toHaveCount(1);
      await expect(band.locator(".workflow-retry")).toHaveClass(/workflow-cta/);

      await lock.release();
      released = true;
      await band.locator(".workflow-retry").click();
      await expect(band.locator(".workflow-status-done")).toBeVisible({ timeout: 60_000 });
      await expect(band.locator(".workflow-failure")).toHaveCount(0);
    } finally {
      if (!released) await lock.release();
    }
  } finally {
    await stopWeb(srv);
  }
});

test("a reload after the launch code expired reconnects without the terminal", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const home = await opencodeHome("terminal-free-reload", 1);
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    // Past the 30 s exchange lifetime: the launch code is unusable now.
    await page.waitForTimeout(31_000);

    // Hold /api/meta so the reconnect phase stays observable.
    await page.route("**/api/meta", async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 1200));
      await route.continue();
    });
    await page.reload({ waitUntil: "commit" });
    await expect(page.locator(".boot-banner")).toContainText("Reconnecting", { timeout: 15_000 });
    await expect(page.locator("#nav-tab-overview")).toBeVisible({ timeout: 30_000 });
    await expect(page.locator(".auth-card")).toHaveCount(0);

    // Opening the expired launch URL again in the same tab resumes too.
    await page.goto(srv.launchUrl, { waitUntil: "commit" });
    await expect(page.locator("#nav-tab-overview")).toBeVisible({ timeout: 30_000 });
    await expect(page.locator(".auth-card")).toHaveCount(0);
  } finally {
    await stopWeb(srv);
  }
});

test("a refused stored token explains the restart on a reconnect screen", async ({ page }) => {
  const home = await opencodeHome("terminal-free-restart", 1);
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    // A token minted by a previous server process: well-formed, but refused.
    await page.evaluate((key) => window.sessionStorage.setItem(key, "ab".repeat(32)), SESSION_KEY);
    await page.reload();

    const screen = page.locator(".reconnect-card");
    await expect(screen).toBeVisible({ timeout: 15_000 });
    await expect(screen).toContainText("The server no longer accepts this tab's session");
    await expect(screen.locator(".auth-input")).toBeVisible();
    // The dead token is gone, so a second reload does not loop on it.
    expect(await page.evaluate((key) => window.sessionStorage.getItem(key), SESSION_KEY)).toBeNull();
  } finally {
    await stopWeb(srv);
  }
});

test("an empty store keeps the terminal route as a collapsed side note", async ({ page }) => {
  const home = await opencodeHome("terminal-free-empty", 0);
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    const band = page.locator(".workflow-band");
    await expect(band).toBeVisible();
    const aside = band.locator("details.workflow-cli-alt");
    await expect(aside).toHaveCount(1);
    await expect(aside).not.toHaveAttribute("open", "");
  } finally {
    await stopWeb(srv);
  }
});
