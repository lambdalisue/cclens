import { test, expect } from "@playwright/test";
import { promises as fs } from "node:fs";
import { execFile } from "node:child_process";
import { join } from "node:path";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange } from "../helpers/auth.js";

/**
 * PBI 21: an exported snapshot must be shareable as-is, so no project string
 * may carry the local home hierarchy or a folded user name. The seed below
 * writes exactly the shapes that would leak them — absolute paths under the
 * isolated temp HOME (the opencode project form) and home-folded slugs with
 * an invented user segment (the Claude Code form). Everything is fabricated;
 * no real user name or path enters the tree.
 */
const FOLDED_ALPHA = "-Users-shared-projects-synth-alpha";
const FOLDED_BETA = "-Users-shared-projects-synth-beta";
const MTIME_BASE = 1_700_000_000_000;

const SCHEMA_SQL =
  "CREATE TABLE session (id TEXT, slug TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);" +
  "CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT);" +
  "CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);";

async function seedRedactDb(dbPath: string, homeDir: string): Promise<void> {
  const alpha = join(homeDir, "projects", "synth-alpha");
  const beta = join(homeDir, "projects", "synth-beta");
  // The failing session's project never reaches the sessions table (its slug
  // is already shareable), so "synth-gamma" in the export can only come from
  // the friction table — which pins the failures emit point positively.
  const gamma = join(homeDir, "projects", "synth-gamma");
  const sessions = [
    { id: "ses_alpha_1", slug: FOLDED_ALPHA, dir: alpha },
    // An empty slug makes the session row fall back to the raw project path,
    // which is how the directory emit point gets exercised.
    { id: "ses_alpha_2", slug: "", dir: alpha },
    { id: "ses_beta_1", slug: FOLDED_BETA, dir: beta },
    { id: "ses_beta_2", slug: "", dir: beta },
    { id: "ses_gamma_1", slug: "gamma-slug", dir: gamma },
  ];
  const lines: string[] = [SCHEMA_SQL];
  sessions.forEach((s, i) => {
    const created = MTIME_BASE + i * 60_000;
    lines.push(
      `INSERT INTO session VALUES ('${s.id}','${s.slug}','${s.dir}',${created},${created + 60_000});`,
    );
    for (let m = 0; m < 2; m += 1) {
      const mid = `msg_${s.id}_${m}`;
      lines.push(
        `INSERT INTO message VALUES ('${mid}','${s.id}',${created + m * 30_000},'{"role":"${m === 0 ? "user" : "assistant"}"}');`,
      );
      lines.push(
        `INSERT INTO part VALUES ('prt_${mid}_t','${mid}','${s.id}',${created + m * 30_000},'{"type":"text","text":"synthetic note ${i}-${m}"}');`,
      );
      // One seeded tool error (gamma, message 0) so the friction table
      // carries a raw project path into the snapshot too.
      const erroring = s.id === "ses_gamma_1" && m === 0;
      const data = erroring
        ? '{"type":"tool","tool":"bash","state":{"status":"error","error":"command failed: synth-boom"}}'
        : '{"type":"tool","tool":"read","state":{"status":"done","input":{"path":"/tmp/synth-fixture.rs"}}}';
      lines.push(
        `INSERT INTO part VALUES ('prt_${mid}_p','${mid}','${s.id}',${created + m * 30_000 + 5},'${data}');`,
      );
    }
  });
  await new Promise<void>((resolve, reject) => {
    execFile("sqlite3", [dbPath, lines.join("\n")], (err) =>
      err ? reject(err) : resolve(),
    );
  });
}

test("exported snapshot carries no home hierarchy, folded slug, or credentials", async ({
  page,
}) => {
  const home = await makeTempHome("exportredact");
  const gamma = join(home.dir, "projects", "synth-gamma");
  const ocDir = join(home.dir, ".local", "share", "opencode");
  await fs.mkdir(ocDir, { recursive: true });
  await seedRedactDb(join(ocDir, "opencode.db"), home.dir);

  // The opencode harness keeps the web start inside the temp home; the claude
  // default would follow the real transcript directory.
  const srv: WebServer = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);

    // Scope to the failing project first: only a scoped friction table carries
    // project strings at all (the All-scope rows name no project), so this is
    // the export path where a raw path could leak. The switch clears the tab
    // cache, so the export below refetches failures under the new scope.
    const scopeSel = page.locator("#control-scope");
    await expect(scopeSel).toBeVisible();
    await scopeSel.selectOption({ label: `project:${gamma}` });

    const [download] = await Promise.all([
      page.waitForEvent("download", { timeout: 30_000 }),
      page.locator(".export-btn").click(),
    ]);
    expect(download.suggestedFilename()).toMatch(
      /^saniwalens-opencode-\d{4}-\d{2}-\d{2}\.html$/,
    );
    const html = await fs.readFile(await download.path(), "utf8");

    // The share-safe names survive: the analysis value is not over-masked.
    expect(html).toContain("saniwalens");
    expect(html).toContain("synth-alpha");
    expect(html).toContain("synth-beta");
    // "synth-gamma" can only ride in through the friction table (the failing
    // session's slug is already shareable), so the failures emit point is
    // proven redacted-and-present, not just absent.
    expect(html).toContain("synth-gamma");

    // Nothing identifying may ride along: no temp-home hierarchy, no folded
    // user slug, and no launch credential even by accident.
    expect(html).not.toContain(home.dir);
    expect(html).not.toContain("-Users-shared-projects-synth");
    expect(html).not.toContain(srv.exchangeCode);
  } finally {
    await stopWeb(srv);
  }
});
