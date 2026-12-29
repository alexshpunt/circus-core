// The installer of the programs for the agents. tests/programs.rs runs this.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout } from "node:timers/promises";

// The installer reads the home folder when it loads.
const home = mkdtempSync(join(tmpdir(), "circus-home-"));
process.env.HOME = home;
const { download, installChrome } = await import("../src/programs/install.mjs");
test.after(() => rmSync(home, { recursive: true }));

test("a file with another checksum does not stay, and a good one is not downloaded again", async (t) => {
  const folder = mkdtempSync(join(tmpdir(), "circus-install-"));
  t.after(() => rmSync(folder, { recursive: true }));
  let requests = 0;
  const server = createServer((_, response) => {
    requests++;
    response.end("program");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  const url = `http://127.0.0.1:${server.address().port}/program.tgz`;

  await assert.rejects(download({ url, sha256: "0".repeat(64) }, folder));
  assert.equal(existsSync(join(folder, "program.tgz")), false);

  const good = { url, sha256: createHash("sha256").update("program").digest("hex") };
  assert.equal(readFileSync(await download(good, folder), "utf8"), "program");
  await download(good, folder);
  assert.equal(requests, 2);
});

test("a server that fails for a moment does not stop an install, and a missing file does at once", async (t) => {
  const folder = mkdtempSync(join(tmpdir(), "circus-install-"));
  t.after(() => rmSync(folder, { recursive: true }));
  const seen = [];
  const server = createServer((request, response) => {
    seen.push(request.url);
    if (request.url === "/missing") return response.writeHead(404).end();
    if (seen.length === 1) return response.writeHead(503).end();
    if (seen.length === 2) return request.socket.destroy();
    response.end("program");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  const sha256 = createHash("sha256").update("program").digest("hex");
  const file = (name) => ({ url: `http://127.0.0.1:${server.address().port}/${name}`, sha256 });

  assert.equal(readFileSync(await download(file("program"), folder, 1), "utf8"), "program");
  await assert.rejects(download(file("missing"), folder, 1), /HTTP 404/);
  assert.deepEqual(seen, ["/program", "/program", "/program", "/missing"]);
});

test("the installer and what it started end with the host", async () => {
  const installer = JSON.stringify(new URL("../src/programs/install.mjs", import.meta.url).href);
  const code = `import { endWithHost } from ${installer};
    import { spawn } from "node:child_process";
    endWithHost();
    console.log(spawn("sleep", ["60"]).pid);`;
  const child = spawn(process.execPath, ["--input-type=module", "--eval", code], { detached: true });
  const [printed] = await once(child.stdout, "data");
  child.stdin.end();
  await once(child, "close");
  // The program has an output of its own, so it can be there for a moment after the installer.
  const isThere = () => {
    try {
      return process.kill(Number(printed), 0);
    } catch {
      return false;
    }
  };
  for (let left = 100; isThere() && left; left--) await setTimeout(50);
  assert.equal(isThere(), false);
});

test("a Chrome that an interrupted install left is replaced, and one of the user stays", async () => {
  const chrome = join(home, ".agent-browser/browsers/chrome-1/chrome");
  const unpack = (text) => {
    mkdirSync(join(chrome, ".."), { recursive: true });
    writeFileSync(chrome, text);
  };
  // Like agent-browser, it does nothing if the file is there.
  const program = join(home, "agent-browser");
  const script = `[ -e '${chrome}' ] || { mkdir -p '${join(chrome, "..")}'; printf new > '${chrome}'; }`;
  writeFileSync(program, `#!/bin/sh\n${script}\n`, { mode: 0o755 });

  unpack("own");
  await installChrome(program, home);
  assert.equal(readFileSync(chrome, "utf8"), "own");

  unpack("half");
  const other = join(home, ".agent-browser/browsers/other");
  mkdirSync(other);
  writeFileSync(join(home, "chrome-begun"), "other");
  await installChrome(program, home);
  assert.equal(readFileSync(chrome, "utf8"), "new");
  assert.equal(existsSync(join(home, "chrome-begun")), false);
  assert.equal(existsSync(other), true);
});
