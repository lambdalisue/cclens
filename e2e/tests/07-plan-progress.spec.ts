import { test, expect } from "@playwright/test";
import { promises as fs } from "node:fs";
import { execFile } from "node:child_process";
import { join } from "node:path";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

const STUB_ENV = "SANIWALENS_WEB_PLAN_STUB";

test("plan run streams advisor activity into a live tail", async ({ page }) => {
  const home = await makeTempHome("planlive");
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
  // so the opencode-harness web can start inside the temp home. The claude
  // default would follow CLAUDE_CONFIG_DIR to the real transcripts.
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

  let srv!: WebServer;
  const prev = process.env[STUB_ENV];
  process.env[STUB_ENV] = stub;
  try {
    srv = await startWeb(home, ["--harness", "opencode"]);
  } finally {
    if (prev === undefined) delete process.env[STUB_ENV];
    else process.env[STUB_ENV] = prev;
  }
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
