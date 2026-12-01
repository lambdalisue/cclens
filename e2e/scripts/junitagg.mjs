/**
 * Pure aggregation core for Playwright's junit reporter output (PBI 06).
 * No Node APIs, no I/O — unit-tested by junitagg.test.mjs, pinned against
 * real 1.65.1 output by junit-shape.test.mjs (committed fixtures), and
 * consumed by the thin CLI shell junit-summary.mjs.
 *
 * Retry representation (verified against real 1.65.1 output with
 * includeRetries: true):
 *   - passed after retries: testcase keeps its LAST attempt's time and gets
 *     one <flakyFailure> (or <flakyError>) child per failed earlier attempt;
 *     no <failure> element, and the suite's failures count does not include it
 *   - failed all attempts: testcase keeps its FIRST attempt's time and gets
 *     <rerunFailure>/<rerunError> children for each retry plus a <failure>
 *   So one testcase = 1 + (number of retry children) attempts, and every
 *   attempt's wall time is either the testcase time or a retry child's time.
 */

/**
 * Parse the XML subset Playwright's junit reporter emits: double-quoted
 * attributes, CDATA-wrapped text (literal "]]>" is escaped as "]]&gt;" by the
 * reporter), no self-closing tags, no namespaces. Comments, XML declarations
 * and DOCTYPEs are skipped; anything else between tags is ignored as text.
 * Malformed input throws rather than mis-parsing silently.
 */
export function parseJUnitXml(xml) {
  const document = { name: "#document", attrs: {}, children: [], text: "" };
  const stack = [document];
  let i = 0;
  while (i < xml.length) {
    if (xml.startsWith("<!--", i)) {
      const end = xml.indexOf("-->", i + 4);
      if (end === -1) throw new Error("unterminated comment");
      i = end + 3;
    } else if (xml.startsWith("<![CDATA[", i)) {
      // Must be tested before the "<?"/"<!..." declaration branch below:
      // "<![CDATA[" also starts with "<!", and CDATA character data holds
      // raw "<" and ">" (the reporter escapes only "]]>" inside it), so
      // skipping to the first ">" would resume parsing inside failure text.
      const end = xml.indexOf("]]>", i + 9);
      if (end === -1) throw new Error("unterminated CDATA");
      stack[stack.length - 1].text += xml.slice(i + 9, end);
      i = end + 3;
    } else if (xml.startsWith("<?", i) || xml.startsWith("<!", i)) {
      // XML declaration or DOCTYPE: skip to the closing ">"
      const end = xml.indexOf(">", i);
      if (end === -1) throw new Error("unterminated declaration");
      i = end + 1;
    } else if (xml.startsWith("</", i)) {
      const end = xml.indexOf(">", i);
      if (end === -1) throw new Error("unterminated close tag");
      const name = xml.slice(i + 2, end).trim();
      const top = stack.pop();
      if (!top || top.name !== name) {
        throw new Error(`mismatched close tag </${name}>`);
      }
      i = end + 1;
    } else if (xml[i] === "<") {
      // Open tag: assumes attribute values hold no raw ">", true for
      // Playwright 1.65.1 — the reporter escapes & < > " ' in attributes.
      const end = xml.indexOf(">", i);
      if (end === -1) throw new Error("unterminated open tag");
      const raw = xml.slice(i + 1, end);
      const nameMatch = raw.match(/^[\w:.-]+/);
      if (!nameMatch) throw new Error(`malformed open tag <${raw}>`);
      const element = {
        name: nameMatch[0],
        attrs: parseAttrs(raw.slice(nameMatch[0].length)),
        children: [],
        text: "",
      };
      stack[stack.length - 1].children.push(element);
      stack.push(element);
      i = end + 1;
    } else {
      // Inter-tag text: only whitespace in reporter output; skipped.
      const next = xml.indexOf("<", i);
      i = next === -1 ? xml.length : next;
    }
  }
  if (stack.length !== 1) {
    throw new Error(`unclosed element <${stack[stack.length - 1].name}>`);
  }
  return document;
}

function parseAttrs(rest) {
  const attrs = {};
  const re = /([\w:.-]+)\s*=\s*"([^"]*)"/g;
  let match;
  while ((match = re.exec(rest)) !== null) {
    attrs[match[1]] = decodeEntities(match[2]);
  }
  return attrs;
}

function decodeEntities(value) {
  return value
    .replace(/&#(\d+);/g, (_, code) => String.fromCodePoint(Number(code)))
    .replace(/&#x([0-9a-fA-F]+);/g, (_, code) =>
      String.fromCodePoint(parseInt(code, 16)))
    .replace(/&(amp|quot|apos|lt|gt);/g, (_, entity) =>
      ({ amp: "&", quot: '"', apos: "'", lt: "<", gt: ">" })[entity]);
}

const RETRY_ELEMENTS = new Set([
  "flakyFailure",
  "flakyError",
  "rerunFailure",
  "rerunError",
]);

/**
 * Flatten a parsed document into testcase records, one per <testcase>,
 * carrying the retry representation as structured fields.
 */
export function extractCases(document) {
  const cases = [];
  for (const suites of document.children) {
    for (const suite of suites.children) {
      if (suite.name !== "testsuite") continue;
      for (const element of suite.children) {
        if (element.name !== "testcase") continue;
        const retries = element.children
          .filter((child) => RETRY_ELEMENTS.has(child.name))
          .map((child) => ({
            kind: child.name.startsWith("flaky") ? "flaky" : "rerun",
            type: child.attrs.type ?? "",
            message: child.attrs.message ?? "",
            time: toSeconds(child.attrs.time),
          }));
        const failureElement = element.children.find(
          (child) => child.name === "failure" || child.name === "error",
        );
        cases.push({
          name: element.attrs.name ?? "",
          classname: element.attrs.classname ?? "",
          time: toSeconds(element.attrs.time),
          skipped: element.children.some((child) => child.name === "skipped"),
          failure: failureElement
            ? {
                type: failureElement.attrs.type ?? "",
                message: failureElement.attrs.message ?? "",
              }
            : null,
          retries,
        });
      }
    }
  }
  return cases;
}

function toSeconds(value) {
  const seconds = Number(value);
  return Number.isFinite(seconds) ? seconds : 0;
}

/**
 * p-th percentile (0 <= p <= 100) of ascending-sorted values, linearly
 * interpolated between closest ranks (numpy's "linear" method).
 */
export function percentile(sortedAsc, p) {
  if (sortedAsc.length === 0) throw new Error("percentile of empty list");
  if (!(p >= 0 && p <= 100)) throw new Error(`percentile out of range: ${p}`);
  if (sortedAsc.length === 1) return sortedAsc[0];
  const rank = (p / 100) * (sortedAsc.length - 1);
  const lo = Math.floor(rank);
  const hi = Math.ceil(rank);
  return sortedAsc[lo] + (sortedAsc[hi] - sortedAsc[lo]) * (rank - lo);
}

function testCaseKey(c) {
  return `${c.classname} › ${c.name}`;
}

function statusRank(status) {
  return status === "fail" ? 0 : status === "flaky" ? 1 : 2;
}

/**
 * Merge parsed reports (one per junit XML file, i.e. per run) into a per-test
 * summary. Durations are per-attempt wall times in junit seconds; p50/p95 are
 * computed over all attempts of all runs, so only same-environment
 * comparisons are meaningful (workers: 1 makes the spread environment-bound).
 */
export function summarizeReports(documents) {
  const byKey = new Map();
  for (const doc of documents) {
    for (const c of extractCases(doc)) {
      const key = testCaseKey(c);
      let entry = byKey.get(key);
      if (!entry) {
        entry = {
          key,
          runs: 0,
          attempts: 0,
          retries: 0,
          flakyRuns: 0,
          failedRuns: 0,
          durations: [],
          p50: 0,
          p95: 0,
          max: 0,
          status: "pass",
        };
        byKey.set(key, entry);
      }
      entry.runs += 1;
      entry.retries += c.retries.length;
      if (c.skipped) continue; // never ran: no attempt, no duration
      entry.attempts += 1 + c.retries.length;
      entry.durations.push(c.time, ...c.retries.map((r) => r.time));
      if (c.failure) entry.failedRuns += 1;
      else if (c.retries.length > 0) entry.flakyRuns += 1;
    }
  }
  const byTest = [...byKey.values()];
  for (const entry of byTest) {
    if (entry.durations.length > 0) {
      const sorted = [...entry.durations].sort((a, b) => a - b);
      entry.p50 = percentile(sorted, 50);
      entry.p95 = percentile(sorted, 95);
      entry.max = sorted[sorted.length - 1];
    }
    entry.status =
      entry.failedRuns > 0 ? "fail" : entry.flakyRuns > 0 ? "flaky" : "pass";
  }
  byTest.sort(
    (a, b) => statusRank(a.status) - statusRank(b.status) || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0),
  );
  return {
    files: documents.length,
    tests: byTest.length,
    attempts: byTest.reduce((sum, t) => sum + t.attempts, 0),
    retried: byTest.filter((t) => t.retries > 0).length,
    flaky: byTest.filter((t) => t.flakyRuns > 0).length,
    failed: byTest.filter((t) => t.failedRuns > 0).length,
    byTest,
  };
}
