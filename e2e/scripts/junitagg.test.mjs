import test from "node:test";
import assert from "node:assert/strict";

import {
  parseJUnitXml,
  extractCases,
  percentile,
  summarizeReports,
} from "./junitagg.mjs";

// Hand-written XML in the exact shape Playwright's junit reporter emits
// (double-quoted attributes, CDATA-wrapped text, <flakyFailure>/<rerunFailure>
// retry children when includeRetries is on). junit-shape.test.mjs pins this
// shape against real 1.65.1 output committed as fixtures.
const ONE_PASS = `<testsuites tests="1" failures="0" skipped="0" errors="0" time="1.5">
  <testsuite name="01-smoke.spec.ts" timestamp="2026-12-01T00:00:00.000Z" hostname="chromium" tests="1" failures="0" skipped="0" time="1.5" errors="0">
    <testcase name="launch, exchange, overview, EN/JA toggle" classname="01-smoke.spec.ts" time="1.5"></testcase>
  </testsuite>
</testsuites>`;

const ONE_FLAKY = `<testsuites tests="1" failures="0" skipped="0" errors="0" time="0.2">
  <testsuite name="99-probe.spec.ts" timestamp="2026-12-01T00:00:00.000Z" hostname="chromium" tests="1" failures="0" skipped="0" time="0.2" errors="0">
    <testcase name="probe: passes on retry" classname="99-probe.spec.ts" time="0.2">
      <flakyFailure message="intentional probe failure" type="expect.toBe" time="0.8">
        <stackTrace><![CDATA[Error: intentional probe failure]]></stackTrace>
      </flakyFailure>
    </testcase>
  </testsuite>
</testsuites>`;

const FLAKY_AND_FAIL = `<testsuites tests="3" failures="1" skipped="0" errors="0" time="3.0">
  <testsuite name="99-probe.spec.ts" timestamp="2026-12-01T00:00:00.000Z" hostname="chromium" tests="3" failures="1" skipped="0" time="3.0" errors="0">
    <testcase name="probe: passes on retry" classname="99-probe.spec.ts" time="0.2">
      <flakyFailure message="intentional probe failure" type="expect.toBe" time="0.8">
        <stackTrace><![CDATA[Error: intentional probe failure]]></stackTrace>
      </flakyFailure>
    </testcase>
    <testcase name="probe: always green" classname="99-probe.spec.ts" time="0.1"></testcase>
    <testcase name="probe: always fails" classname="99-probe.spec.ts" time="0.9">
      <rerunFailure message="intentional probe failure" type="expect.toBe" time="0.9">
        <stackTrace><![CDATA[Error: intentional probe failure]]></stackTrace>
      </rerunFailure>
      <failure message="99-probe.spec.ts:20:11 probe: always fails" type="FAILURE"><![CDATA[failure text]]></failure>
    </testcase>
  </testsuite>
</testsuites>`;

const ONE_SKIPPED = `<testsuites tests="1" failures="0" skipped="1" errors="0" time="0">
  <testsuite name="skipped.spec.ts" timestamp="2026-12-01T00:00:00.000Z" hostname="chromium" tests="1" failures="0" skipped="1" time="0" errors="0">
    <testcase name="skipped case" classname="skipped.spec.ts">
      <skipped></skipped>
    </testcase>
  </testsuite>
</testsuites>`;

test("extractCases reads testcases with numeric time from a playwright-shaped document", () => {
  const cases = extractCases(parseJUnitXml(ONE_PASS));
  assert.equal(cases.length, 1);
  assert.equal(cases[0].name, "launch, exchange, overview, EN/JA toggle");
  assert.equal(cases[0].classname, "01-smoke.spec.ts");
  assert.equal(cases[0].time, 1.5);
  assert.equal(cases[0].skipped, false);
  assert.deepEqual(cases[0].retries, []);
  assert.equal(cases[0].failure, null);
});

test("a flakyFailure child marks a passed-after-retry test (includeRetries shape)", () => {
  const flaky = extractCases(parseJUnitXml(ONE_FLAKY))[0];
  assert.equal(flaky.retries.length, 1);
  assert.equal(flaky.retries[0].kind, "flaky");
  assert.equal(flaky.retries[0].type, "expect.toBe");
  assert.equal(flaky.retries[0].time, 0.8);
  assert.equal(flaky.failure, null);
});

test("rerunFailure children plus a failure element mark a failed-after-retries test", () => {
  const cases = extractCases(parseJUnitXml(FLAKY_AND_FAIL));
  const failed = cases.find((c) => c.name === "probe: always fails");
  assert.equal(failed.retries.length, 1);
  assert.equal(failed.retries[0].kind, "rerun");
  assert.ok(failed.failure);
  assert.match(failed.failure.message, /always fails/);
});

test("a skipped testcase has no duration", () => {
  const skipped = extractCases(parseJUnitXml(ONE_SKIPPED))[0];
  assert.equal(skipped.skipped, true);
  assert.equal(skipped.time, 0);
});

test("attribute values are entity-decoded", () => {
  const xml = `<testsuites><testsuite name="s" tests="1" failures="0" skipped="0" time="0" errors="0"><testcase name="a &quot;b&quot; &amp; c" classname="s" time="1"></testcase></testsuite></testsuites>`;
  const c = extractCases(parseJUnitXml(xml))[0];
  assert.equal(c.name, 'a "b" & c');
});

test("CDATA text (with newlines and escaped ]]> delimiters) does not break parsing", () => {
  const xml = `<testsuites><testsuite name="s" tests="1" failures="0" skipped="0" time="0" errors="0"><testcase name="t" classname="s" time="1"><system-out><![CDATA[line1
line2 with ]]&gt; escape]]></system-out></testcase></testsuite></testsuites>`;
  const c = extractCases(parseJUnitXml(xml))[0];
  assert.equal(c.name, "t");
  assert.equal(c.time, 1);
});

test("malformed XML is rejected, not silently mis-parsed", () => {
  assert.throws(() => parseJUnitXml("<testsuites><testsuite>"));
  assert.throws(() => parseJUnitXml("<a></b>"));
});

// Playwright's junit reporter wraps failure character data in CDATA and
// escapes only "]]>" inside it — attribute values are escaped, but the
// character data itself holds raw "<" and "&" (shape as emitted for the
// <failure> element in scripts/fixtures/junit-retry.xml).
const RAW_MARKUP_FAIL = `<testsuites id="" name="" tests="1" failures="1" skipped="0" errors="0" time="0.2">
<testsuite name="99-probe.spec.ts" timestamp="2026-12-01T00:00:00.000Z" hostname="chromium" tests="1" failures="1" skipped="0" time="0.2" errors="0">
<testcase name="probe: raw markup in failure text" classname="99-probe.spec.ts" time="0.2">
<failure message="expect.toContain probe (synthetic, throwaway spec)" type="expect.toContain">
<![CDATA[Error: expect(received).toContain(expected) // indexOf

Expected substring: "<div>"
Received string: "rendered <div> && <span>hi</span> section"

    at e2e/tests/99-probe.spec.ts:9:21]]></failure>
</testcase>
</testsuite>
</testsuites>`;

test("failure CDATA holding raw <div> and & is parsed as character data, not markup", () => {
  const doc = parseJUnitXml(RAW_MARKUP_FAIL);
  const c = extractCases(doc)[0];
  assert.equal(c.name, "probe: raw markup in failure text");
  assert.equal(c.failure.type, "expect.toContain");
  // Character data stays raw: CDATA is not entity-decoded.
  const failureEl = doc.children[0].children[0].children[0].children[0];
  assert.equal(failureEl.name, "failure");
  assert.match(failureEl.text, /Expected substring: "<div>"/);
  assert.match(failureEl.text, /&& <span>hi<\/span>/);
});

test("percentile interpolates linearly between closest ranks", () => {
  assert.equal(percentile([1, 2, 3], 50), 2);
  assert.equal(percentile([10, 20, 30, 40], 50), 25);
  const p95 = percentile([10, 20, 30, 40, 50, 60, 70, 80, 90, 100], 95);
  assert.ok(Math.abs(p95 - 95.5) < 1e-9, `p95 of 10..100 should be 95.5, got ${p95}`);
  assert.equal(percentile([7], 95), 7);
  assert.throws(() => percentile([], 50));
  assert.throws(() => percentile([1, 2], 150));
});

test("summarizeReports merges runs of the same test and computes p50/p95 over all attempts", () => {
  const onePassRun = `<testsuites tests="1" failures="0" skipped="0" errors="0" time="0.3">
  <testsuite name="99-probe.spec.ts" timestamp="2026-12-01T01:00:00.000Z" hostname="chromium" tests="1" failures="0" skipped="0" time="0.3" errors="0">
    <testcase name="probe: passes on retry" classname="99-probe.spec.ts" time="0.3"></testcase>
  </testsuite>
</testsuites>`;
  const s = summarizeReports([parseJUnitXml(ONE_FLAKY), parseJUnitXml(onePassRun)]);
  assert.equal(s.files, 2);
  assert.equal(s.tests, 1);
  assert.equal(s.attempts, 3);
  assert.equal(s.retried, 1);
  assert.equal(s.flaky, 1);
  assert.equal(s.failed, 0);
  const row = s.byTest[0];
  assert.equal(row.runs, 2);
  assert.equal(row.retries, 1);
  assert.equal(row.attempts, 3);
  assert.deepEqual(row.durations, [0.2, 0.8, 0.3]);
  assert.ok(Math.abs(row.p50 - 0.3) < 1e-9, `p50 should be 0.3, got ${row.p50}`);
  assert.equal(row.status, "flaky");
});

test("summarizeReports sorts failing tests first, then flaky, then passing", () => {
  const s = summarizeReports([parseJUnitXml(FLAKY_AND_FAIL), parseJUnitXml(ONE_PASS)]);
  assert.equal(s.files, 2);
  assert.equal(s.tests, 4);
  assert.equal(s.retried, 2);
  assert.equal(s.flaky, 1);
  assert.equal(s.failed, 1);
  assert.deepEqual(
    s.byTest.map((t) => t.status),
    ["fail", "flaky", "pass", "pass"],
  );
});

test("skipped tests contribute runs but no attempts or durations", () => {
  const s = summarizeReports([parseJUnitXml(ONE_SKIPPED)]);
  const row = s.byTest[0];
  assert.equal(row.runs, 1);
  assert.equal(row.attempts, 0);
  assert.deepEqual(row.durations, []);
  assert.throws(() => percentile(row.durations, 50));
});
