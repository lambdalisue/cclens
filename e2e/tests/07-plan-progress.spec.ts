import { test, expect } from "@playwright/test";
import { promises as fs } from "node:fs";
import { execFile } from "node:child_process";
import { join } from "node:path";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";
import {
  MAX_SILENCE_MS,
  collectTextSamples,
  installTextSampler,
  samplerPaintedBeforeInstall,
  worstGapMs,
} from "../helpers/progress.js";
import { attachFirstPaint } from "../helpers/first-paint.js";

const STUB_ENV = "SANIWALENS_WEB_PLAN_STUB";

/**
 * A temp home with a one-session opencode store and a stub advisor that
 * reports two tools and then stays silent, so the plan run stays "running".
 */
async function planHome(prefix: string) {
  const home = await makeTempHome(prefix);
  const stub = join(home.dir, "slow-advisor.sh");
  await fs.writeFile(
    stub,
    "#!/bin/sh\n" +
      'echo \'{"type":"tool_use","part":{"type":"tool","tool":"read"}}\'\n' +
      "sleep 1\n" +
      'echo \'{"type":"tool_use","part":{"type":"tool","tool":"shell"}}\'\n' +
      "sleep 60\n",
  );
  await fs.chmod(stub, 0o755);

  // A one-session opencode source db (same 3-table shape the adapter reads),
  // so the opencode-harness web has a source to analyze inside the temp home.
  const ocDir = join(home.dir, ".local", "share", "opencode");
  await fs.mkdir(ocDir, { recursive: true });
  await new Promise<void>((resolve, reject) => {
    execFile(
      "sqlite3",
      [
        join(ocDir, "opencode.db"),
        "CREATE TABLE session (id TEXT, slug TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);" +
          "CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT);" +
          "CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);" +
          "INSERT INTO session VALUES ('ses_1','slug','/tmp',1700000000000,1700000001000);" +
          "INSERT INTO message VALUES ('msg_1','ses_1',1700000000000,'{\"role\":\"user\"}');" +
          "INSERT INTO part VALUES ('prt_1','msg_1','ses_1',1700000000000,'{\"type\":\"text\",\"text\":\"hello\"}');",
      ],
      (err) => (err ? reject(err) : resolve()),
    );
  });
  return { home, stub };
}

async function startPlanWeb(home: Awaited<ReturnType<typeof makeTempHome>>, stub: string) {
  let srv!: WebServer;
  const prev = process.env[STUB_ENV];
  process.env[STUB_ENV] = stub;
  try {
    srv = await startWeb(home, ["--harness", "opencode"]);
  } finally {
    if (prev === undefined) delete process.env[STUB_ENV];
    else process.env[STUB_ENV] = prev;
  }
  return srv;
}

test("plan run streams advisor activity into a live tail", async ({ page }) => {
  const { home, stub } = await planHome("planlive");
  const srv = await startPlanWeb(home, stub);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    await page.locator("#nav-tab-optimize").click();
    await page.getByRole("button", { name: "Generate plan" }).click();
    const tail = page.locator(".plan-live-log");
    await expect(tail).toBeVisible({ timeout: 30000 });
    await expect(tail).toContainText("→ read", { timeout: 30000 });
    await expect(tail).toContainText("→ shell", { timeout: 30000 });
    // The advisor then goes quiet; heartbeats keep the digest line naming
    // the stage while the tool tail stays put.
    await expect(page.locator(".plan-digest")).toContainText("advisor running", {
      timeout: 30000,
    });
    await page.getByRole("button", { name: "Stop waiting" }).click();
  } finally {
    await stopWeb(srv);
  }
});

test("a running plan keeps its digest in the locator and a stopped server reconnects", async ({
  page,
}) => {
  const { home, stub } = await planHome("planstop");
  const srv = await startPlanWeb(home, stub);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    await page.locator("#nav-tab-optimize").click();
    await page.getByRole("button", { name: "Generate plan" }).click();
    const next = page.locator(".workflow-locator .workflow-next");
    await expect(next).toHaveAttribute("data-next", "wait_plan", { timeout: 30000 });
    await expect(next.locator(".workflow-next-digest")).toContainText("advisor running", {
      timeout: 30000,
    });
  } finally {
    await stopWeb(srv);
  }
  const screen = page.locator(".reconnect-card");
  await expect(screen).toBeVisible({ timeout: 15000 });
  await expect(screen).toContainText("The server is not reachable");
});

test("a reload mid-plan resumes its digest without a click", async ({ page }, testInfo) => {
  const { home, stub } = await planHome("planresume");
  const srv = await startPlanWeb(home, stub);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    await page.locator("#nav-tab-optimize").click();
    await page.getByRole("button", { name: "Generate plan" }).click();
    await expect(page.locator(".plan-digest")).toContainText("advisor running", { timeout: 30000 });

    await page.reload();
    // The boot finds the running plan in /api/meta and rejoins its stream.
    // The 2s promise is measured from the digest's first paint (see
    // docs/specs/web.md), so the first appearance gets a generous window and
    // every gap after it is capped by the shared sampler.
    await page.locator("#nav-tab-optimize").click();
    await installTextSampler(page, ".plan-digest");
    const digest = page.locator(".plan-digest");
    await expect(digest).toContainText(/advisor running.* · \d+s/, { timeout: 15_000 });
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
    await page.getByRole("button", { name: "Stop waiting" }).click();
  } finally {
    await stopWeb(srv);
  }
});
