---
name: doctor
description: One-screen health check of the user's Claude Code usage via cclens — where tokens go, always-on context cost, recurring tool failures, unused config. Use when the user asks how their Claude Code setup is doing, where time or tokens are being spent or wasted, or for a cclens doctor / health check.
---

# cclens doctor — usage health check

Run cclens over the user's Claude Code transcripts and config, then present the
one-screen health check. Everything runs locally and read-only over
`~/.claude`; nothing is sent anywhere.

## 1. Resolve the binary

- **Binary**: use `cclens` if `command -v cclens` finds it. Otherwise run every
  command below through Nix instead: `nix run github:lambdalisue/cclens -- <subcommand …>`.
  If neither `cclens` nor `nix` is available, stop and tell the user how to
  install it (`nix profile install github:lambdalisue/cclens`, or
  `cargo install --git https://github.com/lambdalisue/cclens`).

Omit `--db` everywhere: the store defaults to a per-user path
(`${XDG_STATE_HOME:-~/.local/state}/cclens/cclens.db`), so nothing is dropped
into the current project.

## 2. Report

```sh
cclens doctor
```

`doctor` refreshes the store automatically (incremental; fast when current)
and prints a freshness line on stderr. If the user asked about one layer, add
`--scope global` or `--scope project:<slug>`; if they asked about a period or what
is left since a change, add `--since <date|14d>` (and `--until`). (`doctor` has a `--format json` for machine use, but present the default text form.)

## 3. Present

Relay the report's findings in the conversation language, keeping its structure
— it is split into a global section (fix in `~/.claude`) and per-project
sections (fix in each project's own config) precisely because those are
different tasks; do not merge them back together. Preserve the caveats it
prints (estimated tokens, evaluation windows); they exist so numbers are not
over-trusted. Do not pad it with generic advice.

Close by naming the follow-ups: `/cclens:optimize` to investigate and fix the
findings, `/cclens:query` for any specific slice the report does not show.
