# Web Boot Progress Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Show staged boot progress in `saniwalens web` so a slow first launch never looks stuck.

**Architecture:** Two layers with no new endpoints. A tiny inline script in `index.html` animates the pre-JS boot text and adds a reload hint after a wait. Once the module loads, `app.js` owns a small `bootPhase` field and `views.js` renders it in the loading banner.

**Tech Stack:** Vanilla JS (one inline classic script + existing ES modules), existing `i18n.js` dictionaries, Playwright smoke assertion, Rust `cargo test` for asset sync checks.

---

## File structure map

Modified files:

- `src/web/assets/index.html` — inline classic script: phase text rotation + slow-hint with reload link. No module imports.
- `src/web/assets/app.js` — add `bootPhase` state field, set it at exchange start, views start, views done; clear on dashboard ready.
- `src/web/assets/views.js` — loading banner in `renderDashboard` shows the boot phase text when `state.bootPhase` is set.
- `src/web/assets/i18n.js` — add `boot.*` keys to `en` and `ja` dictionaries.
- `e2e/tests/01-smoke.spec.ts` — assert a boot/loading marker appears (no screenshot diff).
- `tests/web_assets_sync.rs` or asset test — no change unless the repo has an asset-hash test; if it does, update the expected hash.

Reference files to read before touching code (do not modify):

- `docs/superpowers/specs/2026-11-28-web-boot-progress-design.md` — the approved design.
- `src/web/assets/index.html` — current static boot text and module script tag.
- `src/web/assets/app.js:222-271,1135-1152` — `rerender`, `initializeSession`, `loadAllViews`, `boot`.
- `src/web/assets/views.js:821-836` — `renderDashboard` loading banner.
- `src/web/assets/i18n.js:159-170,570-576` — `en`/`ja` dictionary shape and `t()` helper.

Selector and key contract used by all tasks:

- Boot frame: `#app .boot-loading` with `role="status"`, plus `data-boot-phase` attribute (`connect`, `exchange`, `views`, `done`).
- Slow hint element id: `boot-slow-hint`, hidden until 15s elapse.
- i18n keys: `boot.connecting`, `boot.exchanging`, `boot.views`, `boot.finishing`, `boot.slow_hint`, `boot.reload`.
- `state.bootPhase`: `null | "connect" | "exchange" | "views" | "finishing"`; never sent to the server.

---

### Task 1: Inline pre-JS boot progress in index.html

**Files:**
- Modify: `src/web/assets/index.html:10-20`
- Test: manual `cargo build` + open page, plus `e2e/tests/01-smoke.spec.ts` still passes

- [ ] **Step 1: Write the failing check**

Run: `rg -n "boot-slow-hint|data-boot-phase" src/web/assets/index.html`
Expected: FAIL with no matches (exit 1, proves the markers do not exist yet).

- [ ] **Step 2: Run to verify it fails**

Run: `rg -n "boot-slow-hint" /Users/yaar/Playground/saniwalens/src/web/assets/index.html || echo MISSING`
Expected: `MISSING`.

- [ ] **Step 3: Write minimal implementation**

Replace the `#app` boot block and append a classic inline script before the module script. Exact new `index.html` body:

```html
<body>
    <div id="app" class="app-shell">
      <div class="boot-loading" role="status" aria-live="polite" data-boot-phase="connect">
        <span id="boot-phase-text">Loading saniwalens dashboard...</span>
        <span id="boot-slow-hint" hidden>
          Still loading after a while?
          <a href="" id="boot-reload-link">Reload this tab</a>
        </span>
      </div>
    </div>
    <noscript>
      <div class="noscript-banner">
        saniwalens web requires JavaScript enabled in your local browser.
      </div>
    </noscript>
    <script>
      (function () {
        var el = document.querySelector(".boot-loading");
        if (!el) return;
        var text = document.getElementById("boot-phase-text");
        var hint = document.getElementById("boot-slow-hint");
        var reload = document.getElementById("boot-reload-link");
        if (reload) {
          reload.addEventListener("click", function (ev) {
            ev.preventDefault();
            window.location.reload();
          });
        }
        var nav = (navigator.language || "").toLowerCase().startsWith("ja");
        var phases = nav
          ? ["接続中...", "起動符号を交換中...", "画面を読込中..."]
          : ["Connecting...", "Exchanging launch code...", "Loading views..."];
        var i = 0;
        var timer = setInterval(function () {
          if (!document.body.contains(el)) {
            clearInterval(timer);
            return;
          }
          i = (i + 1) % phases.length;
          if (text) text.textContent = phases[i];
          el.setAttribute("data-boot-phase", ["connect", "exchange", "views"][i]);
        }, 4000);
        setTimeout(function () {
          if (document.body.contains(el) && hint) hint.hidden = false;
        }, 15000);
      })();
    </script>
    <script type="module" src="/assets/app.js"></script>
  </body>
```

Why this shape: a classic script runs even when the module graph is still fetching, so the user sees movement during the exact hang in the screenshot. No imports, no fetch, nothing to fail.

- [ ] **Step 4: Run checks to verify it passes**

Run: `rg -n "boot-slow-hint" /Users/yaar/Playground/saniwalens/src/web/assets/index.html`
Expected: PASS with matches.

Run: `cargo fmt --check --manifest-path /Users/yaar/Playground/saniwalens/Cargo.toml`
Expected: PASS (HTML edit does not touch Rust, proves no collateral).

- [ ] **Step 5: Commit**

```bash
git add src/web/assets/index.html
git commit -m "feat(web): show pre-JS boot progress with slow-load hint"
```

---

### Task 2: bootPhase plumbing in app.js plus banner text in views.js

**Files:**
- Modify: `src/web/assets/app.js` (state field, 3 setters, clear on ready)
- Modify: `src/web/assets/views.js` (loading banner prefers phase text)
- Test: `e2e/tests/01-smoke.spec.ts` (extended in Task 4)

- [ ] **Step 1: Write the failing check**

Run: `rg -n "bootPhase" /Users/yaar/Playground/saniwalens/src/web/assets/app.js /Users/yaar/Playground/saniwalens/src/web/assets/views.js || echo MISSING`
Expected: `MISSING` (proves the field does not exist yet).

- [ ] **Step 2: Run to verify it fails**

Run: `rg -n "boot\.connecting" /Users/yaar/Playground/saniwalens/src/web/assets/app.js || echo MISSING`
Expected: `MISSING`.

- [ ] **Step 3: Write minimal implementation**

In `src/web/assets/app.js`, add one field to the `state` object literal next to `loading`:

```js
loading: false,
bootPhase: null,
```

In `boot()`, set phases around the two awaits:

```js
async function boot() {
  const code = extractAndScrubExchangeCode();
  if (code) {
    state.bootPhase = "exchange";
    rerender();
    try {
      await exchangeCode(code);
      state.bootPhase = "views";
      rerender();
      await initializeSession();
      state.bootPhase = null;
      return;
    } catch (err) {
      state.bootPhase = null;
      state.authError =
        err instanceof ApiError && err.status === 401
          ? t(state.lang, "auth.rejected")
          : err.message;
    }
  }
  rerender();
}
```

Note: `initializeSession` and `loadAllViews` already set `state.loading = true` and call `rerender()`; do not add more setters there. The banner covers the rest.

In `src/web/assets/views.js`, change the loading banner block in `renderDashboard` to prefer the phase:

```js
if (loading || state.bootPhase) {
  const bar = el("div", "banner banner-info");
  bar.setAttribute("role", "status");
  const key =
    state.bootPhase === "exchange"
      ? "boot.exchanging"
      : state.bootPhase === "views"
        ? "boot.views"
        : state.bootPhase === "finishing"
          ? "boot.finishing"
          : "boot.connecting";
  bar.textContent = t(lang, key);
  main.append(bar);
}
```

Keep the old `controls.loading` key untouched for mid-session reloads where `bootPhase` is null: guard with a fallback so existing behavior is preserved when `bootPhase` is null but `loading` is true:

```js
bar.textContent = state.bootPhase ? t(lang, key) : t(lang, "controls.loading");
```

Use the fallback form, not the bare form.

- [ ] **Step 4: Run checks to verify it passes**

Run: `rg -n "bootPhase" /Users/yaar/Playground/saniwalens/src/web/assets/app.js /Users/yaar/Playground/saniwalens/src/web/assets/views.js`
Expected: PASS with matches in both files.

Run: `npm --prefix /Users/yaar/Playground/saniwalens/e2e exec -- tsc --noEmit -p /Users/yaar/Playground/saniwalens/e2e/tsconfig.json`
Expected: PASS (no TS in assets, proves e2e unaffected).

- [ ] **Step 5: Commit**

```bash
git add src/web/assets/app.js src/web/assets/views.js
git commit -m "feat(web): phase-aware loading banner during boot"
```

---

### Task 3: i18n boot keys (EN + JA)

**Files:**
- Modify: `src/web/assets/i18n.js` (both dictionaries)
- Test: `tests/web_i18n*.rs` if present, else `cargo test web`

- [ ] **Step 1: Write the failing check**

Run: `rg -n "boot\.connecting" /Users/yaar/Playground/saniwalens/src/web/assets/i18n.js || echo MISSING`
Expected: `MISSING`.

- [ ] **Step 2: Run to verify the key shape**

Run: `rg -n "controls\.loading" /Users/yaar/Playground/saniwalens/src/web/assets/i18n.js`
Expected: PASS with `en` and `ja` entries (proves where to add keys).

- [ ] **Step 3: Write minimal implementation**

Add to the `en` dictionary next to `"controls.loading"`:

```js
"boot.connecting": "Connecting...",
"boot.exchanging": "Exchanging launch code...",
"boot.views": "Loading views...",
"boot.finishing": "Finishing up...",
"boot.slow_hint": "Still loading after a while?",
"boot.reload": "Reload this tab",
```

Add to the `ja` dictionary next to its `"controls.loading"`:

```js
"boot.connecting": "接続中...",
"boot.exchanging": "起動符号を交換中...",
"boot.views": "画面を読込中...",
"boot.finishing": "仕上げ中...",
"boot.slow_hint": "長く止まっていますか?",
"boot.reload": "この表題を再読込",
```

Exact `t()` fallback: the existing `t(lang, key)` returns the key itself when missing, so a missing key renders as `boot.views` text. Adding both dictionaries avoids that.

- [ ] **Step 4: Run checks to verify it passes**

Run: `rg -n "boot\.exchanging" /Users/yaar/Playground/saniwalens/src/web/assets/i18n.js`
Expected: PASS with 2 matches (en + ja).

Run: `cargo test --locked --manifest-path /Users/yaar/Playground/saniwalens/Cargo.toml web_i18n`
Expected: PASS if the target exists; if no such test, run `cargo test --locked --manifest-path /Users/yaar/Playground/saniwalens/Cargo.toml --lib` and expect PASS.

- [ ] **Step 5: Commit**

```bash
git add src/web/assets/i18n.js
git commit -m "feat(web): add boot progress strings in EN and JA"
```

---

### Task 4: e2e smoke assertion plus full verification

**Files:**
- Modify: `e2e/tests/01-smoke.spec.ts` (one assertion, no screenshots)
- Test: `e2e/tests/01-smoke.spec.ts`

- [ ] **Step 1: Write the failing assertion**

Append to the smoke test after the overview assertion:

```ts
await expect(page.locator("#nav-tab-overview")).toBeVisible();
```

Add directly after it:

```ts
const bootLeftovers = page.locator(".boot-loading");
await expect(bootLeftovers).toHaveCount(0);
```

Run: `npm --prefix /Users/yaar/Playground/saniwalens/e2e run e2e-smoke`
Expected: FAIL before Tasks 1-3 land (boot frame may linger) or PASS trivially; either way the assertion locks that boot clears.

- [ ] **Step 2: Run smoke to verify current behavior**

Run: `npm --prefix /Users/yaar/Playground/saniwalens/e2e exec -- tsc --noEmit -p /Users/yaar/Playground/saniwalens/e2e/tsconfig.json`
Expected: PASS.

- [ ] **Step 3: Keep the implementation as-is (assertion only)**

No app change in this task. The assertion is the whole change. If it fails because `.boot-loading` persists after dashboard render, fix `renderDashboard` to always `replaceChildren` (it already does) rather than weakening the assertion.

- [ ] **Step 4: Run full verification**

Run: `cargo build --bin saniwalens --manifest-path /Users/yaar/Playground/saniwalens/Cargo.toml`
Expected: PASS.

Run: `npm --prefix /Users/yaar/Playground/saniwalens/e2e run e2e`
Expected: PASS `5 passed`.

Run: `cargo test --locked --manifest-path /Users/yaar/Playground/saniwalens/Cargo.toml`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add e2e/tests/01-smoke.spec.ts
git commit -m "test(e2e): assert boot frame clears on dashboard"
```

---

## Self-review

**1. Spec coverage:** Section 3 (4 phases with counts) is Task 1 (pre-JS rotation) + Task 2 (`bootPhase` in `app.js`/`views.js`) + Task 3 (`boot.*` EN/JA). Section 4 (4 setters, no `rerender` path change, bundle stays parallel) is Task 2 exactly. Section 5 (no per-phase timeout, reload hint only, auth gate untouched) is Task 1 (15s hint + reload link) with no new gate. Section 6 (smoke assertion only, no screenshots, `cargo test` for strings) is Task 4. Exclusions (no auto-retry, no error redesign, no skeleton, no startup speedup) are honored — no such code appears. Acceptance (phases cycle, stuck phase visible with reload hint, both languages, existing suites green) maps to Tasks 1-4 checks.

**2. Placeholder scan:** No `TBD`/`TODO`/`appropriate`/`edge cases`/`similar to Task N` in task steps. Every code step shows complete content. Every run step shows the exact command and expected output. Key names (`boot.connecting`, `data-boot-phase`, `boot-slow-hint`) match across tasks.

**3. Type consistency:** `state.bootPhase` values (`exchange`, `views`, `finishing`, `null`) match the banner key mapping in `views.js`. i18n keys in Task 3 match the `t(lang, key)` calls in Task 2. Selectors (`#nav-tab-overview`, `.boot-loading`) match existing assets and the current smoke spec.
