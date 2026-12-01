// Thin CLI shell over the pure junitagg.mjs core (PBI 06): reads one or more
// junit XML files (default: the reporter's test-results/junit.xml), prints
// per-test retry counts and duration p50/p95. I/O lives here; all parsing and
// aggregation lives in junitagg.mjs so it stays unit-testable.
//   just e2e-summary
//   npm --prefix e2e run junit-summary [more.xml ...]
import { existsSync, readFileSync } from "node:fs";
import { basename, join } from "node:path";
import { fileURLToPath } from "node:url";

import { parseJUnitXml, summarizeReports } from "./junitagg.mjs";

const defaultPath = join(
  fileURLToPath(new URL("..", import.meta.url)),
  "test-results",
  "junit.xml",
);
const args = process.argv.slice(2);
const paths = args.length > 0 ? args : [defaultPath];

const found = [];
const missing = [];
for (const p of paths) (existsSync(p) ? found : missing).push(p);
// A run cancelled by workflow concurrency never flushes junit.xml — such runs
// are explicitly excluded from aggregation instead of failing the command.
for (const p of missing) {
  console.error(`[junit-summary] missing, excluded from aggregation: ${p}`);
}
if (found.length === 0) {
  console.error(
    "[junit-summary] no junit XML found. Run the e2e suite first (just e2e), " +
      "or pass files: npm --prefix e2e run junit-summary <junit.xml> ...",
  );
  process.exit(1);
}

const documents = [];
for (const p of found) {
  try {
    documents.push(parseJUnitXml(readFileSync(p, "utf8")));
  } catch (error) {
    console.error(`[junit-summary] not parseable junit XML: ${p}`);
    console.error(`  ${error.message}`);
    process.exit(1);
  }
}

const summary = summarizeReports(documents);
console.log(
  `[junit-summary] ${summary.files} file(s): ${found.map((p) => basename(p)).join(", ")}`,
);
console.log(
  `[junit-summary] tests: ${summary.tests}, attempts: ${summary.attempts}, ` +
    `retried: ${summary.retried} (flaky ${summary.flaky}, failed ${summary.failed})`,
);
if (summary.byTest.length === 0) {
  console.log("[junit-summary] no <testcase> elements found");
  process.exit(0);
}

const ms = (seconds) => (seconds * 1000).toFixed(1);
const header = ["test", "runs", "retries", "p50(ms)", "p95(ms)", "status"];
const rows = summary.byTest.map((t) => [
  t.key,
  String(t.runs),
  String(t.retries),
  ms(t.p50),
  ms(t.p95),
  t.status,
]);
const width = header.map((h, i) =>
  Math.max(h.length, ...rows.map((row) => row[i].length)),
);
const line = (cells) =>
  cells.map((cell, i) => cell.padEnd(width[i])).join("  ").trimEnd();
console.log(line(header));
for (const row of rows) console.log(line(row));
