import { mkdtemp, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

export interface TempHome {
  dir: string;
  env: Record<string, string>;
}

/**
 * Every variable the adapters and the web server resolve an input or config
 * root from. Each one is pinned inside the temp home: inheriting any of them
 * from the developer's shell points the binary at real transcripts or config.
 */
export const PINNED_ENV_KEYS = [
  "HOME",
  "USERPROFILE",
  "CLAUDE_CONFIG_DIR",
  "XDG_STATE_HOME",
  "XDG_CONFIG_HOME",
  "XDG_DATA_HOME",
] as const;

/** Variables that must not reach the child at all (dev-only overrides). */
const DROPPED_ENV_KEYS = ["SANIWALENS_WEB_DEV_DIR"] as const;

export async function makeTempHome(prefix: string): Promise<TempHome> {
  const dir = await mkdtemp(join(tmpdir(), `saniwalens-e2e-${prefix}-`));
  await mkdir(join(dir, "state"), { recursive: true });
  await mkdir(join(dir, "config"), { recursive: true });
  await mkdir(join(dir, "projects"), { recursive: true });
  return {
    dir,
    env: {
      HOME: dir,
      USERPROFILE: dir,
      CLAUDE_CONFIG_DIR: join(dir, ".claude"),
      XDG_STATE_HOME: join(dir, "state"),
      XDG_CONFIG_HOME: join(dir, "config"),
      // The default XDG data home, so specs that place an opencode db under
      // `.local/share/opencode` keep working while the shell's value is ignored.
      XDG_DATA_HOME: join(dir, ".local", "share"),
    },
  };
}

/**
 * The environment for a saniwalens child process: the parent's environment
 * (PATH, the advisor stub) with every root-resolving variable overridden by the
 * temp home's value.
 */
export function childEnv(home: TempHome, base: NodeJS.ProcessEnv = process.env): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...base };
  for (const key of [...PINNED_ENV_KEYS, ...DROPPED_ENV_KEYS]) {
    delete env[key];
  }
  for (const key of PINNED_ENV_KEYS) {
    if (home.env[key] === undefined) {
      throw new Error(`temp home does not pin ${key}`);
    }
  }
  return { ...env, ...home.env };
}
