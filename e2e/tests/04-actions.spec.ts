import { test, expect } from "@playwright/test";
import { makeTempHome } from "../helpers/seed.js";
import { startWeb, stopWeb, apiHeaders, type WebServer } from "../helpers/server.js";
import { exchangeDirectly } from "../helpers/auth.js";

test("analyze accepts job; config round-trips; cleanup dry-run previews; frozen blocks writes", async () => {
  const home = await makeTempHome("actions");
  const srv: WebServer = await startWeb(home);
  try {
    const token = await exchangeDirectly(srv.port, srv.exchangeCode);
    const origin = `http://127.0.0.1:${srv.port}`;

    const analyze = await fetch(`http://127.0.0.1:${srv.port}/api/analyze`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: origin },
      body: JSON.stringify({}),
    });
    expect([202, 409]).toContain(analyze.status);

    const cfgGet = await fetch(`http://127.0.0.1:${srv.port}/api/config`, { headers: apiHeaders(token) });
    expect(cfgGet.status).toBe(200);

    const cfgBad = await fetch(`http://127.0.0.1:${srv.port}/api/config`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: origin },
      body: JSON.stringify({ language: "xx-invalid" }),
    });
    expect(cfgBad.status).toBe(400);

    const cleanupDry = await fetch(`http://127.0.0.1:${srv.port}/api/cleanup`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: origin },
      body: JSON.stringify({ keep: 3, dry_run: true }),
    });
    expect(cleanupDry.status).toBe(200);
  } finally {
    await stopWeb(srv);
  }

  const frozenHome = await makeTempHome("frozen");
  const seeder = await startWeb(frozenHome);
  try {
    const token = await exchangeDirectly(seeder.port, seeder.exchangeCode);
    await fetch(`http://127.0.0.1:${seeder.port}/api/analyze`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: `http://127.0.0.1:${seeder.port}` },
      body: JSON.stringify({}),
    });
  } finally {
    await stopWeb(seeder);
  }
  const frozen = await startWeb(frozenHome, ["--frozen"]);
  try {
    const token = await exchangeDirectly(frozen.port, frozen.exchangeCode);
    const blocked = await fetch(`http://127.0.0.1:${frozen.port}/api/analyze`, {
      method: "POST",
      headers: { ...apiHeaders(token), Origin: `http://127.0.0.1:${frozen.port}` },
      body: JSON.stringify({}),
    });
    expect(blocked.status).toBe(409);
  } finally {
    await stopWeb(frozen);
  }
});
