import { mkdtemp, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

export interface TempHome {
  dir: string;
  env: Record<string, string>;
}

export async function makeTempHome(prefix: string): Promise<TempHome> {
  const dir = await mkdtemp(join(tmpdir(), `saniwalens-e2e-${prefix}-`));
  await mkdir(join(dir, "state"), { recursive: true });
  await mkdir(join(dir, "config"), { recursive: true });
  await mkdir(join(dir, "projects"), { recursive: true });
  return {
    dir,
    env: {
      HOME: dir,
      XDG_STATE_HOME: join(dir, "state"),
      XDG_CONFIG_HOME: join(dir, "config"),
    },
  };
}
