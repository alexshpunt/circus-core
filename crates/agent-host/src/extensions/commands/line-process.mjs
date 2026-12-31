// A Node.js that an extension starts for heavy work, such as a model. It starts with the first question and ends after a
// time without one, so that it takes no memory at rest. Both sides speak in lines of JSON.
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";

import { refusal } from "./json-files.mjs";

const REST_MS = 5 * 60_000;

/**
 * @param {string} script
 * @param {{ args?: string[], restMs?: number }} [options]
 */
export function createLineProcess(script, { args = [], restMs = REST_MS } = {}) {
  let current;

  function start() {
    const child = spawn(process.execPath, [script, ...args], { stdio: ["pipe", "pipe", "inherit"], windowsHide: true });
    const started = { child, open: new Map(), lastId: 0, rest: undefined };
    const end = (message) => {
      if (current === started) current = undefined;
      clearTimeout(started.rest);
      for (const { reject } of started.open.values()) reject(refusal("unavailable", message));
      started.open.clear();
    };
    child.on("error", (error) => end(`Node.js did not start: ${error.message}`));
    child.on("close", (code) => end(`the process ended with code ${code}`));
    child.stdin.on("error", () => {});
    createInterface({ input: child.stdout }).on("line", (line) => {
      const { id, result, error } = JSON.parse(line);
      const question = started.open.get(id);
      if (!question) return;
      if (error) question.reject(refusal(error.kind ?? "unavailable", error.message, error.hint));
      else question.resolve(result);
    });
    return started;
  }

  // A question that comes while the old process ends goes to a new one.
  function rest(started) {
    if (current === started) current = undefined;
    started.child.stdin.end();
  }

  return {
    /**
     * @param {object} question
     * @param {AbortSignal} [signal]
     * @returns {Promise<any>}
     */
    async ask(question, signal) {
      signal?.throwIfAborted();
      const process = (current ??= start());
      const { child, open } = process;
      clearTimeout(process.rest);
      const id = ++process.lastId;
      const { promise, resolve, reject } = Promise.withResolvers();
      const stop = () => {
        child.stdin.write(`${JSON.stringify({ id, cancel: true })}\n`);
        reject(signal.reason);
      };
      open.set(id, { resolve, reject });
      signal?.addEventListener("abort", stop, { once: true });
      child.stdin.write(`${JSON.stringify({ ...question, id })}\n`);
      try {
        return await promise;
      } finally {
        signal?.removeEventListener("abort", stop);
        open.delete(id);
        if (!open.size && current === process) process.rest = setTimeout(rest, restMs, process);
      }
    },
    /** The next question starts it again. */
    end() {
      if (current) rest(current);
    },
  };
}

/**
 * The other side: answers each question until the input ends.
 * @param {(question: any, signal: AbortSignal) => Promise<unknown>} answer
 */
export function answerLines(answer) {
  const print = process.stdout.write.bind(process.stdout);
  // What a library prints must not look like an answer.
  process.stdout.write = process.stderr.write.bind(process.stderr);
  const running = new Map();
  createInterface({ input: process.stdin })
    .on("line", async (line) => {
      const { id, cancel, ...question } = JSON.parse(line);
      if (cancel) return running.get(id)?.abort();
      const stop = new AbortController();
      running.set(id, stop);
      try {
        print(`${JSON.stringify({ id, result: (await answer(question, stop.signal)) ?? null })}\n`);
      } catch (error) {
        const { kind, message, hint } = error;
        print(`${JSON.stringify({ id, error: { kind, message: message || String(error), hint } })}\n`);
      } finally {
        running.delete(id);
      }
    })
    .on("close", () => process.exit(0));
}
