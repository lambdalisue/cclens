import { test, expect } from "@playwright/test";
import { execFile } from "node:child_process";
import { join } from "node:path";
import { makeTempHome, childEnv, PINNED_ENV_KEYS } from "../helpers/seed.js";
import { repoBinary } from "../helpers/server.js";

/**
 * Privacy guard for the whole suite: a developer shell exporting a harness
 * root must never reach a spawned saniwalens, or the claude-harness specs
 * would read the machine's real transcripts.
 */
test("childEnv pins every harness root inside the temp home", async () => {
  const home = await makeTempHome("isolation");
  const leaky: NodeJS.ProcessEnv = {
    PATH: "/usr/bin",
    HOME: "/tmp/example/real-home",
    USERPROFILE: "/tmp/example/real-home",
    CLAUDE_CONFIG_DIR: "/tmp/example/real-home/.claude",
    XDG_STATE_HOME: "/tmp/example/real-state",
    XDG_CONFIG_HOME: "/tmp/example/real-config",
    XDG_DATA_HOME: "/tmp/example/real-data",
    SANIWALENS_WEB_DEV_DIR: "/tmp/example/dev-assets",
  };
  const env = childEnv(home, leaky);
  for (const key of PINNED_ENV_KEYS) {
    expect(env[key], key).toBeDefined();
    expect(env[key]!.startsWith(home.dir), `${key}=${env[key]}`).toBe(true);
  }
  expect(env.CLAUDE_CONFIG_DIR).toBe(join(home.dir, ".claude"));
  expect(env.XDG_DATA_HOME).toBe(join(home.dir, ".local", "share"));
  expect(env.SANIWALENS_WEB_DEV_DIR).toBeUndefined();
  expect(env.PATH).toBe("/usr/bin");
});

test("a claude analyze under childEnv sees only the empty temp home", async () => {
  const home = await makeTempHome("isolation-analyze");
  // The parent environment is passed through untouched, so a shell exporting
  // CLAUDE_CONFIG_DIR or XDG_DATA_HOME is exercised here as it is.
  const out = await new Promise<string>((resolve, reject) => {
    execFile(repoBinary, ["analyze"], { env: childEnv(home) }, (err, stdout, stderr) =>
      err ? reject(new Error(`${err.message}\n${stderr}`)) : resolve(`${stdout}${stderr}`),
    );
  });
  expect(out).toContain("analyzed 0 session(s)");
  expect(out).toContain("0 surface(s) catalogued");
  expect(out).toContain(home.dir);
});
