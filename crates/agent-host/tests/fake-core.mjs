#!/usr/bin/env node
// Stands for `hc`. The address of a terminal is the path of its file, so the commands share nothing else.
import { execFileSync, spawn } from "node:child_process";
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname } from "node:path";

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

function pid(terminal) {
  const number = Number(readFileSync(part(terminal, "pid"), "utf8"));
  try {
    process.kill(number, 0);
    return number;
  } catch {
    return undefined;
  }
}

function start(terminal, [file, ...rest]) {
  // Open in both directions, so that the program never sees the end of its keys.
  const keys = openSync(part(terminal, "keys"), "r+");
  const screen = openSync(part(terminal, "screen"), "a");
  // Without the environment of the host, as a Core that started long ago.
  const env = { PATH: process.env.PATH, HC_TERMINAL_ID: terminal };
  const { cwd } = read(terminal);
  const child = spawn(file, rest, { cwd, detached: true, stdio: [keys, screen, screen], env });
  writeFileSync(part(terminal, "pid"), String(child.pid));
  child.unref();
}

const commands = {
  run() {
    const folder = `${program[2]}-terminals`;
    mkdirSync(folder, { recursive: true });
    const terminal = `${folder}/t${readdirSync(folder).length}`;
    const [name, value] = after("--label").split("=");
    const labels = { [name]: value };
    writeFileSync(terminal, JSON.stringify({ labels, cwd: after("--cwd"), keep: words.includes("--keep") }));
    execFileSync("mkfifo", [part(terminal, "keys")]);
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
    writeFileSync(address, JSON.stringify({ ...read(address), recovery }));
  },
  sleep() {
    process.kill(-pid(address), "SIGTERM");
    // Returns when the program is gone, as the core does.
    const clock = new Int32Array(new SharedArrayBuffer(4));
    while (pid(address)) Atomics.wait(clock, 0, 0, 10);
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
      const data = { reason: "killed", exit_code: null, finished_ms: 1_000 };
      const event = { terminal: address, type: "finished", data };
      appendFileSync(eventsOf(dirname(address)), `${JSON.stringify({ method: "event", params: event })}\n`);
      return;
    }
    const running = pid(address);
    if (running) process.kill(-running, "SIGTERM");
    for (const name of ["pid", "keys", "screen"]) rmSync(part(address, name));
    rmSync(address);
  },
  connect() {
    const { id, method, params } = JSON.parse(readFileSync(0, "utf8"));
    if (method === "terminal.kill") {
      commands.kill(params.terminal);
      console.log(JSON.stringify({ id, result: {} }));
      return;
    }
    if (params.with_user === false) {
      const events = eventsOf(dirname(params.terminal));
      const { data } = linesOf(events)
        .map((line) => JSON.parse(line).params)
        .findLast((event) => event.terminal === params.terminal);
      const event = { terminal: params.terminal, type: "follow", data: { ...data, with_user: false } };
      appendFileSync(events, `${JSON.stringify({ method: "event", params: event })}\n`);
    }
    const answer = existsSync(params.terminal) ? { result: {} } : { error: "no terminal" };
    console.log(JSON.stringify({ id, ...answer }));
  },
  events() {
    const test = process.ppid;
    const isOurs = (name) => name.startsWith("circus-") && name.endsWith(`-${test}-terminals.events`);
    // Each host of the test writes its own file, so a new line is not always the last one of all.
    const told = new Map();
    console.log(JSON.stringify({ terminals: [] }));
    setInterval(() => {
      if (process.ppid !== test) process.exit();
      for (const name of readdirSync(tmpdir()).filter(isOurs)) {
        const lines = linesOf(`${tmpdir()}/${name}`);
        for (const line of lines.slice(told.get(name))) console.log(line);
        told.set(name, lines.length);
      }
    }, 20);
  },
};
commands[command]();
