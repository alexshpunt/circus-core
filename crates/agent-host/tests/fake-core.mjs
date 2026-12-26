#!/usr/bin/env node
// Stands for `hc`. The address of a terminal is the path of its file, so the commands share nothing else.
import { execFileSync, spawn } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";

const [command, ...words] = process.argv.slice(2);
const [address] = words;
const end = words.indexOf("--");
const program = words.slice(end + 1);
const after = (name) => words[words.indexOf(name) + 1];

const part = (terminal, name) => `${terminal}.${name}`;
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
  kill() {
    const running = pid(address);
    if (running) process.kill(-running, "SIGTERM");
    for (const name of ["pid", "keys", "screen"]) rmSync(part(address, name));
    rmSync(address);
  },
  connect() {
    const { id, params } = JSON.parse(readFileSync(0, "utf8"));
    const answer = existsSync(params.terminal) ? { result: {} } : { error: "no terminal" };
    console.log(JSON.stringify({ id, ...answer }));
  },
};
commands[command]();
