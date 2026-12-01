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
- Each spec spawns `saniwalens web --no-open --port 0` with an isolated temp home (synthetic empty state). `childEnv` in `helpers/seed.ts` pins every root the binary resolves (`HOME`, `USERPROFILE`, `CLAUDE_CONFIG_DIR`, `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`) inside that home, so a developer shell that exports them never points a spec at real transcripts or config. Spawn every saniwalens child with `childEnv(home)`, never `{ ...process.env }`.
- Session tokens and exchange codes never land in test attachments or logs.
- `e2e/` is excluded from `cargo publish` via `Cargo.toml` `exclude` and is not referenced by `flake.nix` `proseSources`, so `nix build` and `cargo build` never need Node.

## CI

Separate workflow `.github/workflows/e2e.yml` (Chromium only, `ubuntu-latest`). Failure artifacts: `e2e/playwright-report`, `e2e/test-results`. Never gates `cargo test` or `cargo deny`; Node 22 and browser install happen only in this job.
