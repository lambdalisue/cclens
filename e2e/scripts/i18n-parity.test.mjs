import test from "node:test";
import assert from "node:assert/strict";

import { keyDiff } from "./keydiff.mjs";

// The gate imports the real asset directly: i18n.js is pure ESM data with no
// DOM or sibling imports, and Node >= 22 auto-detects its module syntax (no
// package.json may ever be added under src/web/assets).
const i18nUrl = new URL("../../src/web/assets/i18n.js", import.meta.url);
const { DICTIONARIES, GLOSSARY } = await import(i18nUrl);

test("DICTIONARIES en and ja hold the same key names", () => {
  const diff = keyDiff(DICTIONARIES.en, DICTIONARIES.ja);
  const summary = `only in en: [${diff.onlyInEn.join(", ")}] / only in ja: [${diff.onlyInJa.join(", ")}]`;
  assert.deepEqual(diff, { onlyInEn: [], onlyInJa: [] }, `i18n key parity broken — ${summary}`);
});

test("every GLOSSARY entry carries en and ja for both term and body", () => {
  const missing = [];
  for (const [entryKey, entry] of Object.entries(GLOSSARY)) {
    for (const field of ["term", "body"]) {
      for (const lang of ["en", "ja"]) {
        const text = entry?.[field]?.[lang];
        if (typeof text !== "string" || text.trim() === "") {
          missing.push(`${entryKey}.${field}.${lang}`);
        }
      }
    }
  }
  assert.deepEqual(
    missing,
    [],
    `GLOSSARY entries missing copy — ${missing.join(", ")}`,
  );
});
