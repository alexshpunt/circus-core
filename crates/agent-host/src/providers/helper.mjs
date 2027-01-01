// What the helpers of the logins have in common, see providers/mod.rs. A helper writes one JSON object a line:
// {"question": …} for the interface, and at last {"result": …} or {"error": "…"}. It reads {"value": "…"} a line
// for each question that takes an answer. When its input ends, the login is cancelled.
import { createInterface } from 'node:readline';

const write = message => process.stdout.write(`${JSON.stringify(message)}\n`);
// What a package prints must not stand between the lines of the helper.
console.log = console.info = console.debug = console.error;

const waiting = [];
const stop = new AbortController();
const input = createInterface({ input: process.stdin });
input.on('line', line => waiting.shift()?.resolve(JSON.parse(line).value));
input.on('close', () => {
  stop.abort();
  for (const { reject } of waiting.splice(0)) reject(new Error('Login cancelled'));
});

/** Asks the user and returns the answer. The signal ends a question that needs no answer any more. */
const ask = (question, signal) => new Promise((resolve, reject) => {
  const one = { resolve, reject };
  waiting.push(one);
  signal?.addEventListener('abort', () => {
    const at = waiting.indexOf(one);
    if (at >= 0) waiting.splice(at, 1);
    reject(new Error('Login cancelled'));
  }, { once: true });
  write({ question });
});

/** Runs the action of the arguments. */
async function run(action) {
  try {
    write({ result: (await action()) ?? {} });
  } catch (error) {
    write({ error: error instanceof Error ? error.message : String(error) });
  }
  // A server for the redirect of the browser can still listen.
  process.stdout.write('', () => process.exit(0));
}
