// Unit tests for the first-paint measurement helper (PBI 07): the pure
// clock-difference function and the junit annotation it feeds. Imports the
// real TypeScript helper directly — it holds zero runtime imports, so Node's
// built-in type stripping loads it and there is exactly one source of truth
// (no .mjs mirror to drift). web-check passes --experimental-strip-types so
// Node 22.6+ runs this the same way Node 23.6+ does by default.
import test from "node:test";
import assert from "node:assert/strict";

import {
  NAVIGATION_START_AT,
  attachFirstPaint,
  firstPaintMs,
} from "../helpers/first-paint.ts";

const sample = (at, text = "advisor running — 3s") => ({ at, text });

test("NAVIGATION_START_AT pins the origin to the post-reload document's navigation start", () => {
  // performance.now() is relative to navigation start, so the origin of the
  // document the sampler lives in is 0 by definition.
  assert.equal(NAVIGATION_START_AT, 0);
});

test("firstPaintMs returns null for an empty sample list", () => {
  assert.equal(firstPaintMs([], NAVIGATION_START_AT), null);
});

test("firstPaintMs returns the raw difference when the first sample precedes the origin", () => {
  // Unreachable in production (samples and origin share one monotonic page
  // clock), pinned so a future clamp is a deliberate decision, not an
  // accident that silently corrupts the record.
  assert.equal(firstPaintMs([sample(100)], 250), -150);
});

test("firstPaintMs measures from the origin to the first sample", () => {
  assert.equal(firstPaintMs([sample(1234), sample(2234)], NAVIGATION_START_AT), 1234);
});

test("firstPaintMs skips a leading empty-text sample: an empty mount is not the display's paint", () => {
  // .workflow-progress mounts before its first stream frame fills it
  // (formatProgressDigest returns "" until then), so the first observed
  // text can be "" — the running display only paints once content lands.
  assert.equal(firstPaintMs([sample(48, ""), sample(200)], NAVIGATION_START_AT), 200);
});

test("firstPaintMs returns null when every sample is empty text", () => {
  assert.equal(firstPaintMs([sample(48, "")], NAVIGATION_START_AT), null);
});

test("attachFirstPaint records the rounded duration as a first-paint-ms annotation", () => {
  const annotations = [];
  attachFirstPaint({ annotations }, [sample(1234.6)], { paintedBeforeInstall: false });
  assert.deepEqual(annotations, [{ type: "first-paint-ms", description: "1235" }]);
});

test("attachFirstPaint records n/a when the sampler caught nothing", () => {
  const annotations = [];
  attachFirstPaint({ annotations }, [], { paintedBeforeInstall: false });
  assert.deepEqual(annotations, [{ type: "first-paint-ms", description: "n/a (no samples)" }]);
});

test("attachFirstPaint marks an upper bound when the digest was painted before install", () => {
  const annotations = [];
  attachFirstPaint({ annotations }, [sample(1500)], { paintedBeforeInstall: true });
  assert.equal(annotations.length, 2);
  assert.equal(annotations[0].type, "first-paint-ms");
  assert.equal(annotations[1].type, "first-paint-upper-bound");
});

test("attachFirstPaint stays silent about the upper bound when the node existed empty", () => {
  // A node that exists but holds no text has not painted the display yet;
  // the sampler catches its first paint normally.
  const annotations = [];
  attachFirstPaint({ annotations }, [sample(900)], { paintedBeforeInstall: false });
  assert.deepEqual(annotations, [{ type: "first-paint-ms", description: "900" }]);
});
