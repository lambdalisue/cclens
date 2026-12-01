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

## JS gate (web-check)

`just web-check` (or `npm --prefix e2e run web-check` directly) is the
zero-dependency gate for the buildless assets in `src/web/assets/` — no
browser, no `npm install`, seconds to run:

1. Syntax-checks every `src/web/assets/*.js` (12 today) through
   `node --input-type=module --check` on stdin.
2. Runs the `node:test` files in `e2e/scripts/`: `keydiff.test.mjs` (pure
   `keyDiff(en, ja)` unit tests) and `i18n-parity.test.mjs`, which imports the
   real `src/web/assets/i18n.js` and asserts en/ja parity **by key name, not
   count**.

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

Separate workflow `.github/workflows/e2e.yml` (Chromium only, `ubuntu-latest`). The `web-check` JS gate runs there as the first step after Node setup — before the cargo build, `npm ci`, and browser install — so a broken asset or i18n key mismatch fails in seconds; it needs no `npm ci` because it uses the Node standard library only. It is not in `ci.yml`, which is deliberately Nix/Rust-only. Failure artifacts: `e2e/playwright-report`, `e2e/test-results`. Never gates `cargo test` or `cargo deny`; Node 22 and browser install happen only in this job.
