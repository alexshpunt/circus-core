// The list of the sessions that Pi stored. tests/pi.rs runs this.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

const script = new URL("../src/pi/list-sessions.mjs", import.meta.url).pathname;

/** Lists the sessions of a fake package of Pi. */
function list(sessions) {
  const pi = mkdtempSync(join(tmpdir(), "circus-list-sessions-"));
  try {
    mkdirSync(join(pi, "dist"));
    writeFileSync(join(pi, "package.json"), '{"type":"module"}');
    writeFileSync(join(pi, "cli.js"), "");
    writeFileSync(join(pi, "dist/index.js"), `export const SessionManager = {list: async () => (${JSON.stringify(sessions)})};`);
    return JSON.parse(execFileSync("node", [script, join(pi, "cli.js"), "/work"], { encoding: "utf8" }));
  } finally {
    rmSync(pi, { recursive: true });
  }
}

test("a session that begins with a recording has a title for people", () => {
  const recording = '<voice-message path="/data/recordings/a.wav"/>';
  const titles = list([{ id: "1", firstMessage: recording }, { id: "2", name: "Trip", firstMessage: recording }]);
  assert.deepEqual(titles.map(({ title }) => title), ["Voice message", "Trip"]);
});
