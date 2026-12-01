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

## JUnit results and the flaky ledger

Every run (local or CI) writes `e2e/test-results/junit.xml` (gitignored) via
the junit reporter with `includeRetries: true`, so retries stay
distinguishable: a test that passed after retry gets a `<flakyFailure>` child
and no `<failure>` element; a test that failed every attempt gets
`<rerunFailure>` children plus `<failure>`. Without `includeRetries` 1.65.1
collapses retries into an unmarked testcase, making flaky runs invisible. The
file holds test names, durations and failure messages only — never session
tokens, exchange codes or real user data.

The reload-family progress tests (07/11) additionally record their reload →
first-digest-paint wait inline, as a `first-paint-ms` property on the
testcase (annotations, not attachments: 1.65.1 writes body attachments only
to gitignored sidecar files, while annotations become junit properties).
The value is a record only — the 15-second expect stays the pass condition;
`first-paint-upper-bound` appears alongside when the digest painted before
the sampler could install.

### Aggregate in one command

```sh
just e2e-summary
# or: npm --prefix e2e run junit-summary [extra junit.xml ...]
```

Prints per-test `runs / retries / p50(ms) / p95(ms) / status` (status: `pass`,
`flaky` = passed after retry, `fail`), failing and flaky tests first. Pass
several files (e2e-relative or absolute paths) to aggregate across runs — the
two-weeks view. A run cancelled by workflow concurrency never flushes
junit.xml; such files are listed as excluded and the command continues.

### Recording the flaky ledger (maintainer)

The ledger is `.superpowers/sdd/progress.md` (gitignored). After each e2e run
worth recording (the standing harness, or any full-suite run):

1. Run `just e2e-summary`; to include a CI run, download its `junit-results`
   artifact and pass its `junit.xml` path as an extra argument.
2. Paste the summary block under the current period's PBI section, with the
   date and the machine it ran on — `workers: 1` makes the spread
   environment-bound, so p50/p95 are only comparable within the same
   environment.
3. Name every `flaky`/`fail` row explicitly with its retry count. A test that
   went green only via retry is exactly the signal this ledger exists for.
4. Never commit `junit.xml` itself (gitignored under `e2e/test-results/`);
   the ledger copy is the record.

The committed `scripts/fixtures/junit-*.xml` are real 1.65.1 output kept as
the shape contract behind `junit-shape.test.mjs`. If a Playwright upgrade
turns that test red, re-capture both fixtures from real targeted runs before
trusting new numbers — each fixture header comment describes the throwaway
probe run it was captured from.

## JS gate (web-check)

`just web-check` (or `npm --prefix e2e run web-check` directly) is the
zero-dependency gate for the buildless assets in `src/web/assets/` — no
browser, no `npm install`, seconds to run:

1. Syntax-checks every `src/web/assets/*.js` (12 today) through
   `node --input-type=module --check` on stdin.
2. Runs the `node:test` files in `e2e/scripts/`: `keydiff.test.mjs` (pure
   `keyDiff(en, ja)` unit tests), `i18n-parity.test.mjs`, which imports the
   real `src/web/assets/i18n.js` and asserts en/ja parity **by key name, not
   count**, the junit aggregation tests from PBI 06 (`junitagg.test.mjs`
   for the pure core, `junit-shape.test.mjs` for the pinned real-output
   fixtures — fixture-based, so safe before `npm ci`), and
   `first-paint.test.mjs` from PBI 07 (pure first-paint measurement unit
   tests, importing the TypeScript helper `helpers/first-paint.ts` directly
   through Node's built-in type stripping — the spawn passes
   `--experimental-strip-types`, default-on since Node 23.6, so Node 22.6+
   runs the same way; dependency-free, safe before `npm ci`).

Only `i18n.js` is imported; every other asset is syntax-checked only, because
they touch the DOM or run side effects and cannot load under plain Node. No
`package.json` may ever be added under `src/web/assets` — the assets are
embedded with `include_str!` and stay buildless.

**Scope decision (GLOSSARY):** beyond the `DICTIONARIES` en/ja key sets, the
gate also verifies every `GLOSSARY` entry carries non-empty `term` and `body`
in both `en` and `ja`. It catches the same "ja 片落ち" failure class at zero
extra cost (the file is already imported). Plain structural check, reported by
`entry.field.lang` name.

### Self-test: prove the gate goes red (manual, temporary edits)

Never commit the broken fixture; revert with git afterwards.

1. Syntax red — break one asset, run the gate, see the file named:

   ```sh
   printf '\nexport const broken = {{{;\n' >> src/web/assets/boot.js
   just web-check   # fails: "syntax check failed: boot.js"
   git checkout -- src/web/assets/boot.js
   ```

2. Key 片落ち red — add a key to the `en` dictionary only, run the gate, see
   the key named:

   ```sh
   # insert `"gate.selftest.en_only": "red",` right after `"app.title"` in
   # DICTIONARIES.en of src/web/assets/i18n.js
   just web-check   # fails: "i18n key parity broken — only in en: [gate.selftest.en_only]"
   git checkout -- src/web/assets/i18n.js
   ```

## Notes

- Chromium only. Retries: 1. Screenshots/video/traces: failures only.
- Each spec spawns `saniwalens web --no-open --port 0` with an isolated temp home (synthetic empty state). `childEnv` in `helpers/seed.ts` pins every root the binary resolves (`HOME`, `USERPROFILE`, `CLAUDE_CONFIG_DIR`, `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`) inside that home, so a developer shell that exports them never points a spec at real transcripts or config. Spawn every saniwalens child with `childEnv(home)`, never `{ ...process.env }`.
- Session tokens and exchange codes never land in test attachments or logs.
- `e2e/` is excluded from `cargo publish` via `Cargo.toml` `exclude` and is not referenced by `flake.nix` `proseSources`, so `nix build` and `cargo build` never need Node.

## CI

Separate workflow `.github/workflows/e2e.yml` (Chromium only, `ubuntu-latest`). The `web-check` JS gate runs there as the first step after Node setup — before the cargo build, `npm ci`, and browser install — so a broken asset or i18n key mismatch fails in seconds; it needs no `npm ci` because it uses the Node standard library only. It is not in `ci.yml`, which is deliberately Nix/Rust-only. Artifacts: `junit-results` (always, success included — the flaky-ledger input) and, on failure only, `playwright-report` with `e2e/playwright-report` and `e2e/test-results` (trace/video/screenshots). Never gates `cargo test` or `cargo deny`; Node 22 and browser install happen only in this job.
