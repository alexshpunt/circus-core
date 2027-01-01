// The list of the sessions that Pi stored. tests/pi.rs runs this.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

// As stored.rs puts it together.
const script = ["find-pi", "list-sessions"].map((name) => readFileSync(new URL(`../src/pi/${name}.mjs`, import.meta.url), "utf8")).join("");

/** Lists the sessions of a fake package of Pi. `shim` is the script of npm that starts it. */
function list(sessions, shim) {
  const pi = mkdtempSync(join(tmpdir(), "circus-list-sessions-"));
  try {
    mkdirSync(join(pi, "dist"));
    writeFileSync(join(pi, "package.json"), '{"type":"module"}');
    writeFileSync(join(pi, "cli.js"), "");
    writeFileSync(join(pi, "dist/index.js"), `export const SessionManager = {list: async () => (${JSON.stringify(sessions)})};`);
    if (shim) writeFileSync(join(pi, "pi.cmd"), shim);
    const program = join(pi, shim ? "pi" : "cli.js");
    return JSON.parse(execFileSync("node", ["--input-type=module", "--eval", script, "--", program, "/work"], { encoding: "utf8" }));
  } finally {
    rmSync(pi, { recursive: true });
  }
}

test("a session that begins with a recording has a title for people", () => {
  const recording = '<voice-message path="/data/recordings/a.wav"/>';
  const titles = list([{ id: "1", firstMessage: recording }, { id: "2", name: "Trip", firstMessage: recording }]);
  assert.deepEqual(titles.map(({ title }) => title), ["Voice message", "Trip"]);
});

test("the script of npm leads to the package", { skip: process.platform !== "win32" }, () => {
  const sessions = [{ id: "1", name: "Trip" }];
  for (const start of ['"%_prog%"  "%dp0%\\cli.js" %*', 'node "%~dp0cli.js" %*'])
    assert.equal(list(sessions, `@ECHO off\r\n${start}\r\n`)[0].title, "Trip");
});
