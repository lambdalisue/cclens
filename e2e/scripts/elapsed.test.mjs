// Unit tests for the health banner's elapsed display (PBI 2026-12-01-04):
// the pure seconds-to-words formatter the dashboard feeds
// `Date.now() - recorded_at_ms` into. Imports the real asset directly —
// i18n.js is pure ESM with no DOM or sibling imports, so Node loads it and
// there is exactly one source of truth (same pattern as i18n-parity.test.mjs).
import test from "node:test";
import assert from "node:assert/strict";

const i18nUrl = new URL("../../src/web/assets/i18n.js", import.meta.url);
const { formatElapsed } = await import(i18nUrl);

test("under two seconds reads as just now, absorbing the ~1s clock skew", () => {
  // The server stamps with its clock, the browser subtracts with its own; a
  // difference of about a second in either direction is not information.
  assert.equal(formatElapsed("en", 0), "just now");
  assert.equal(formatElapsed("en", 1_000), "just now");
  assert.equal(formatElapsed("en", -1_500), "just now");
  assert.equal(formatElapsed("ja", 500), "たった今");
});

test("seconds render as Xs ago / X 秒前", () => {
  assert.equal(formatElapsed("en", 2_000), "2s ago");
  assert.equal(formatElapsed("en", 59_999), "59s ago");
  assert.equal(formatElapsed("ja", 45_000), "45 秒前");
});

test("minutes render as Xm ago / X 分前", () => {
  assert.equal(formatElapsed("en", 60_000), "1m ago");
  assert.equal(formatElapsed("en", 119_999), "1m ago");
  assert.equal(formatElapsed("en", 120_000), "2m ago");
  assert.equal(formatElapsed("ja", 120_000), "2 分前");
  assert.equal(formatElapsed("ja", 9 * 60_000 + 59_999), "9 分前");
});

test("ten minutes and beyond hit the ceiling: 10m+ ago / 10 分以上前", () => {
  // The banner only needs to separate fresh from old; an exact age past ten
  // minutes would imply a precision the page cannot act on.
  assert.equal(formatElapsed("en", 10 * 60_000), "10m+ ago");
  assert.equal(formatElapsed("en", 11 * 60_000), "10m+ ago");
  assert.equal(formatElapsed("en", 3 * 60 * 60_000), "10m+ ago");
  assert.equal(formatElapsed("ja", 10 * 60_000), "10 分以上前");
  assert.equal(formatElapsed("ja", 3 * 60 * 60_000), "10 分以上前");
});

test("an unknown language falls back to en", () => {
  assert.equal(formatElapsed("fr", 120_000), "2m ago");
});

test("non-finite input is total and degrades to the least alarming bucket", () => {
  // Callers only feed a finite difference (views.js guards recorded_at_ms),
  // so this pins totality as a deliberate decision, not an accident that
  // paints "10m+ ago" for garbage.
  assert.equal(formatElapsed("en", Number.NaN), "just now");
  assert.equal(formatElapsed("ja", Number.NaN), "たった今");
});
