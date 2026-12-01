import type { Page } from "@playwright/test";
import { apiHeaders } from "./server.js";

/** The longest silence the running display may show, per the PBI. */
export const MAX_SILENCE_MS = 2000;

export interface TextSample {
  at: number;
  text: string;
}

interface SamplerWindow {
  __samples: TextSample[];
  /** The selector's text when the sampler installed: "" when absent or empty. */
  __initialText: string;
}

/**
 * Record every repaint of a selector's text with an in-page MutationObserver:
 * gaps are measured where the user sees them, not across the Playwright round
 * trip. Collect the samples later with `collectTextSamples`.
 */
export async function installTextSampler(page: Page, selector: string): Promise<void> {
  await page.evaluate((sel) => {
    const w = window as unknown as SamplerWindow & { __sampler?: MutationObserver };
    if (w.__sampler) w.__sampler.disconnect();
    w.__samples = [];
    // Text held at install time: non-empty means the display painted before
    // sampling could see it, so a first-paint record from these samples is
    // only an upper bound (see helpers/first-paint.ts).
    const existing = document.querySelector(sel);
    w.__initialText = existing ? existing.textContent ?? "" : "";
    const read = () => {
      const node = document.querySelector(sel);
      if (!node) return;
      const text = node.textContent ?? "";
      const samples = (window as unknown as SamplerWindow).__samples;
      const last = samples[samples.length - 1];
      if (!last || last.text !== text) {
        samples.push({ at: performance.now(), text });
      }
    };
    const observer = new MutationObserver(read);
    observer.observe(document.body, { subtree: true, childList: true, characterData: true });
    (window as unknown as SamplerWindow & { __sampler: MutationObserver }).__sampler = observer;
  }, selector);
}

export async function collectTextSamples(page: Page): Promise<TextSample[]> {
  return page.evaluate(() => (window as unknown as SamplerWindow).__samples ?? []);
}

/** Whether the target already held text when the sampler installed. */
export async function samplerPaintedBeforeInstall(page: Page): Promise<boolean> {
  return page.evaluate(() => (window as unknown as SamplerWindow).__initialText !== "");
}

/** The longest stretch the sampled text stayed unchanged. */
export function worstGapMs(samples: TextSample[]): number {
  let worst = 0;
  for (let i = 1; i < samples.length; i += 1) {
    worst = Math.max(worst, samples[i].at - samples[i - 1].at);
  }
  return worst;
}

export interface RunningJob {
  job_id: string;
  kind: string;
  started_at_ms: number;
}

async function fetchRunningAnalyze(origin: string, token: string): Promise<RunningJob | null> {
  const res = await fetch(`${origin}/api/meta`, { headers: apiHeaders(token) });
  if (!res.ok) throw new Error(`/api/meta responded ${res.status}`);
  const meta = (await res.json()) as { running_jobs?: RunningJob[] };
  const jobs = meta.running_jobs ?? [];
  return jobs.find((job) => job.kind === "analyze") ?? null;
}

/**
 * The analyze run `/api/meta` reports, aged past `minAgeMs` and still running.
 * Starts one (as another client: a plain fetch outside the page) when idle,
 * and starts another when a run finishes before aging — a build much faster
 * than today's must not turn "the run was old" into an implicit assumption.
 *
 * "Meta stopped listing the job" is the loop's only finished signal, and it
 * is exact: `running_job()` reads `in_flight` alone and `finish()` drops the
 * harness from it atomically under the same lock (jobs.rs, unit-tested by
 * `running_job_names_the_guard_holder_until_it_finishes`), so a terminal
 * entry can never linger and be mistaken for a still-running job.
 */
export async function agedRunningAnalyze(
  origin: string,
  token: string,
  minAgeMs: number,
  attempts = 5,
): Promise<RunningJob> {
  for (let attempt = 0; attempt < attempts; attempt += 1) {
    let job = await fetchRunningAnalyze(origin, token);
    if (!job) {
      const res = await fetch(`${origin}/api/analyze`, {
        method: "POST",
        headers: { ...apiHeaders(token), Origin: origin },
        body: "{}",
      });
      if (res.status !== 202) throw new Error(`start analyze responded ${res.status}`);
      job = await fetchRunningAnalyze(origin, token);
      if (!job) throw new Error("started analyze but /api/meta does not report it");
    }
    for (;;) {
      if (Date.now() - job.started_at_ms >= minAgeMs) return job;
      await new Promise((resolve) => setTimeout(resolve, 200));
      const next = await fetchRunningAnalyze(origin, token);
      if (!next) break; // finished before aging; start another
      job = next;
    }
  }
  throw new Error(`analyze never aged ${minAgeMs}ms in ${attempts} attempts; build too fast`);
}
