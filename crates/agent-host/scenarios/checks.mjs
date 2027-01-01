// What the scenarios with `circus` check and wait for.
export const pause = (seconds) => new Promise((resolve) => setTimeout(resolve, seconds * 1000));

export async function until(what, isTrue, seconds) {
  for (const end = Date.now() + seconds * 1000; Date.now() < end; await pause(0.1)) if (await isTrue()) return;
  throw new Error(`Not ${what} after ${seconds} s`);
}

export function equal(actual, expected) {
  if (actual !== expected) throw new Error(`${JSON.stringify(actual)} instead of ${JSON.stringify(expected)}`);
}

export function includes(whole, part) {
  if (!whole.includes(part)) throw new Error(`No ${JSON.stringify(part)} in ${JSON.stringify(whole)}`);
}
