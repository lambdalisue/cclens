/**
 * Pure key-set comparison for the i18n dictionaries. No Node APIs, no I/O —
 * unit-tested by keydiff.test.mjs and reused by the real-dictionary parity
 * check in i18n-parity.test.mjs.
 */

/**
 * Flatten a dictionary into dotted key paths ("glossary.wedge.term").
 * Plain objects are recursed into; everything else (strings, numbers, null,
 * arrays) is a leaf and contributes exactly its own path.
 */
function flattenKeys(value, prefix, out) {
  if (value !== null && typeof value === "object" && !Array.isArray(value)) {
    for (const key of Object.keys(value)) {
      flattenKeys(value[key], prefix === "" ? key : `${prefix}.${key}`, out);
    }
  } else {
    out.push(prefix);
  }
  return out;
}

/**
 * Compare the en and ja dictionaries and name the differences. Verdict is by
 * key-name set, never by count: equal counts with different names must fail.
 * Nested dictionaries are compared by their dotted paths, so a key that is an
 * object on one side and a leaf on the other shows up on both diff lists.
 */
export function keyDiff(en, ja) {
  const enKeys = new Set(flattenKeys(en, "", []));
  const jaKeys = new Set(flattenKeys(ja, "", []));
  return {
    onlyInEn: [...enKeys].filter((key) => !jaKeys.has(key)).sort(),
    onlyInJa: [...jaKeys].filter((key) => !enKeys.has(key)).sort(),
  };
}
