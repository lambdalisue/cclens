---
paths:
  - "src/web/assets/**"
  - "src/web/assets.rs"
---

# Embedded JS Assets Are Build Inputs — Run cargo test After Every Change

The JS under `src/web/assets/` is not inert data: `src/web/assets.rs` embeds it with
`include_str!`, and Rust-side tests assert on the embedded bytes — the i18n
dead-key gate (`dynamic_i18n_keys_resolve_and_no_dictionary_key_is_dead`) and
the template family coverage checks read the assets' current content at Rust
compile/test time.

## Rules

- Any commit that touches `src/web/assets/**` — including comment-only edits
  and i18n key additions — runs the full `cargo test`, not just
  `npm run web-check`.
- `web-check` plus targeted E2E are necessary but not sufficient: they see the
  assets through Node and the browser. The Rust gate sees what the binary
  embeds. A new i18n key passes web-check's parity gate and still trips the
  Rust dead-key gate (real case: `next.select_changes` landed on 2026-12-01
  with web-check green and broke the Rust gate; repaired in `f65d21e`).
- The e2e suite alone also cannot save you: it only runs if someone runs it,
  and a key-gate failure is invisible to a browser anyway.

## Why

The binary consumes the assets through `include_str!`, so any Rust test that
reads embedded assets is a *second* consumer of every JS edit. Gates that do
not rebuild the binary cannot see what that consumer sees. Running
`cargo test` after asset edits is what closes the gap between "the JS is
consistent" and "the embedded view of the JS is consistent".
