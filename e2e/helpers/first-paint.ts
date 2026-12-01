/**
 * First-paint measurement for the reload-family progress tests (PBI 07):
 * how long the post-reload page takes to repaint the running display.
 *
 * The origin is the post-reload document's navigation start — exactly 0 in
 * that document's page-relative `performance.now()` clock. The sampler
 * (`installTextSampler`) is installed in that same document, so the one
 * difference taken below never mixes a Node-side clock into page time.
 *
 * Recording is measurement only: no test asserts on the value, and the 15 s
 * expect stays the sole pass condition (PBI 10 owns any threshold judgment).
 */
import type { TextSample } from "./progress.js";

/** The post-reload document's navigation start, in that document's page clock. */
export const NAVIGATION_START_AT = 0;

/**
 * Page-clock elapsed time from `originAt` to the running display's first
 * observed paint: the first sample whose text is non-empty. The two reload
 * targets mount empty before their first stream frame fills them
 * (`formatProgressDigest` returns "" until a frame lands), so an
 * empty-text sample is the node appearing, not the display painting.
 * `null` when no sample holds content. The raw (possibly negative)
 * difference is returned as-is: samples and origin share one monotonic
 * clock, so a negative can only mean a caller bug, and hiding it would
 * corrupt the record.
 */
export function firstPaintMs(samples: TextSample[], originAt: number): number | null {
  const first = samples.find((s) => s.text !== "");
  if (!first) return null;
  return first.at - originAt;
}

/** The slice of Playwright's TestInfo the attach helper needs. */
interface AnnotationSink {
  annotations: { push(annotation: { type: string; description?: string }): void };
}

/**
 * Record the measurement as inline junit annotations. Verified against the
 * 1.65.1 reporter source: a body attachment never reaches junit.xml (the
 * reporter's _appendStdIO skips path-less attachments) and a path attachment
 * is only a `[[ATTACHMENT|file]]` pointer to a gitignored sidecar, while an
 * annotation becomes a `<properties><property name value/>` block on the
 * testcase — present in every consumer of junit.xml, including the CI
 * junit-results artifact the flaky ledger reads.
 *
 * When the sampler installed after the digest already painted (the rare
 * reload-vs-install race), the first sample is a later repaint and the
 * recorded ms only bounds the true first paint from above; the second
 * annotation marks that instead of letting the number claim precision it
 * does not have.
 */
export function attachFirstPaint(
  sink: AnnotationSink,
  samples: TextSample[],
  install: { paintedBeforeInstall: boolean },
): void {
  const ms = firstPaintMs(samples, NAVIGATION_START_AT);
  sink.annotations.push({
    type: "first-paint-ms",
    description: ms === null ? "n/a (no samples)" : String(Math.round(ms)),
  });
  if (install.paintedBeforeInstall) {
    sink.annotations.push({
      type: "first-paint-upper-bound",
      description:
        "digest already painted before the sampler installed; " +
        "the recorded ms bounds the true first paint from above",
    });
  }
}
