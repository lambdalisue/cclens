import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import { parseJUnitXml, extractCases, summarizeReports } from "./junitagg.mjs";

// Shape tests pin the junit XML contract against REAL Playwright 1.65.1
// output, committed as fixtures. The fixtures come from actual targeted runs
// of this repo's e2e specs (synthetic data only — test names and durations;
// the retry fixture's failure messages are the probe's own static text).
// If a Playwright upgrade changes the junit shape, these tests go red and the
// parser must be re-checked before the ledger numbers are trusted again.
const fixtureDir = fileURLToPath(new URL("./fixtures/", import.meta.url));
const readFixture = (name) => readFileSync(fixtureDir + name, "utf8");

test("junit-smoke.xml: real output carries one testcase with a numeric time", () => {
  const doc = parseJUnitXml(readFixture("junit-smoke.xml"));
  const cases = extractCases(doc);
  assert.equal(cases.length, 1);
  assert.equal(cases[0].name, "launch, exchange, overview, EN/JA toggle");
  assert.equal(cases[0].skipped, false);
  assert.ok(cases[0].time > 0, `time should be positive, got ${cases[0].time}`);
  assert.deepEqual(cases[0].retries, []);
  assert.equal(cases[0].failure, null);
  const suite = doc.children[0].children[0];
  assert.equal(suite.name, "testsuite");
  assert.equal(Number(suite.attrs.tests), 1);
  assert.equal(Number(suite.attrs.failures), 0);
  assert.ok(Number(suite.attrs.time) > 0);
});

test("junit-retry.xml: a passed-after-retry test is distinguishable via flakyFailure", () => {
  const doc = parseJUnitXml(readFixture("junit-retry.xml"));
  const cases = extractCases(doc);
  const flaky = cases.find((c) => c.name === "probe: passes on retry");
  assert.ok(flaky, "flaky probe testcase must exist");
  assert.equal(flaky.retries.length, 1);
  assert.equal(flaky.retries[0].kind, "flaky");
  assert.ok(flaky.retries[0].time >= 0);
  assert.equal(flaky.failure, null);
});

test("junit-retry.xml: a failed-after-retries test carries rerunFailure plus failure", () => {
  const doc = parseJUnitXml(readFixture("junit-retry.xml"));
  const cases = extractCases(doc);
  const failed = cases.find((c) => c.name === "probe: always fails");
  assert.ok(failed, "failed probe testcase must exist");
  assert.equal(failed.retries.length, 1);
  assert.equal(failed.retries[0].kind, "rerun");
  assert.ok(failed.failure);
  const green = cases.find((c) => c.name === "probe: always green");
  assert.ok(green, "green probe testcase must exist");
  assert.equal(green.retries.length, 0);
  assert.equal(green.failure, null);
  // The suite's failures attribute counts only the failed test, not the
  // flaky one — flaky tests are counted as passed by 1.65.1.
  assert.equal(Number(doc.children[0].children[0].attrs.failures), 1);
});

test("junit-retry.xml: the aggregate counts 3 tests, 1 flaky, 1 failed", () => {
  const s = summarizeReports([parseJUnitXml(readFixture("junit-retry.xml"))]);
  assert.equal(s.files, 1);
  assert.equal(s.tests, 3);
  assert.equal(s.attempts, 5);
  assert.equal(s.retried, 2);
  assert.equal(s.flaky, 1);
  assert.equal(s.failed, 1);
  const flakyRow = s.byTest.find((t) => t.status === "flaky");
  assert.ok(flakyRow);
  assert.equal(flakyRow.attempts, 2);
  assert.ok(flakyRow.durations.length === 2);
});
