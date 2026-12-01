import test from "node:test";
import assert from "node:assert/strict";

import { keyDiff } from "./keydiff.mjs";

test("identical dictionaries produce an empty diff", () => {
  const en = { "app.title": "saniwalens", "app.submit": "Authorize tab" };
  const ja = { "app.title": "saniwalens", "app.submit": "タブを認証" };
  assert.deepEqual(keyDiff(en, ja), { onlyInEn: [], onlyInJa: [] });
});

test("a key only in en is reported by name in onlyInEn", () => {
  const en = { "app.title": "saniwalens", "badge.frozen": "FROZEN" };
  const ja = { "app.title": "saniwalens" };
  const diff = keyDiff(en, ja);
  assert.deepEqual(diff.onlyInEn, ["badge.frozen"]);
  assert.deepEqual(diff.onlyInJa, []);
});

test("a key only in ja is reported by name in onlyInJa", () => {
  const en = { "app.title": "saniwalens" };
  const ja = { "app.title": "saniwalens", "badge.live": "LIVE" };
  const diff = keyDiff(en, ja);
  assert.deepEqual(diff.onlyInEn, []);
  assert.deepEqual(diff.onlyInJa, ["badge.live"]);
});

test("nested dictionaries compare by dotted key path", () => {
  const en = {
    glossary: { wedge: { term: "Wedge" }, unused: { term: "Unused" } },
  };
  const ja = {
    glossary: { wedge: { term: "ウェッジ" }, stale: { term: "古い" } },
  };
  const diff = keyDiff(en, ja);
  assert.deepEqual(diff.onlyInEn, ["glossary.unused.term"]);
  assert.deepEqual(diff.onlyInJa, ["glossary.stale.term"]);
});
