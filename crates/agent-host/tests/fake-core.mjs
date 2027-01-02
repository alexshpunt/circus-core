#!/usr/bin/env node
// Stands for `circus`. The address of a terminal is the path of its file, so the commands share nothing else.
import { execFileSync, spawn } from "node:child_process";
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const [command, ...words] = process.argv.slice(2);
const [address] = words;
const end = words.indexOf("--");
const program = words.slice(end + 1);
const after = (name) => words[words.indexOf(name) + 1];

const part = (terminal, name) => `${terminal}.${name}`;
/** The events so far, one line each. The tests write there too. */
const eventsOf = (folder) => `${folder}.events`;
const linesOf = (file) => (existsSync(file) ? readFileSync(file, "utf8").split("\n").filter(Boolean) : []);
const read = (terminal) => JSON.parse(readFileSync(terminal, "utf8"));

const isWindows = process.platform === "win32";

/** The end of a keeper also ends its commands to the core. One that writes just then must not leave half a file. */
function write(terminal, record) {
  // On Windows such a command goes on, and a file that somebody reads cannot always be replaced.
  if (isWindows) return writeFileSync(terminal, JSON.stringify(record));
  const next = part(terminal, "next");
  writeFileSync(next, JSON.stringify(record));
  renameSync(next, terminal);
}

function runs(number) {
  try {
    process.kill(number, 0);
    return true;
  } catch {
    return false;
  }
}

function pid(terminal) {
  const number = Number(readFileSync(part(terminal, "pid"), "utf8"));
  return runs(number) ? number : undefined;
}

function start(terminal, [file, ...rest]) {
  if (isWindows) return startOnWindows(terminal, [file, ...rest]);
  // Open in both directions, so that the program never sees the end of its keys.
  const keys = openSync(part(terminal, "keys"), "r+");
  const screen = openSync(part(terminal, "screen"), "a");
  // Without the environment of the host, as a Core that started long ago.
  const { PATH, HC_KEEPER_WRITE_MS } = process.env;
  const env = { PATH, HC_KEEPER_WRITE_MS, HC_TERMINAL_ID: terminal };
  const { cwd } = read(terminal);
  const child = spawn(file, rest, { cwd, detached: true, stdio: [keys, screen, screen], env });
  writeFileSync(part(terminal, "pid"), String(child.pid));
  child.unref();
}

/** A program there gets a console and its keys from `common/windows_core.rs`. */
function startOnWindows(terminal, program) {
  const { PATH, PATHEXT, SystemRoot, TEMP, USERPROFILE } = process.env;
  const env = { PATH, PATHEXT, SystemRoot, TEMP, USERPROFILE, HC_TERMINAL_ID: terminal };
  rmSync(part(terminal, "pid"), { force: true });
  const { cwd } = read(terminal);
  const words = ["--terminal", terminal, ...program];
  spawn(process.env.FAKE_CORE, words, { cwd, detached: true, stdio: "ignore", env }).unref();
  waitUntil(() => existsSync(part(terminal, "pid")));
}

/** Asks the program and everything that it started to end. */
function stop(terminal, number) {
  if (isWindows) writeFileSync(part(terminal, "stop"), "");
  else process.kill(-number, "SIGTERM");
}

/** A test that ended removed its files, so what this waits for may never come. */
const PATIENCE_MS = 30_000;

function waitUntil(isTrue) {
  const clock = new Int32Array(new SharedArrayBuffer(4));
  const end = Date.now() + PATIENCE_MS;
  while (!isTrue()) {
    if (Date.now() > end) throw new Error(`${command} ${address} waited too long`);
    Atomics.wait(clock, 0, 0, 10);
  }
}

/** A terminal of the user, from the command `run` or from `terminal.run`. */
function shell({ cwd, labels, keep = false, env = {} }, refuse) {
  if (!existsSync(cwd)) return refuse({ kind: "usage", message: `no folder ${cwd}` });
  const folder = readFileSync(`${cwd}/core`, "utf8");
  const terminal = join(folder, labels["circus.shell"].match(/"id":"([^"]+)"/)[1]);
  const record = { address: terminal, labels, state: "live", cwd, output: "$", keep, env, program };
  writeFileSync(terminal, JSON.stringify(record));
  tell(terminal, "created", record);
  return record;
}

function tell(terminal, type, data) {
  const event = { method: "event", params: { terminal, type, data } };
  appendFileSync(eventsOf(dirname(terminal)), `${JSON.stringify(event)}\n`);
}

const RUN_OPTIONS = ["--bg", "--no-parent", "--no-notify", "--rm", "--label", "--cwd", "--keep"];

const commands = {
  // The shell of the user has no program. Its folder is that of the events, because the test tells them there.
  run() {
    const refuse = (error) => {
      console.error(JSON.stringify({ error }));
      process.exit(2);
    };
    // As the core does: a mistake in a name must not pass here.
    const own = end < 0 ? words : words.slice(0, end);
    const unknown = own.find((word) => word.startsWith("--") && !RUN_OPTIONS.includes(word));
    if (unknown) refuse({ kind: "spawn_failed", message: `cannot start "${unknown}"` });
    if (after("--label").startsWith("circus.shell=")) {
      const [name, value] = after("--label").split(/=(.*)/s);
      console.log(JSON.stringify(shell({ cwd: after("--cwd"), labels: { [name]: value }, keep: words.includes("--keep") }, refuse)));
      return;
    }
    const folder = `${program[2]}-terminals`;
    mkdirSync(folder, { recursive: true });
    const terminal = join(folder, `t${readdirSync(folder).length}`);
    const [name, value] = after("--label").split("=");
    const labels = { [name]: value };
    writeFileSync(terminal, JSON.stringify({ labels, cwd: after("--cwd"), keep: words.includes("--keep") }));
    if (!isWindows) execFileSync("mkfifo", [part(terminal, "keys")]);
    start(terminal, program);
  },
  get() {
    if (!existsSync(address)) {
      console.error(JSON.stringify({ error: { kind: "not_found", message: "no terminal" } }));
      process.exit(3);
    }
    console.log(readFileSync(address, "utf8"));
  },
  keep() {
    const recovery = words.includes("--off") ? undefined : program;
    write(address, { ...read(address), recovery });
  },
  sleep() {
    const keeper = pid(address);
    // The signal goes to all programs of the terminal, and here the agent is the first to react.
    if (words.includes("--agent-first")) {
      execFileSync("pkill", ["-TERM", "-P", String(keeper)]);
      waitUntil(() => readFileSync(part(address, "screen"), "utf8").includes("state=working"));
    }
    stop(address, keeper);
    // Returns when the program is gone, as the core does.
    waitUntil(() => !pid(address));
  },
  wake() {
    if (!pid(address)) start(address, read(address).recovery);
  },
  // The command of an agent keeps its terminal. A test chooses what the core says to its end.
  read() {
    console.log(read(address).output);
  },
  kill(address = words[0]) {
    const { refusal, output } = read(address);
    if (refusal) {
      console.error(refusal);
      process.exit(1);
    }
    if (output) {
      tell(address, "finished", { reason: "killed", exit_code: null, finished_ms: 1_000 });
      return;
    }
    const running = pid(address);
    if (running) stop(address, running);
    for (const name of ["pid", "keys", "screen"]) rmSync(part(address, name), { force: true });
    rmSync(address);
  },
  rm() {
    rmSync(address);
    tell(address, "removed", {});
  },
  ls() {
    console.log("[]");
  },
  connect() {
    const { id, method, params } = JSON.parse(readFileSync(0, "utf8"));
    if (method === "terminal.run") {
      const answer = {};
      answer.result = shell(params, (error) => {
        answer.error = error;
      });
      console.log(JSON.stringify({ id, ...answer }));
      return;
    }
    if (method === "terminal.kill") {
      commands.kill(params.terminal);
      console.log(JSON.stringify({ id, result: {} }));
      return;
    }
    if (method === "terminal.hand_over") {
      const last = new Map();
      for (const line of linesOf(eventsOf(dirname(params.terminal)))) {
        const { terminal, type, data } = JSON.parse(line).params;
        if (type === "follow") last.set(terminal, data);
      }
      for (const [terminal, data] of last) {
        if (data.parent === params.terminal) tell(terminal, "follow", { ...data, parent: params.to });
      }
    }
    if (params.with_user === false) {
      const events = eventsOf(dirname(params.terminal));
      const { data } = linesOf(events)
        .map((line) => JSON.parse(line).params)
        .findLast((event) => event.terminal === params.terminal);
      tell(params.terminal, "follow", { ...data, with_user: false });
    }
    const answer = existsSync(params.terminal) ? { result: {} } : { error: "no terminal" };
    console.log(JSON.stringify({ id, ...answer }));
  },
  events() {
    // On Windows the program that runs this script stands between them.
    const test = Number(process.env.FAKE_CORE_PARENT ?? process.ppid);
    const isAlone = () => (isWindows ? !runs(test) || !runs(process.ppid) : process.ppid !== test);
    const isOurs = (name) => name.startsWith("circus-") && name.endsWith(`-${test}-terminals.events`);
    // Each host of the test writes its own file, so a new line is not always the last one of all.
    const told = new Map();
    console.log(JSON.stringify({ terminals: [] }));
    setInterval(() => {
      if (isAlone()) process.exit();
      for (const name of readdirSync(tmpdir()).filter(isOurs)) {
        const lines = linesOf(`${tmpdir()}/${name}`);
        for (const line of lines.slice(told.get(name))) console.log(line);
        told.set(name, lines.length);
      }
    }, 20);
  },
};
commands[command]();
