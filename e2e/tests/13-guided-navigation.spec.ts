import { test, expect, type Page } from "@playwright/test";
import { promises as fs } from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { makeTempHome, childEnv, type TempHome } from "../helpers/seed.js";
import { seedOpencodeDb } from "../helpers/opencode-seed.js";
import { startWeb, stopWeb, repoBinary, type WebServer } from "../helpers/server.js";
import { execFile } from "node:child_process";
import { gotoWithExchange } from "../helpers/auth.js";

/**
 * Guided navigation: every app state resolves to exactly one next-step CTA,
 * and following that CTA alone walks a first-run user from "no store" to a
 * displayed optimize plan. Every fixture is synthetic, and every server runs
 * the opencode harness inside a temp home whose roots `childEnv` pins.
 */

const STUB_ENV = "SANIWALENS_WEB_PLAN_STUB";

async function opencodeHome(prefix: string, sessions: number): Promise<TempHome> {
  const home = await makeTempHome(prefix);
  const ocDir = join(home.dir, ".local", "share", "opencode");
  await fs.mkdir(ocDir, { recursive: true });
  await seedOpencodeDb(join(ocDir, "opencode.db"), { sessions });
  return home;
}

/**
 * The startup refresh always builds the store, so the first-run state is
 * reproduced by removing it afterwards: request handlers open the store per
 * request and report `store_exists: false` once the file is gone.
 */
async function dropStore(home: TempHome): Promise<void> {
  const base = join(home.dir, "state", "saniwalens", "saniwalens-opencode.db");
  for (const suffix of ["", "-wal", "-shm"]) {
    await fs.rm(`${base}${suffix}`, { force: true });
  }
}

/**
 * Land on the server's origin so `import("/assets/guide.js")` resolves: the
 * pure-module table tests run in the page because the repo has no JS unit
 * runner.
 */
async function openServerOrigin(page: Page, srv: WebServer) {
  await page.goto(`http://127.0.0.1:${srv.port}/`, { waitUntil: "domcontentloaded" });
}

test.describe("nextStep and friends (pure, table-driven)", () => {
  let srv!: WebServer;
  test.beforeAll(async () => {
    srv = await startWeb(await opencodeHome("guide-pure", 1), ["--harness", "opencode"]);
  });
  test.afterAll(async () => {
    await stopWeb(srv);
  });

  test("nextStep resolves one CTA per state, with a safe default for unknown input", async ({
    page,
  }) => {
    await openServerOrigin(page, srv);
    const rows: [string, Record<string, unknown> | undefined, { id: string; step: string; kind: string }][] = [
      ["no store", { status: "no_store", tab: "overview" }, { id: "run_analyze", step: "prepare", kind: "action" }],
      ["no store, frozen", { status: "no_store", blocked: "frozen" }, { id: "copy_cli", step: "prepare", kind: "action" }],
      ["no store, --db locked", { status: "no_store", blocked: "harness_locked" }, { id: "switch_harness", step: "prepare", kind: "action" }],
      ["empty store", { status: "empty", tab: "trend" }, { id: "run_analyze", step: "prepare", kind: "action" }],
      ["running", { status: "running", tab: "overview" }, { id: "wait_analyze", step: "prepare", kind: "wait" }],
      ["failed, retryable", { status: "failed", failure: { retryable: true, action: "wait_and_retry" } }, { id: "retry_analyze", step: "prepare", kind: "action" }],
      ["failed, no structured failure", { status: "failed", failure: null }, { id: "retry_analyze", step: "prepare", kind: "action" }],
      ["failed, --db locked", { status: "failed", blocked: "harness_locked" }, { id: "switch_harness", step: "prepare", kind: "action" }],
      ["failed, broken config.toml", { status: "failed", configError: true }, { id: "open_settings", step: "prepare", kind: "action" }],
      ["no store, broken config.toml", { status: "no_store", configError: true }, { id: "open_settings", step: "prepare", kind: "action" }],
      ["empty store, broken config.toml", { status: "empty", configError: true }, { id: "open_settings", step: "prepare", kind: "action" }],
      ["no store, frozen, broken config.toml", { status: "no_store", blocked: "frozen", configError: true }, { id: "copy_cli", step: "prepare", kind: "action" }],
      ["findings, broken config.toml", { status: "findings", tab: "overview", configError: true }, { id: "open_optimize", step: "optimize", kind: "action" }],
      ["done", { status: "done", tab: "overview" }, { id: "open_health", step: "read", kind: "action" }],
      ["done, elsewhere", { status: "done", tab: "sql" }, { id: "open_health", step: "read", kind: "action" }],
      ["findings", { status: "findings", tab: "overview" }, { id: "open_optimize", step: "optimize", kind: "action" }],
      ["findings, on optimize", { status: "findings", tab: "optimize" }, { id: "generate_plan", step: "optimize", kind: "inline" }],
      ["findings, on optimize, frozen", { status: "findings", tab: "optimize", blocked: "frozen" }, { id: "preview_briefing", step: "optimize", kind: "inline" }],
      ["healthy", { status: "healthy", tab: "overview" }, { id: "open_dig", step: "dig", kind: "action" }],
      ["healthy, already digging", { status: "healthy", tab: "trend" }, { id: "open_optimize", step: "optimize", kind: "action" }],
      ["healthy, on optimize", { status: "healthy", tab: "optimize" }, { id: "generate_plan", step: "optimize", kind: "inline" }],
      ["healthy, on optimize, frozen", { status: "healthy", tab: "optimize", blocked: "frozen" }, { id: "preview_briefing", step: "optimize", kind: "inline" }],
      ["planning", { status: "planning", tab: "optimize" }, { id: "wait_plan", step: "optimize", kind: "wait" }],
      ["planned", { status: "planned", tab: "overview" }, { id: "review_plan", step: "optimize", kind: "action" }],
      ["planned, on optimize", { status: "planned", tab: "optimize" }, { id: "apply_plan", step: "optimize", kind: "inline" }],
      // `selectedCount` is the number of checked plan changes. An explicit 0
      // reroutes the CTA to the change list instead of the silently disabled
      // Apply; an absent count keeps Apply so callers predating the field,
      // and the dryRun preview modal (checkboxes cannot change behind it),
      // stay pointed at Apply selected.
      ["planned, on optimize, everything deselected", { status: "planned", tab: "optimize", selectedCount: 0 }, { id: "select_changes", step: "optimize", kind: "action" }],
      ["planned, on optimize, one selected", { status: "planned", tab: "optimize", selectedCount: 1 }, { id: "apply_plan", step: "optimize", kind: "inline" }],
      ["planned, on optimize, preview modal open", { status: "planned", tab: "optimize", selectedCount: 2 }, { id: "apply_plan", step: "optimize", kind: "inline" }],
      ["planned, off optimize, everything deselected", { status: "planned", tab: "overview", selectedCount: 0 }, { id: "review_plan", step: "optimize", kind: "action" }],
      ["unknown status", { status: "bogus" }, { id: "reload", step: "prepare", kind: "action" }],
      ["no input", undefined, { id: "reload", step: "prepare", kind: "action" }],
    ];
    const got = await page.evaluate(async (inputs) => {
      // Non-literal specifier: the asset is browser-served, not a TS module,
      // so tsc must not resolve it at compile time (TS2307). The browser-side
      // dynamic import is unchanged.
      const asset: string = "/assets/guide.js";
      const mod = await import(asset);
      return inputs.map((input) => mod.nextStep(input));
    }, rows.map((r) => r[1]));
    rows.forEach(([name, , want], i) => {
      expect(got[i], name).toEqual(want);
    });
  });

  test("deriveAppStatus folds page data into one app state", async ({ page }) => {
    await openServerOrigin(page, srv);
    const ready = { store_exists: true, session_count: 4 };
    const rows: [string, Record<string, unknown>, string][] = [
      ["no meta yet", {}, "unknown"],
      ["no store", { meta: { store_exists: false, session_count: 0 } }, "no_store"],
      ["empty store", { meta: { store_exists: true, session_count: 0 } }, "empty"],
      ["running wins over data", { meta: ready, analyzePhase: "running" }, "running"],
      ["failed wins over data", { meta: ready, analyzePhase: "failed" }, "failed"],
      ["fresh results", { meta: ready, findings: 3 }, "done"],
      ["read, with findings", { meta: ready, healthVisited: true, findings: 3 }, "findings"],
      ["read, nothing flagged", { meta: ready, healthVisited: true, findings: 0 }, "healthy"],
      ["plan running", { meta: ready, healthVisited: true, planStatus: "running" }, "planning"],
      ["plan shown", { meta: ready, hasPlanResult: true }, "planned"],
      ["re-analyzed over a shown plan", { meta: ready, freshResults: true, hasPlanResult: true }, "done"],
      ["re-analyzed while a plan runs", { meta: ready, freshResults: true, planStatus: "running" }, "done"],
      ["plan started after an unread re-analyze", { meta: ready, freshResults: false, healthVisited: false, planStatus: "running" }, "planning"],
      ["plan shown after an unread re-analyze", { meta: ready, freshResults: false, healthVisited: false, hasPlanResult: true }, "planned"],
      ["fresh results already read", { meta: ready, freshResults: false, healthVisited: true, findings: 1 }, "findings"],
    ];
    const got = await page.evaluate(async (inputs) => {
      // Non-literal specifier: the asset is browser-served, not a TS module,
      // so tsc must not resolve it at compile time (TS2307). The browser-side
      // dynamic import is unchanged.
      const asset: string = "/assets/guide.js";
      const mod = await import(asset);
      return inputs.map((input) => mod.deriveAppStatus(input));
    }, rows.map((r) => r[1]));
    rows.forEach(([name, , want], i) => {
      expect(got[i], name).toBe(want);
    });
  });

  test("every empty state maps to the action that satisfies its prerequisite", async ({
    page,
  }) => {
    await openServerOrigin(page, srv);
    const rows: [string, string, Record<string, unknown>, string][] = [
      ["no store", "no_store", {}, "run_analyze"],
      ["no store, frozen", "no_store", { blocked: "frozen" }, "copy_cli"],
      ["no store, --db locked", "no_store", { blocked: "harness_locked" }, "switch_harness"],
      ["no sessions, all time", "no_sessions", { narrowed: false }, "reanalyze"],
      ["no sessions, narrowed", "no_sessions", { narrowed: true }, "widen_filters"],
      ["trend empty, narrowed", "tab_empty", { narrowed: true }, "widen_filters"],
      ["usage empty, frozen", "usage", { narrowed: false, blocked: "frozen" }, "copy_cli"],
      ["failures empty", "failures", { narrowed: false }, "reanalyze"],
      ["stuck empty", "stuck", { narrowed: true }, "widen_filters"],
      ["models empty", "models", { narrowed: false }, "reanalyze"],
      ["sessions empty", "sessions", { narrowed: false }, "reanalyze"],
      ["prompts empty", "prompts", { narrowed: false }, "reanalyze"],
      ["explorer filtered out", "explorer_filtered", {}, "clear_filters"],
      ["nothing selected", "explain_unselected", {}, "select_top"],
      ["unknown empty state", "bogus", {}, "reload"],
    ];
    const got = await page.evaluate(async (inputs) => {
      // Non-literal specifier: the asset is browser-served, not a TS module,
      // so tsc must not resolve it at compile time (TS2307). The browser-side
      // dynamic import is unchanged.
      const asset: string = "/assets/guide.js";
      const mod = await import(asset);
      return inputs.map(([kind, ctx]) => mod.emptyStateAction(kind, ctx));
    }, rows.map((r) => [r[1], r[2]] as [string, Record<string, unknown>]));
    rows.forEach(([name, , , want], i) => {
      expect(got[i], name).toBe(want);
    });
  });
});

/** A synthetic global skill no seeded session invokes: an UNUSED finding. */
const UNUSED_SKILL =
  "---\nname: synthetic-unused\ndescription: Synthetic skill for the guided navigation fixture.\n---\n" +
  "Synthetic body text.\n";

/**
 * A stub advisor that streams one strict change block per entry as opencode
 * `--format json` text events, one line per event.
 */
async function writePlanStub(
  dir: string,
  changes: { target: string; before: string }[],
  delaySeconds = 0,
): Promise<string> {
  let plan = "Consider slimming the config.\n\n";
  for (const { target, before } of changes) {
    const sha = createHash("sha256").update(before).digest("hex");
    plan +=
      `### change ${target}\nsha-before: ${sha}\n--- before\n${before}--- after\nSynthetic guidance, trimmed.\n--- end\n`;
  }
  const events = plan
    .replace(/\n$/, "")
    .split("\n")
    .map((line) =>
      JSON.stringify({
        type: "text",
        timestamp: 1,
        sessionID: "stub",
        part: { id: "p", type: "text", text: line },
      }),
    );
  for (const ev of events) {
    if (ev.includes("'")) throw new Error("stub events must avoid single quotes");
  }
  const stub = join(dir, "plan-advisor.sh");
  const pause = delaySeconds > 0 ? `sleep ${delaySeconds}\n` : "";
  await fs.writeFile(
    stub,
    `#!/bin/sh\n${pause}${events.map((ev) => `printf '%s\\n' '${ev}'`).join("\n")}\n`,
  );
  await fs.chmod(stub, 0o755);
  return stub;
}

test("following only the next-step CTA leads from no store to a displayed plan", async ({
  page,
}) => {
  test.setTimeout(150_000);
  const home = await opencodeHome("guided-flow", 3);
  const skillDir = join(home.dir, "config", "opencode", "skills", "synthetic-unused");
  await fs.mkdir(skillDir, { recursive: true });
  const target = join(skillDir, "SKILL.md");
  const before = UNUSED_SKILL;
  await fs.writeFile(target, before);
  const stub = await writePlanStub(home.dir, [{ target, before }]);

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
    await dropStore(home);
    await gotoWithExchange(page, srv.launchUrl);

    const band = page.locator(".workflow-band");
    const cta = page.locator(".workflow-cta");
    await expect(band).toBeVisible();
    await expect(page.locator(".empty-state")).toBeVisible();

    // First run: the only emphasized button on the page is the analyze CTA.
    await expect(cta).toHaveCount(1);
    await expect(cta).toHaveText("Run Analyze");
    await expect(page.locator(".btn-primary:visible")).toHaveCount(1);
    await expect(page.locator(".btn-primary:visible")).toHaveText("Run Analyze");

    await cta.click();
    await expect(band.locator(".workflow-status-done")).toBeVisible({ timeout: 60_000 });

    // Fresh results: read them next, and the band's position moves there.
    await expect(cta).toHaveCount(1);
    await expect(cta).toHaveText("Open Health Check");
    const current = band.locator('[aria-current="step"]');
    await expect(current).toHaveCount(1);
    await expect(current).toContainText("Read the health check");

    await cta.click();
    await expect(cta).toHaveText("Open Optimize");
    await expect(band.locator('[aria-current="step"]')).toContainText("Optimize and apply");

    await cta.click();
    await expect(page.locator("#nav-tab-optimize")).toHaveAttribute("aria-selected", "true");
    // On Optimize the in-page Generate plan button is the CTA itself; the
    // locator names it without adding a second button.
    await expect(cta).toHaveCount(1);
    await expect(cta).toHaveText("Generate plan");
    await expect(page.locator(".workflow-locator")).toContainText("Next step: Generate plan");

    await cta.click();
    const change = page.locator(".opt-change");
    await expect(change).toBeVisible({ timeout: 60_000 });
    await expect(change).toContainText("SKILL.md");
  } finally {
    await stopWeb(srv);
  }
});

test("deselecting every change flips the CTA to selecting changes, and back", async ({
  page,
}) => {
  test.setTimeout(150_000);
  const home = await opencodeHome("guided-deselect", 3);
  // Two unused synthetic skills: the plan returns two applicable changes, so
  // deselecting all of them is a real operation, matching the BDD scenario.
  const skillDir = join(home.dir, "config", "opencode", "skills");
  const changes: { target: string; before: string }[] = [];
  for (const name of ["synthetic-unused-a", "synthetic-unused-b"]) {
    const dir = join(skillDir, name);
    await fs.mkdir(dir, { recursive: true });
    const target = join(dir, "SKILL.md");
    const before = UNUSED_SKILL.replaceAll("synthetic-unused", name);
    await fs.writeFile(target, before);
    changes.push({ target, before });
  }
  const stub = await writePlanStub(home.dir, changes);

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
    const next = page.locator(".workflow-locator .workflow-next");
    await page.getByRole("button", { name: "Generate plan" }).click();
    // Both applicable changes render once the plan result arrives (the stub
    // streams two blocks), so the count also signals completion.
    const change = page.locator(".opt-change");
    await expect(change).toHaveCount(2, { timeout: 60_000 });

    // The plan auto-selects every applicable change, so Apply is the step.
    await expect(next).toHaveAttribute("data-next", "apply_plan");
    const checks = page.locator(".opt-check");
    await expect(checks).toHaveCount(2);

    // Deselect everything: the disabled Apply stops being the CTA and the
    // guide asks for a selection instead.
    await checks.nth(0).click();
    await checks.nth(1).click();
    await expect(next).toHaveAttribute("data-next", "select_changes");
    await expect(page.locator(".workflow-locator .workflow-cta")).toHaveText(
      "Select changes to apply",
    );
    // Exactly one emphasized control on the page: the locator's CTA, not the
    // dead Apply button.
    await expect(page.locator(".workflow-cta")).toHaveCount(1);

    // Following it lands on the change list and marks it (plan A: scroll and
    // highlight), so the checkboxes have a visible target.
    await page.locator(".workflow-locator .workflow-cta").click();
    await expect(page.locator(".opt-change.opt-change-here")).toHaveCount(2);

    // Selecting one change flips the CTA back to Apply selected and clears
    // the mark with the re-render.
    await checks.nth(0).click();
    await expect(next).toHaveAttribute("data-next", "apply_plan");
    await expect(page.locator(".workflow-cta")).toHaveCount(1);
    await expect(page.locator(".workflow-cta")).toContainText("Apply selected");
    await expect(page.locator(".opt-change.opt-change-here")).toHaveCount(0);
  } finally {
    await stopWeb(srv);
  }
});

test("an empty view off Overview runs the analyze straight from its own button, in Japanese", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const home = await opencodeHome("guided-empty-tab", 2);
  const srv = await startWeb(home, ["--harness", "opencode"]);
  try {
    await dropStore(home);
    await gotoWithExchange(page, srv.launchUrl);
    await page.locator(".lang-btn", { hasText: "JA" }).click();
    await page.locator("#nav-tab-friction").click();

    const empty = page.locator(".empty-state");
    await expect(empty).toBeVisible();
    const run = empty.locator(".empty-state-cta");
    await expect(run).toHaveText("Analyze を実行");
    // The locator line still says where this tab sits and what comes next.
    await expect(page.locator(".workflow-locator")).toContainText("次の一手");

    await run.click();
    await expect(page.locator(".empty-state")).toHaveCount(0, { timeout: 60_000 });
    await expect(page.locator(".workflow-cta")).toHaveText("Health Check を開く");
  } finally {
    await stopWeb(srv);
  }
});

test("a frozen server without a store offers the terminal command as its one next step", async ({
  page,
}) => {
  const home = await opencodeHome("guided-frozen", 1);
  // --frozen cannot create a store: one CLI analyze must run first.
  await new Promise<void>((resolve, reject) => {
    execFile(repoBinary, ["--harness", "opencode", "analyze"], { env: childEnv(home) }, (err) =>
      err ? reject(err) : resolve(),
    );
  });
  const srv = await startWeb(home, ["--harness", "opencode", "--frozen"]);
  try {
    await dropStore(home);
    await gotoWithExchange(page, srv.launchUrl);
    const cta = page.locator(".workflow-cta");
    await expect(cta).toHaveCount(1);
    await expect(cta).toHaveText("Copy the analyze command");
    await expect(page.locator(".workflow-run")).toHaveCount(0);
    await expect(page.locator(".empty-state .empty-state-cta")).toHaveText("Copy the analyze command");

    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    await cta.click();
    await expect(page.locator(".toast")).toHaveText("Copied command to clipboard");
  } finally {
    await stopWeb(srv);
  }
});

test("widening a narrowed empty view reloads the views once", async ({ page }) => {
  // The seeded sessions sit in 2023, so a last-7-days window is empty.
  const home = await opencodeHome("guided-widen", 2);
  const srv = await startWeb(home, ["--harness", "opencode"]);
  try {
    await gotoWithExchange(page, srv.launchUrl);
    await page.locator("#control-scope").selectOption({ index: 2 });
    await page.locator("#control-window").selectOption("7d");
    await page.locator("#nav-tab-friction").click();
    const widen = page.locator(".empty-note-cta").first();
    await expect(widen).toHaveText("Show all time and projects");

    let doctorLoads = 0;
    page.on("request", (req) => {
      if (req.url().includes("/api/views/doctor")) doctorLoads += 1;
    });
    await widen.click();
    await expect(page.locator("#control-window")).toHaveValue("all");
    await expect(page.locator("#control-scope")).toHaveValue("");
    await page.waitForLoadState("networkidle");
    expect(doctorLoads).toBe(1);
  } finally {
    await stopWeb(srv);
  }
});

test("a plan generated after an unread re-analyze becomes the next step", async ({ page }) => {
  test.setTimeout(150_000);
  const home = await opencodeHome("guided-fresh-plan", 3);
  const skillDir = join(home.dir, "config", "opencode", "skills", "synthetic-unused");
  await fs.mkdir(skillDir, { recursive: true });
  const target = join(skillDir, "SKILL.md");
  await fs.writeFile(target, UNUSED_SKILL);
  // The pause keeps the plan run observable as "running".
  const stub = await writePlanStub(home.dir, [{ target, before: UNUSED_SKILL }], 3);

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
    const band = page.locator(".workflow-band");
    await band.locator(".workflow-reanalyze").click();
    await expect(band.locator(".workflow-status-done")).toBeVisible({ timeout: 60_000 });
    // Fresh results are unread: the band asks for the health check.
    await expect(page.locator(".workflow-cta")).toHaveText("Open Health Check");

    // Skip it and go straight to a plan.
    await page.locator("#nav-tab-optimize").click();
    const next = page.locator(".workflow-locator .workflow-next");
    await page.getByRole("button", { name: "Generate plan" }).click();
    await expect(next).toHaveAttribute("data-next", "wait_plan");
    await expect(page.locator(".opt-change")).toBeVisible({ timeout: 60_000 });
    await expect(next).toHaveAttribute("data-next", "apply_plan");
    await expect(page.locator(".workflow-cta")).toContainText("Apply selected");
  } finally {
    await stopWeb(srv);
  }
});

test("a config.toml broken while the server runs makes Settings the next step", async ({
  page,
}) => {
  const home = await opencodeHome("guided-broken-config", 1);
  const srv = await startWeb(home, ["--harness", "opencode"]);
  try {
    await dropStore(home);
    const configDir = join(home.dir, "config", "saniwalens");
    await fs.mkdir(configDir, { recursive: true });
    await fs.writeFile(join(configDir, "config.toml"), "this is = = not toml\n");
    await gotoWithExchange(page, srv.launchUrl);

    const cta = page.locator(".workflow-cta");
    await expect(cta).toHaveCount(1);
    await expect(cta).toHaveText("Open Settings");
    await cta.click();
    await expect(page.locator(".settings-panel")).toBeVisible();
  } finally {
    await stopWeb(srv);
  }
});
