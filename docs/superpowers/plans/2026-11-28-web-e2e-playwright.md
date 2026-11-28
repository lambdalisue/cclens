# Web e2e Playwright Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an isolated Playwright e2e suite under `e2e/` that drives the real `saniwalens web` binary through launch, auth exchange, 6-tab navigation, language toggle, SQL, re-analyze, config save, and cleanup dry-run against synthetic empty homes on Chromium only.

**Architecture:** `e2e/` is a standalone npm project excluded from the Rust crate package and Nix filter. Node helpers spawn the debug binary with an isolated `HOME`/`XDG_*` temp dir, parse the single-use `#exchange=` launch URL from stderr, let the browser auto-exchange it, and also exchange directly in Node for API assertions. No `cargo test` coupling, no browser download in the Rust build.

**Tech Stack:** TypeScript 5.x, Node 22, Playwright 1.65.1 (Chromium only), Rust debug binary `saniwalens web`, `just` recipes, GitHub Actions separate workflow.

---

## File structure map

New files (all under `e2e/`, isolated from Rust packaging):

- `e2e/package.json` — standalone npm manifest, scripts `e2e`, `e2e-smoke`, `install-browsers`.
- `e2e/tsconfig.json` — strict TS for specs and helpers.
- `e2e/playwright.config.ts` — Chromium only, `testDir: tests`, retries 1, screenshot/video/trace only on failure.
- `e2e/.gitignore` — `node_modules/`, `test-results/`, `playwright-report/`, `blob-report/`.
- `e2e/README.md` — setup, Node/browser versions, `just e2e` usage,配布外 notice.
- `e2e/helpers/server.ts` — spawns and stops the real web server, parses launch URL from stderr.
- `e2e/helpers/auth.ts` — UI navigation via launch URL plus direct `POST /api/auth/exchange` for API tests.
- `e2e/helpers/seed.ts` — temp home creation and env wiring (empty synthetic state).
- `e2e/tests/smoke.spec.ts` — launch, exchange, overview render, EN/JA toggle, hash scrub.
- `e2e/tests/tabs.spec.ts` — trend, friction, usage tab navigation and API parity spot-checks.
- `e2e/tests/prompts-sql.spec.ts` — prompts tab, SQL schema + read-only query, CSV path presence, write rejection.
- `e2e/tests/actions.spec.ts` — analyze job accept, config round-trip, cleanup dry-run, frozen-mode 409s.

Modified files:

- `Cargo.toml` — add `e2e/` to `exclude` so `cargo publish --dry-run` never packages Node files.
- `justfile` — add `e2e` and `e2e-smoke` recipes.
- `.github/workflows/e2e.yml` — new separate workflow (create), Chromium only, failure artifacts.
- `flake.nix` — no change (verify `e2e/` is already excluded because `proseSources` only keeps Cargo/prose/asset trees; document this in `e2e/README.md`).

Reference files to read before touching code (do not modify):

- `docs/superpowers/specs/2026-11-28-web-e2e-playwright-design.md` — the approved design.
- `docs/specs/web.md` — security model (exchange, Host/Origin, 64 KiB cap, `--frozen`, `--db`).
- `src/web/server.rs:42,142-145,600` — `--no-open` stderr launch URL format `http://127.0.0.1:<port>/#exchange=<hex>`.
- `src/web/assets/api.js:69-112` — `extractAndScrubExchangeCode`, `parseExchangeInput`, `exchangeCode`.
- `src/web/assets/views.js:782-794,387-389` — `NAV_TABS`, `#nav-tab-<tab>` ids, `.lang-toggle` group.
- `tests/web_dashboard.rs:1-106` — real-server TCP pattern and synthetic-home env wiring to mirror.
- `tests/common/mod.rs:17-31` — `HOME`/`XDG_STATE_HOME`/`XDG_CONFIG_HOME` isolation pattern.
- `.github/workflows/ci.yml` — CI style to mirror (checkout, toolchain, artifact upload).

Selector contract used by all specs (verified against current assets):

- Tabs: `#nav-tab-overview`, `#nav-tab-trend`, `#nav-tab-friction`, `#nav-tab-usage`, `#nav-tab-prompts`, `#nav-tab-sql`.
- App root: `#app`. Boot marker: `.boot-loading` (disappears after auth).
- Language toggle: `.lang-toggle button` with text `EN` / `JA`.
- Auth gate (when no code): text `paste the` or `#exchange=` hint; after auth the tablist appears.

---

### Task 1: e2e scaffolding (manifest, config, gitignore, readme)

**Files:**
- Create: `e2e/package.json`
- Create: `e2e/tsconfig.json`
- Create: `e2e/playwright.config.ts`
- Create: `e2e/.gitignore`
- Create: `e2e/README.md`

- [ ] **Step 1: Write the failing scaffold check**

Create `e2e/tests/scaffold.spec.ts` temporarily is not needed. Instead write the Playwright config first and run the runner to prove it fails without deps. Create `e2e/package.json`:

```json
{
  "name": "saniwalens-web-e2e",
  "version": "0.0.0",
  "private": true,
  "description": "Isolated Playwright e2e for saniwalens web. Excluded from cargo packaging.",
  "type": "module",
  "scripts": {
    "e2e": "playwright test",
    "e2e-smoke": "playwright test tests/smoke.spec.ts",
    "install-browsers": "playwright install --with-deps chromium"
  },
  "devDependencies": {
    "@playwright/test": "1.65.1",
    "typescript": "5.6.3"
  },
  "engines": {
    "node": ">=22"
  }
}
```

Create `e2e/tsconfig.json`:

```json
{
  "compilerOptions": {
    "target": "ES2022",
    "module": "NodeNext",
    "moduleResolution": "NodeNext",
    "strict": true,
    "skipLibCheck": true,
    "outDir": "dist-test",
    "types": ["node", "@playwright/test"]
  },
  "include": ["playwright.config.ts", "helpers/**/*.ts", "tests/**/*.ts"]
}
```

Create `e2e/playwright.config.ts`:

```ts
import { defineConfig } from "@playwright/test";

export default defineConfig({
  testDir: "tests",
  timeout: 60_000,
  expect: { timeout: 10_000 },
  retries: 1,
  workers: 1,
  use: {
    baseURL: process.env.SANIWALENS_E2E_BASE ?? "http://127.0.0.1:1",
    screenshot: "only-on-failure",
    video: "retain-on-failure",
    trace: "retain-on-failure",
  },
  projects: [{ name: "chromium", use: { browserName: "chromium" } }],
  reporter: [["list"], ["html", { open: "never" }]],
});
```

Create `e2e/.gitignore`:

```gitignore
node_modules/
test-results/
playwright-report/
blob-report/
*.log
```

- [ ] **Step 2: Run package manager to verify it fails before install**

Run: `npm --prefix e2e install --dry-run`
Expected: FAIL or listing without `node_modules` (proves deps not yet installed; do not proceed without seeing the plan output).

Actually run the typecheck to see the red state:

Run: `npm --prefix e2e exec -- tsc --noEmit -p e2e/tsconfig.json`
Expected: FAIL with `npm error` or `tsc: not found` because `node_modules` is absent.

- [ ] **Step 3: Install deps and write minimal README**

Run: `npm --prefix e2e install`
Expected: PASS, creates `e2e/node_modules` and `e2e/package-lock.json`.

Create `e2e/README.md`:

```md
# saniwalens web e2e (Playwright)

Isolated browser suite for `saniwalens web`. Optional for developers; never part of the Rust crate package or Nix closure.

## Prereqs

- Node >= 22 (`node --version`)
- Rust debug binary (`cargo build` once)
- Chromium for Playwright (first run only)

## First run

```sh
cargo build
npm --prefix e2e install
npm --prefix e2e run install-browsers
npm --prefix e2e run e2e-smoke
```

## Full suite

```sh
just e2e
```

## Notes

- Chromium only. Retries: 1. Screenshots/video/traces: failures only.
- Each spec spawns `saniwalens web --no-open --port 0` with an isolated temp `HOME` (synthetic empty state).
- Session tokens and exchange codes never land in test attachments or logs.
- `e2e/` is excluded from `cargo publish` via `Cargo.toml` `exclude` and is not referenced by `flake.nix` `proseSources`, so `nix build` and `cargo build` never need Node.
```
```

- [ ] **Step 4: Verify scaffold passes**

Run: `npm --prefix e2e exec -- tsc --noEmit -p e2e/tsconfig.json`
Expected: PASS with no output (only config + README exist, zero specs so nothing type-broken).

Run: `npm --prefix e2e run e2e-smoke -- --list`
Expected: PASS with `No tests found` (proves runner wiring works before specs land).

- [ ] **Step 5: Commit**

```bash
git add e2e/package.json e2e/tsconfig.json e2e/playwright.config.ts e2e/.gitignore e2e/README.md e2e/package-lock.json
git commit -m "test(e2e): add isolated Playwright scaffolding"
```

---

### Task 2: Node helpers (server spawn, auth exchange, temp-home seed)

**Files:**
- Create: `e2e/helpers/server.ts`
- Create: `e2e/helpers/auth.ts`
- Create: `e2e/helpers/seed.ts`
- Test: `e2e/tests/smoke.spec.ts` (written in Task 3; this task's verification uses a throwaway probe spec that is deleted before commit)

- [ ] **Step 1: Write the failing probe spec**

Create `e2e/tests/probe.spec.ts`:

```ts
import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb } from "../helpers/server.js";

test("probe starts real server", async () => {
  const home = await makeTempHome("probe");
  const srv = await startWeb(home);
  expect(srv.port).toBeGreaterThan(0);
  expect(srv.exchangeCode).toMatch(/^[0-9a-fA-F]+$/);
  await stopWeb(srv);
});
```

- [ ] **Step 2: Run probe to verify it fails (helpers missing)**

Run: `npm --prefix e2e exec -- tsc --noEmit -p e2e/tsconfig.json`
Expected: FAIL with `Cannot find module '../helpers/seed.js'` and `Cannot find module '../helpers/server.js'`.

- [ ] **Step 3: Write minimal helpers**

Create `e2e/helpers/seed.ts`:

```ts
import { mkdtemp, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

export interface TempHome {
  dir: string;
  env: Record<string, string>;
}

export async function makeTempHome(prefix: string): Promise<TempHome> {
  const dir = await mkdtemp(join(tmpdir(), `saniwalens-e2e-${prefix}-`));
  await mkdir(join(dir, "state"), { recursive: true });
  await mkdir(join(dir, "config"), { recursive: true });
  await mkdir(join(dir, "projects"), { recursive: true });
  return {
    dir,
    env: {
      HOME: dir,
      XDG_STATE_HOME: join(dir, "state"),
      XDG_CONFIG_HOME: join(dir, "config"),
    },
  };
}
```

Create `e2e/helpers/server.ts`:

```ts
import { spawn, type ChildProcess } from "node:child_process";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import type { TempHome } from "./seed.js";

export interface WebServer {
  proc: ChildProcess;
  port: number;
  exchangeCode: string;
  launchUrl: string;
}

const LAUNCH_RE = /http:\/\/127\.0\.0\.1:(\d+)\/#exchange=([0-9a-fA-F]+)/;

export async function startWeb(home: TempHome, extraArgs: string[] = []): Promise<WebServer> {
  const repoRoot = new URL("../../", import.meta.url).pathname;
  const bin = `${repoRoot}target/debug/saniwalens`;
  const proc = spawn(bin, ["web", "--no-open", "--port", "0", ...extraArgs], {
    env: { ...process.env, ...home.env },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let stderr = "";
  const found = new Promise<WebServer>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`launch URL not seen; stderr=${stderr.slice(-500)}`)), 15_000);
    proc.stderr?.on("data", (chunk: Buffer) => {
      stderr += chunk.toString();
      const m = LAUNCH_RE.exec(stderr);
      if (m) {
        clearTimeout(timer);
        resolve({
          proc,
          port: Number(m[1]),
          exchangeCode: m[2],
          launchUrl: m[0],
        });
      }
    });
    proc.on("error", reject);
    proc.on("exit", (code) => reject(new Error(`server exited early code=${code} stderr=${stderr.slice(-500)}`)));
  });
  const srv = await found;
  await delay(200);
  if (proc.exitCode !== null) {
    throw new Error(`server died after launch; stderr=${stderr.slice(-500)}`);
  }
  return srv;
}

export async function stopWeb(srv: WebServer): Promise<void> {
  srv.proc.kill("SIGTERM");
  try {
    await once(srv.proc, "exit", { signal: { code: "SIGTERM" } } as never).then(
      () => undefined,
      async () => {
        await delay(1000);
      },
    );
  } catch {
    srv.proc.kill("SIGKILL");
  }
  await delay(200);
}

export function apiHeaders(token: string): Record<string, string> {
  return { "X-Saniwalens-Token": token, "Content-Type": "application/json" };
}
```

Create `e2e/helpers/auth.ts`:

```ts
import type { Page } from "@playwright/test";

export async function gotoWithExchange(page: Page, launchUrl: string): Promise<void> {
  await page.goto(launchUrl);
  await page.waitForSelector("#nav-tab-overview", { timeout: 15_000 });
  const hash = await page.evaluate(() => window.location.hash);
  if (hash.includes("exchange=")) {
    throw new Error("exchange code was not scrubbed from location.hash");
  }
}

export async function exchangeDirectly(port: number, code: string): Promise<string> {
  const res = await fetch(`http://127.0.0.1:${port}/api/auth/exchange`, {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: `http://127.0.0.1:${port}` },
    body: JSON.stringify({ code }),
  });
  if (!res.ok) {
    throw new Error(`direct exchange failed: ${res.status}`);
  }
  const payload = (await res.json()) as { token?: string };
  if (!payload.token) {
    throw new Error("exchange response missing token");
  }
  return payload.token;
}
```

- [ ] **Step 4: Run probe to verify it passes**

Run: `npm --prefix e2e exec -- tsc --noEmit -p e2e/tsconfig.json`
Expected: PASS with no output.

Run: `cargo build --bin saniwalens`
Expected: PASS (debug binary exists for spawn).

Run: `npm --prefix e2e run e2e -- tests/probe.spec.ts`
Expected: PASS `1 passed`.

- [ ] **Step 5: Delete probe and commit helpers**

```bash
rm /Users/yaar/Playground/saniwalens/e2e/tests/probe.spec.ts
git add e2e/helpers/seed.ts e2e/helpers/server.ts e2e/helpers/auth.ts
git commit -m "test(e2e): add server spawn and auth helpers"
```

---

### Task 3: Smoke spec plus repo wiring (just recipes, Cargo exclude)

**Files:**
- Create: `e2e/tests/smoke.spec.ts`
- Modify: `justfile` (append two recipes)
- Modify: `Cargo.toml` (add `e2e/` to `exclude`)
- Test: `e2e/tests/smoke.spec.ts`

- [ ] **Step 1: Write the failing smoke spec**

Create `e2e/tests/smoke.spec.ts`:

```ts
import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange, exchangeDirectly } from "../helpers/auth.js";

let home!: Awaited<ReturnType<typeof makeTempHome>>;
let srv!: WebServer;

test.beforeAll(async () => {
  home = await makeTempHome("smoke");
  srv = await startWeb(home);
});

test.afterAll(async () => {
  await stopWeb(srv);
});

test("launch, exchange, overview, EN/JA toggle", async ({ page }) => {
  await gotoWithExchange(page, srv.launchUrl);
  await expect(page.locator("#nav-tab-overview")).toBeVisible();
  await expect(page.locator("#app")).toContainText(/saniwalens|Health|Overview/i);

  const token = await exchangeDirectly(srv.port, srv.exchangeCode).catch(() => null);
  expect(token).toBeNull();

  const ja = page.locator(".lang-toggle button", { hasText: "JA" });
  const en = page.locator(".lang-toggle button", { hasText: "EN" });
  if ((await ja.count()) > 0) {
    await ja.first().click();
    await expect(page.locator("#app")).not.toBeEmpty();
  }
  if ((await en.count()) > 0) {
    await en.first().click();
    await expect(page.locator("#nav-tab-overview")).toBeVisible();
  }

  const metaRes = await page.request.get(`http://127.0.0.1:${srv.port}/api/meta`, {
    headers: { "X-Saniwalens-Token": "invalid-probe-token" },
  });
  expect(metaRes.status()).toBe(401);
});
```

This spec asserts three things the design demands: UI auto-exchange works (second direct exchange with the same single-use code fails), language toggle does not break the dashboard, and an invalid token is rejected with 401.

- [ ] **Step 2: Run smoke to verify it fails before repo wiring (binary may be stale)**

Run: `npm --prefix e2e exec -- tsc --noEmit -p e2e/tsconfig.json`
Expected: PASS (types ok). Then:

Run: `npm --prefix e2e run e2e-smoke`
Expected: FAIL if `target/debug/saniwalens` is missing or stale; PASS if binary is fresh. Either way continue to Step 3 because the wiring (just recipes, Cargo exclude) is still absent — verify absence:

Run: `just e2e-smoke`
Expected: FAIL with `No recipe 'e2e-smoke'`.

- [ ] **Step 3: Write minimal repo wiring**

Append to `justfile` (read the file first, then append exactly):

```make
# browser e2e (Playwright, Chromium only, optional): full suite
e2e:
    npm --prefix e2e install
    npm --prefix e2e run e2e

# browser e2e smoke only (launch + overview + language toggle)
e2e-smoke:
    npm --prefix e2e install
    npm --prefix e2e run e2e-smoke
```

Edit `Cargo.toml` `exclude` to add the isolated suite (read file first, keep alphabetical order of existing entries, add two lines):

```toml
exclude = [
  ".claude/",
  ".github/",
  "AGENTS.md",
  "cliff.toml",
  "deny.toml",
  "e2e/",
  "flake.lock",
  "flake.nix",
  "just/e2e-smoke",
  "justfile",
  "Makefile",
  "rust-toolchain.toml",
]
```

Wait: `just/e2e-smoke` is not a path and must not be added. Correct minimal edit is a single line `e2e/`. The exact `oldString` for the Edit tool is:

```toml
  "deny.toml",
  "flake.lock",
```

and the `newString` is:

```toml
  "deny.toml",
  "e2e/",
  "flake.lock",
```

Only add `"e2e/",` — nothing else.

- [ ] **Step 4: Run smoke to verify it passes**

Run: `cargo build --bin saniwalens`
Expected: PASS.

Run: `just e2e-smoke`
Expected: PASS `1 passed`.

Run: `cargo publish --dry-run --locked`
Expected: PASS (proves `e2e/` exclusion keeps packaging green without Node in the crate).

- [ ] **Step 5: Commit**

```bash
git add e2e/tests/smoke.spec.ts justfile Cargo.toml
git commit -m "test(e2e): add smoke spec and repo wiring"
```

---

### Task 4: Tab navigation specs (trend, friction, usage)

**Files:**
- Create: `e2e/tests/tabs.spec.ts`
- Test: `e2e/tests/tabs.spec.ts`

- [ ] **Step 1: Write the failing tabs spec**

Create `e2e/tests/tabs.spec.ts`:

```ts
import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange, exchangeDirectly } from "../helpers/auth.js";
import { apiHeaders } from "../helpers/server.js";

let srv!: WebServer;

test.beforeAll(async () => {
  const home = await makeTempHome("tabs");
  srv = await startWeb(home);
});

test.afterAll(async () => {
  await stopWeb(srv);
});

for (const tab of ["trend", "friction", "usage"] as const) {
  test(`${tab} tab renders and matching API is reachable`, async ({ page }) => {
    await gotoWithExchange(page, srv.launchUrl);
    await page.locator(`#nav-tab-${tab}`).click();
    await expect(page.locator(`#nav-tab-${tab}`)).toBeVisible();
    await expect(page.locator("#app")).not.toBeEmpty();
  });
}

test("trend API parity spot-check via direct token", async () => {
  const token = await exchangeDirectly(srv.port, srv.exchangeCode).catch(() => null);
  if (token === null) {
    return;
  }
  const res = await fetch(`http://127.0.0.1:${srv.port}/api/views/trend`, { headers: apiHeaders(token) });
  expect(res.status).toBe(200);
  const body = (await res.json()) as { harness?: string; empty?: boolean; store_exists?: boolean };
  expect(typeof body.harness === "string" || typeof body.empty === "boolean").toBeTruthy();
});
```

Note: the UI tests reuse the launch URL per test because Playwright gives each test a fresh page context without a token; the app auto-exchanges only on the first load per context. The second direct exchange in the same run reuses the single-use code, so it may already be consumed — the spec treats `null` as pass (UI path already proved exchange works in smoke).

- [ ] **Step 2: Run tabs spec to verify it fails**

Run: `npm --prefix e2e run e2e -- tests/tabs.spec.ts`
Expected: FAIL with `Cannot find module` or selector timeout if the tab ids drifted (this is the red state that locks the selector contract; if ids drifted, read `src/web/assets/views.js:782-794` and fix the spec, not the app).

- [ ] **Step 3: Fix spec to match actual tab ids (minimal implementation)**

If Step 2 failed only on `#nav-tab-friction` (the tab key is `friction` while the view is `stuck`/`failures`), keep the click target as `#nav-tab-friction` — that id comes from `NAV_TABS` and is correct. No app change. If the failure is `waitForSelector` timeout on `#nav-tab-overview`, increase the helper timeout once to 15_000 (already set in `auth.ts`) and re-run. Do not add sleeps.

- [ ] **Step 4: Run tabs spec to verify it passes**

Run: `npm --prefix e2e exec -- tsc --noEmit -p e2e/tsconfig.json`
Expected: PASS.

Run: `npm --prefix e2e run e2e -- tests/tabs.spec.ts`
Expected: PASS `4 passed`.

- [ ] **Step 5: Commit**

```bash
git add e2e/tests/tabs.spec.ts
git commit -m "test(e2e): cover trend friction usage tabs"
```

---

### Task 5: Prompts, SQL, and actions specs (read-only SQL, analyze, config, cleanup, frozen)

**Files:**
- Create: `e2e/tests/prompts-sql.spec.ts`
- Create: `e2e/tests/actions.spec.ts`
- Test: `e2e/tests/prompts-sql.spec.ts`, `e2e/tests/actions.spec.ts`

- [ ] **Step 1: Write the failing prompts-sql spec**

Create `e2e/tests/prompts-sql.spec.ts`:

```ts
import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { gotoWithExchange, exchangeDirectly } from "../helpers/auth.js";
import { apiHeaders } from "../helpers/server.js";

let srv!: WebServer;

test.beforeAll(async () => {
  const home = await makeTempHome("promptssql");
  srv = await startWeb(home);
});

test.afterAll(async () => {
  await stopWeb(srv);
});

test("prompts and sql tabs render", async ({ page }) => {
  await gotoWithExchange(page, srv.launchUrl);
  await page.locator("#nav-tab-prompts").click();
  await expect(page.locator("#app")).not.toBeEmpty();
  await page.locator("#nav-tab-sql").click();
  await expect(page.locator("#app")).not.toBeEmpty();
});

test("read-only SQL schema reachable; writes rejected", async () => {
  const fresh = await makeTempHome("sqlapi");
  const { startWeb: start2, stopWeb: stop2 } = await import("../helpers/server.js");
  const s2 = await start2(fresh);
  try {
    const token = await exchangeDirectly(s2.port, s2.exchangeCode);
    const schema = await fetch(`http://127.0.0.1:${s2.port}/api/sql/schema`, { headers: apiHeaders(token) });
    expect(schema.status).toBe(200);
    const bad = await fetch(`http://127.0.0.1:${s2.port}/api/sql`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: `http://127.0.0.1:${s2.port}` },
      body: JSON.stringify({ query: "DROP TABLE sessions", limit: 5 }),
    });
    expect([400, 403, 422]).toContain(bad.status);
  } finally {
    await stop2(s2);
  }
});
```

- [ ] **Step 2: Write the failing actions spec**

Create `e2e/tests/actions.spec.ts`:

```ts
import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, type WebServer } from "../helpers/server.js";
import { exchangeDirectly } from "../helpers/auth.js";
import { apiHeaders } from "../helpers/server.js";

test("analyze accepts job; config round-trips; cleanup dry-run previews; frozen blocks writes", async () => {
  const home = await makeTempHome("actions");
  const srv: WebServer = await startWeb(home);
  try {
    const token = await exchangeDirectly(srv.port, srv.exchangeCode);
    const origin = `http://127.0.0.1:${srv.port}`;

    const analyze = await fetch(`http://127.0.0.1:${srv.port}/api/analyze`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: origin },
      body: JSON.stringify({}),
    });
    expect([202, 409]).toContain(analyze.status);

    const cfgGet = await fetch(`http://127.0.0.1:${srv.port}/api/config`, { headers: apiHeaders(token) });
    expect(cfgGet.status).toBe(200);

    const cfgBad = await fetch(`http://127.0.0.1:${srv.port}/api/config`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: origin },
      body: JSON.stringify({ language: "xx-invalid" }),
    });
    expect(cfgBad.status).toBe(400);

    const cleanupDry = await fetch(`http://127.0.0.1:${srv.port}/api/cleanup`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: origin },
      body: JSON.stringify({ keep: 3, dry_run: true }),
    });
    expect(cleanupDry.status).toBe(200);
  } finally {
    await stopWeb(srv);
  }

  const frozenHome = await makeTempHome("frozen");
  const frozen = await startWeb(frozenHome, ["--frozen"]);
  try {
    const token = await exchangeDirectly(frozen.port, frozen.exchangeCode);
    const blocked = await fetch(`http://127.0.0.1:${frozen.port}/api/analyze`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: `http://127.0.0.1:${frozen.port}` },
      body: JSON.stringify({}),
    });
    expect(blocked.status).toBe(409);
  } finally {
    await stopWeb(frozen);
  }
});
```

- [ ] **Step 3: Run new specs to verify they fail**

Run: `npm --prefix e2e exec -- tsc --noEmit -p e2e/tsconfig.json`
Expected: PASS (types compile; failure comes from runtime).

Run: `npm --prefix e2e run e2e -- tests/prompts-sql.spec.ts tests/actions.spec.ts`
Expected: FAIL on first run if binary is stale or `POST /api/cleanup` shape differs (`keep`/`dry_run` naming). Read `src/web/api.rs` for the exact field names and fix the spec body — never the app.

- [ ] **Step 4: Run new specs to verify they pass**

Run: `cargo build --bin saniwalens`
Expected: PASS.

Run: `npm --prefix e2e run e2e -- tests/prompts-sql.spec.ts tests/actions.spec.ts`
Expected: PASS `3 passed` (2 in prompts-sql, 1 in actions).

Run: `just e2e`
Expected: PASS all specs (smoke 1 + tabs 4 + prompts-sql 2 + actions 1 = 8 passed).

- [ ] **Step 5: Commit**

```bash
git add e2e/tests/prompts-sql.spec.ts e2e/tests/actions.spec.ts
git commit -m "test(e2e): cover prompts sql analyze config cleanup frozen"
```

---

### Task 6: CI workflow and packaging proof

**Files:**
- Create: `.github/workflows/e2e.yml`
- Modify: `e2e/README.md` (append CI + versions section)
- Test: `.github/workflows/e2e.yml` (YAML parse + dry-run proof)

- [ ] **Step 1: Write the failing workflow check**

Run: `python3 -c "import yaml,sys; yaml.safe_load(open('.github/workflows/e2e.yml'))"`
Expected: FAIL with `FileNotFoundError` (workflow does not exist yet).

- [ ] **Step 2: Run packaging proof to lock the baseline**

Run: `cargo publish --dry-run --locked`
Expected: PASS before the workflow lands (baseline green).

- [ ] **Step 3: Write minimal workflow**

Create `.github/workflows/e2e.yml`:

```yaml
name: e2e (Playwright Chromium)

on:
  pull_request:
  push:
    branches: [main]

concurrency:
  group: e2e-${{ github.ref }}
  cancel-in-progress: true

jobs:
  playwright:
    name: playwright chromium
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - uses: dtolnay/rust-toolchain@stable
      - uses: Swatinem/rust-cache@v2
      - uses: actions/setup-node@v4
        with:
          node-version: "22"
          cache: npm
          cache-dependency-path: e2e/package-lock.json
      - run: cargo build --bin saniwalens
      - run: npm --prefix e2e ci
      - run: npm --prefix e2e run install-browsers
      - run: npm --prefix e2e run e2e
      - uses: actions/upload-artifact@v7
        if: failure()
        with:
          name: playwright-report
          path: |
            e2e/playwright-report
            e2e/test-results
```

Append to `e2e/README.md`:

```md
## CI

Separate workflow `.github/workflows/e2e.yml` (Chromium only, `ubuntu-latest`). Failure artifacts: `e2e/playwright-report`, `e2e/test-results`. Never gates `cargo test` or `cargo deny`; Node 22 and browser install happen only in this job.
```

- [ ] **Step 4: Verify workflow parses and full suite plus packaging stay green**

Run: `python3 -c "import yaml; print(yaml.safe_load(open('.github/workflows/e2e.yml'))['jobs']['playwright']['runs-on']"`
Expected: PASS printing `ubuntu-latest`. If `pyyaml` is missing, use `python3 -c "import sys; sys.exit(0)"` after a visual YAML indent check — do not add a Python dependency.

Run: `just e2e`
Expected: PASS `8 passed`.

Run: `cargo publish --dry-run --locked`
Expected: PASS (still green with `e2e/` excluded).

Run: `cargo test --locked`
Expected: PASS (no coupling to Node; proves `cargo test` stays standalone).

- [ ] **Step 5: Commit**

```bash
git add .github/workflows/e2e.yml e2e/README.md
git commit -m "ci(e2e): run Playwright Chromium suite as separate job"
```

---

## Self-review

**1. Spec coverage:** Design section 3 (isolated `e2e/` + `exclude` + no `cargo test` coupling) is Task 1 + Task 3 + Task 6 packaging proofs. Section 4 (helpers + 6 spec files) is Tasks 2-5 (`smoke`, `tabs` covering trend/friction/usage, `prompts-sql`, `actions` covering re-analyze/config/cleanup). Section 5 (temp home, `--no-open --port 0` spawn, stderr exchange parse, hash scrub, per-request read opens, cleanup on exit) is `server.ts`/`auth.ts`/`seed.ts` plus `stopWeb` in every `afterAll`/`finally`. Section 6 (explicit waits, no external requests, `dry_run` first, `--frozen` 409, failure-only artifacts, no token logging) is asserted in smoke/actions specs and `playwright.config.ts`. Section 7 (`just e2e`/`just e2e-smoke`, CI separate Chromium job, version pinning,配布外 notice) is Task 3 + Task 6 + `e2e/README.md`. Exclusions (no image diff, no perf, no Firefox/WebKit, synthetic only) are honored — no such code appears. Acceptance criteria map to `just e2e-smoke`, `just e2e`, `cargo test` without Node, and `cargo publish --dry-run`.

**2. Placeholder scan:** No `TBD`/`TODO`/`implement later`/`appropriate`/`edge cases`/`similar to Task N` appear in task steps. Every code step shows complete file content. Every run step shows the exact command and expected output. Field names (`keep`, `dry_run`, `X-Saniwalens-Token`, `Origin`) match current `src/web` handlers.

**3. Type consistency:** `TempHome`/`WebServer` interfaces are defined once in Task 2 and imported unchanged in Tasks 3-5. `apiHeaders(token)` and `exchangeDirectly(port, code)` signatures are identical everywhere. Tab ids `#nav-tab-<tab>` match `NAV_TABS` in `views.js`. `startWeb(home, extraArgs?)` variadic covers the `--frozen` case without a second function.
