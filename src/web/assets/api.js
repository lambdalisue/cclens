/**
 * Browser API client & session token holder for saniwalens web.
 *
 * Security invariant: the session token lives in this module's memory and in
 * this tab's sessionStorage only (so a reload can resume without a new launch
 * URL; threat reasoning in docs/specs/web.md, item 2 of the security model).
 * It is NEVER written to localStorage, cookies, URLs, or DOM attributes, and
 * it only ever travels in the `X-Saniwalens-Token` header.
 */

const SESSION_KEY = "saniwalens:session";

let sessionToken = null;

export class ApiError extends Error {
  constructor(status, code, message, stats = null, failure = null) {
    super(message || `HTTP ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.code = code || "unknown";
    // Only a plan failure that carries event statistics sets this (today:
    // `empty_plan`). Counts alone — never paths or advisor output.
    this.stats = stats || null;
    // The server's classified failure (category, action, retryable, and an
    // already-redacted cause), when the error carries one.
    this.failure = failure || null;
    // `409 already_running` names the job holding the harness:
    // `{ id, kind: "analyze" | "plan", startedAtMs }`, so the caller can join
    // its stream and count elapsed time from the run's real start.
    this.job = null;
  }
}

function apiErrorFrom(status, errObj) {
  const err = new ApiError(status, errObj.code, errObj.message, null, errObj.failure);
  if (typeof errObj.job_id === "string" && errObj.job_id) {
    err.job = {
      id: errObj.job_id,
      kind: errObj.job_kind || null,
      startedAtMs: Number.isFinite(errObj.job_started_at_ms) ? errObj.job_started_at_ms : null,
    };
  }
  return err;
}

/**
 * Whether `err` may mean the server went away: a fetch that never reached
 * it, or a job stream that ended without its terminal frame. Only a hint —
 * a dropped connection on a live server looks the same, which
 * `probeServer` tells apart.
 */
export function isConnectionLoss(err) {
  if (err instanceof ApiError) return err.code === "stream_closed";
  return err instanceof TypeError && /fetch|network|load failed/i.test(err.message || "");
}

/**
 * One short `/api/meta` round trip to judge a connection loss:
 * `"ok"` (the server answered), `"refused"` (it answered 401, so it no longer
 * knows this tab's token), or `"unreachable"` (no answer in time).
 */
export async function probeServer(timeoutMs = 2500) {
  if (!hasSessionToken()) return "refused";
  try {
    const res = await fetch("/api/meta", {
      method: "GET",
      cache: "no-store",
      headers: { "X-Saniwalens-Token": sessionToken },
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (res.status === 401) {
      clearSessionToken();
      return "refused";
    }
    return "ok";
  } catch {
    return "unreachable";
  }
}

function setSessionToken(token) {
  sessionToken = token;
  try {
    window.sessionStorage.setItem(SESSION_KEY, token);
  } catch {
    // Storage can be disabled; the session still works until a reload.
  }
}

/**
 * Adopt the token this tab stored before a reload, if any. Returns whether
 * one was found; whether the server still accepts it is the next request's
 * answer.
 */
export function restoreStoredSession() {
  let stored = null;
  try {
    stored = window.sessionStorage.getItem(SESSION_KEY);
  } catch {
    stored = null;
  }
  if (typeof stored === "string" && /^[0-9a-f]{64}$/.test(stored)) {
    sessionToken = stored;
    return true;
  }
  return false;
}

export function hasSessionToken() {
  return typeof sessionToken === "string" && sessionToken.length > 0;
}

/**
 * The `X-Saniwalens-Token` header for streaming `fetch` calls (SSE) that the
 * `EventSource` API cannot authenticate: same header as every other `/api/*`
 * request, so the token never rides the query string.
 */
export function tokenHeader() {
  if (!hasSessionToken()) {
    throw new ApiError(401, "unauthorized", "No active session token");
  }
  return { "X-Saniwalens-Token": sessionToken };
}

/** POST a JSON body with the session token; mirrors `saveConfig` guards. */
export async function apiPostJson(path, body, signal) {
  if (!hasSessionToken()) {
    throw new ApiError(401, "unauthorized", "No active session token");
  }
  const res = await fetch(path, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Saniwalens-Token": sessionToken,
    },
    body: JSON.stringify(body),
    signal,
  });
  const parsed = await parseJsonSafe(res);
  if (!res.ok) {
    if (res.status === 401) {
      clearSessionToken();
    }
    const errObj = parsed && parsed.error ? parsed.error : {};
    throw apiErrorFrom(res.status, errObj);
  }
  return parsed;
}

export function clearSessionToken() {
  sessionToken = null;
  try {
    window.sessionStorage.removeItem(SESSION_KEY);
  } catch {
    // Nothing stored to drop.
  }
}

/**
 * Extract `#exchange=<hex>` from location.hash and scrub it immediately via
 * history.replaceState so the one-time code leaves browser URL/history.
 */
export function extractAndScrubExchangeCode() {
  const hash = window.location.hash || "";
  const match = /^#exchange=([0-9a-fA-F]+)$/.exec(hash.trim());
  if (!match) {
    return null;
  }
  const cleanUrl = window.location.pathname + window.location.search;
  window.history.replaceState(null, "", cleanUrl);
  return match[1];
}

/**
 * Accept either a full launch URL (`127.0.0.1:<port>/#exchange=<hex>`),
 * `#exchange=<hex>`, or a raw hex exchange code pasted manually by the user.
 */
export function parseExchangeInput(rawInput) {
  const text = (rawInput || "").trim();
  if (!text) return null;
  const hashIdx = text.indexOf("#exchange=");
  const candidate = hashIdx >= 0 ? text.slice(hashIdx + "#exchange=".length) : text;
  const cleaned = candidate.trim();
  return /^[0-9a-fA-F]+$/.test(cleaned) ? cleaned : null;
}

export async function exchangeCode(code, timeoutMs = 20000) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  let res;
  try {
    res = await fetch("/api/auth/exchange", {
      method: "POST",
      // The one-time code must never be answered from cache.
      cache: "no-store",
      headers: {
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ code }),
      signal: controller.signal,
    });
  } catch (err) {
    if (err && err.name === "AbortError") {
      throw new ApiError(504, "exchange_timeout", "Launch exchange timed out");
    }
    throw err;
  } finally {
    clearTimeout(timer);
  }

  const payload = await parseJsonSafe(res);
  if (!res.ok) {
    const errObj = payload && payload.error ? payload.error : {};
    throw new ApiError(res.status, errObj.code, errObj.message, null, errObj.failure);
  }
  if (!payload || typeof payload.token !== "string" || !payload.token) {
    throw new ApiError(500, "invalid_exchange_response", "Missing session token");
  }
  setSessionToken(payload.token);
  return true;
}

async function parseJsonSafe(res) {
  try {
    return await res.json();
  } catch {
    return null;
  }
}

async function apiGet(path, queryObj = {}, signal = undefined) {
  if (!hasSessionToken()) {
    throw new ApiError(401, "unauthorized", "No active session token");
  }
  const params = new URLSearchParams();
  for (const [key, val] of Object.entries(queryObj)) {
    if (val !== null && val !== undefined && val !== "") {
      params.set(key, String(val));
    }
  }
  const qs = params.toString();
  const url = qs ? `${path}?${qs}` : path;
  const res = await fetch(url, {
    method: "GET",
    // Never serve a stale dashboard from the browser cache: a retry after a
    // failed boot must hit the server again.
    cache: "no-store",
    headers: {
      "X-Saniwalens-Token": sessionToken,
    },
    signal,
  });

  const payload = await parseJsonSafe(res);
  if (!res.ok) {
    if (res.status === 401) {
      clearSessionToken();
    }
    const errObj = payload && payload.error ? payload.error : {};
    throw new ApiError(res.status, errObj.code, errObj.message, null, errObj.failure);
  }
  return payload;
}

function windowParams(filter) {
  if (!filter) return {};
  if (filter.windowPreset === "7d" || filter.windowPreset === "30d") {
    return { last: filter.windowPreset };
  }
  if (filter.windowPreset === "custom") {
    const out = {};
    if (filter.since) out.since = filter.since;
    if (filter.until) out.until = filter.until;
    return out;
  }
  return {};
}

export function fetchMeta(harness, signal) {
  return apiGet("/api/meta", harness ? { harness } : {}, signal);
}

export function fetchDoctor(filter, signal) {
  return apiGet(
    "/api/views/doctor",
    {
      harness: filter.harness,
      scope: filter.scope,
      ...windowParams(filter),
    },
    signal,
  );
}

export function fetchOverhead(filter, signal) {
  return apiGet(
    "/api/views/overhead",
    {
      harness: filter.harness,
      ...windowParams(filter),
    },
    signal,
  );
}

export function fetchWaste(filter, signal) {
  return apiGet(
    "/api/views/waste",
    {
      harness: filter.harness,
      scope: filter.scope,
      ...windowParams(filter),
    },
    signal,
  );
}

export function fetchInventory(filter, signal) {
  return apiGet(
    "/api/views/inventory",
    {
      harness: filter.harness,
      scope: filter.scope,
      ...windowParams(filter),
    },
    signal,
  );
}

export function fetchFailures(filter, signal) {
  return apiGet(
    "/api/views/failures",
    { harness: filter.harness, scope: filter.scope, ...windowParams(filter) },
    signal,
  );
}

export function fetchStuck(filter, signal) {
  return apiGet(
    "/api/views/stuck",
    { harness: filter.harness, ...windowParams(filter) },
    signal,
  );
}

export function fetchTrend(filter, signal) {
  return apiGet(
    "/api/views/trend",
    { harness: filter.harness, ...windowParams(filter) },
    signal,
  );
}

/** `by` is "" (per-skill) or one of year|month|week|day|hour. */
export function fetchUsage(filter, by, signal) {
  return apiGet(
    "/api/views/usage",
    { harness: filter.harness, by: by || "", ...windowParams(filter) },
    signal,
  );
}

export function fetchModels(filter, signal) {
  return apiGet(
    "/api/views/models",
    { harness: filter.harness, ...windowParams(filter) },
    signal,
  );
}

/** `sort` is tokens | duration | friction. */
export function fetchSessions(filter, sort, signal) {
  return apiGet(
    "/api/views/sessions",
    { harness: filter.harness, sort: sort || "tokens", ...windowParams(filter) },
    signal,
  );
}

export function fetchPrompts(filter, signal) {
  return apiGet(
    "/api/views/prompts",
    { harness: filter.harness, ...windowParams(filter) },
    signal,
  );
}

export function fetchSqlSchema(harness, signal) {
  return apiGet("/api/sql/schema", harness ? { harness } : {}, signal);
}

/** GET /api/config: current config.toml content and resolved defaults. */
export function fetchConfig(signal) {
  return apiGet("/api/config", {}, signal);
}
/** POST /api/config: validate and persist config.toml edits. */
export async function saveConfig(payload, signal) {
  if (!hasSessionToken()) {
    throw new ApiError(401, "unauthorized", "No active session token");
  }
  const res = await fetch("/api/config", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Saniwalens-Token": sessionToken,
    },
    body: JSON.stringify(payload),
    signal,
  });
  const parsed = await parseJsonSafe(res);
  if (!res.ok) {
    if (res.status === 401) {
      clearSessionToken();
    }
    const errObj = parsed && parsed.error ? parsed.error : {};
    throw apiErrorFrom(res.status, errObj);
  }
  return parsed;
}

/** GET /api/cleanup: saved plans/backups generations with sizes and totals. */
export function fetchCleanup(signal) {
  return apiGet("/api/cleanup", {}, signal);
}

/**
 * POST /api/analyze: trigger a background analyze for the harness and
 * resolve with `202 { job_id }`. Completion streams on the shared job SSE
 * route (`subscribePlanEvents`); `409` carries `already_running` (with the
 * running job as `err.job`), `frozen_mode`, or `harness_locked`.
 */
export function postAnalyze(harness, signal) {
  return apiPostJson("/api/analyze", harness ? { harness } : {}, signal);
}

/** POST /api/cleanup: keep-N sweep; `dryRun` previews without deleting. */
export async function postCleanup(keep, dryRun, signal) {
  if (!hasSessionToken()) {
    throw new ApiError(401, "unauthorized", "No active session token");
  }
  const res = await fetch("/api/cleanup", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Saniwalens-Token": sessionToken,
    },
    body: JSON.stringify({ keep, dry_run: dryRun }),
    signal,
  });
  const parsed = await parseJsonSafe(res);
  if (!res.ok) {
    if (res.status === 401) {
      clearSessionToken();
    }
    const errObj = parsed && parsed.error ? parsed.error : {};
    throw apiErrorFrom(res.status, errObj);
  }
  return parsed;
}

/** POST /api/sql: read-only, single statement, bounded rows. */
export async function runSqlQuery({ query, harness, limit }, signal) {
  if (!hasSessionToken()) {
    throw new ApiError(401, "unauthorized", "No active session token");
  }
  const body = { query, limit };
  if (harness) body.harness = harness;
  const res = await fetch("/api/sql", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Saniwalens-Token": sessionToken,
    },
    body: JSON.stringify(body),
    signal,
  });
  const payload = await parseJsonSafe(res);
  if (!res.ok) {
    if (res.status === 401) {
      clearSessionToken();
    }
    const errObj = payload && payload.error ? payload.error : {};
    throw new ApiError(res.status, errObj.code, errObj.message, null, errObj.failure);
  }
  return payload;
}
