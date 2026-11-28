import type { Page } from "@playwright/test";

export async function gotoWithExchange(page: Page, launchUrl: string): Promise<void> {
  let lastError: unknown = null;
  for (let attempt = 0; attempt < 2; attempt += 1) {
    try {
      await page.goto(launchUrl, { waitUntil: "domcontentloaded", timeout: 20_000 });
      await page.waitForSelector("#nav-tab-overview", { timeout: 20_000 });
      const hash = await page.evaluate(() => window.location.hash);
      if (hash.includes("exchange=")) {
        throw new Error("exchange code was not scrubbed from location.hash");
      }
      return;
    } catch (err) {
      lastError = err;
    }
  }
  throw lastError;
}

export async function exchangeDirectly(port: number, code: string): Promise<string> {
  const res = await fetch(`http://127.0.0.1:${port}/api/auth/exchange`, {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: `http://127.0.0.1:${port}` },
    body: JSON.stringify({ code }),
  });
  if (!res.ok) {
    throw new Error(`direct exchange failed: ${res.status}`);
  }
  const payload = (await res.json()) as { token?: string };
  if (!payload.token) {
    throw new Error("exchange response missing token");
  }
  return payload.token;
}
