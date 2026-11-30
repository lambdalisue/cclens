import { spawn } from "node:child_process";

export interface SeedOptions {
  /** How many synthetic sessions to write. */
  sessions: number;
  /** First session index, so an existing db can be appended to. */
  startIndex?: number;
}

const SCHEMA_SQL =
  "CREATE TABLE IF NOT EXISTS session (id TEXT, slug TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);" +
  "CREATE TABLE IF NOT EXISTS message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT);" +
  "CREATE TABLE IF NOT EXISTS part (id TEXT, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);";

/**
 * Fill an opencode source db with synthetic sessions in the 3-table shape the
 * adapter reads (07-plan-progress seeds the same shape with one session).
 *
 * A few thousand tiny sessions keep the fixture small while making one
 * analyze take seconds — the workflow band's running state (elapsed-seconds
 * copy) is only observable while the run lasts, and the fingerprint skip
 * would otherwise finish a re-analyze in well under a second.
 */
export async function seedOpencodeDb(dbPath: string, options: SeedOptions): Promise<void> {
  const start = options.startIndex ?? 0;
  const base = 1_700_000_000_000;
  const lines: string[] = [SCHEMA_SQL];
  for (let i = start; i < start + options.sessions; i++) {
    const sid = `ses_${String(i).padStart(5, "0")}`;
    lines.push(
      `INSERT INTO session VALUES ('${sid}','slug-${i}','/tmp/example',${base + i * 1000},${base + i * 1000 + 60000});`,
    );
    for (let m = 0; m < 2; m++) {
      const mid = `msg_${String(i).padStart(5, "0")}_${m}`;
      const role = m === 0 ? "user" : "assistant";
      lines.push(
        `INSERT INTO message VALUES ('${mid}','${sid}',${base + i * 1000 + m * 1000},'{"role":"${role}"}');`,
      );
      for (let p = 0; p < 4; p++) {
        const pid = `prt_${String(i).padStart(5, "0")}_${m}_${p}`;
        const data =
          p === 0
            ? `{"type":"text","text":"payload ${i}-${m}-${p}"}`
            : `{"type":"tool","tool":"read","state":{"status":"done","input":{"path":"/tmp/f${i}.rs"}}}`;
        lines.push(
          `INSERT INTO part VALUES ('${pid}','${mid}','${sid}',${base + i * 1000 + m * 1000 + p},'${data}');`,
        );
      }
    }
  }
  await runSqlite(dbPath, lines.join("\n"));
}

/**
 * Move every session's fingerprint — the adapter skips a session whose
 * (time_updated, message_count) pair is unchanged, so the bump is what makes
 * the next analyze re-parse the whole db instead of no-oping.
 */
export async function bumpOpencodeSessions(dbPath: string): Promise<void> {
  await runSqlite(dbPath, "UPDATE session SET time_updated = time_updated + 3600000;");
}

function runSqlite(dbPath: string, sql: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = spawn("sqlite3", [dbPath]);
    let stderr = "";
    child.stderr.on("data", (chunk: Buffer) => (stderr += chunk.toString()));
    child.on("error", reject);
    child.on("exit", (code) =>
      code === 0
        ? resolve()
        : reject(new Error(`sqlite3 failed (code ${code}): ${stderr.slice(-400)}`)),
    );
    child.stdin.end(sql);
  });
}
