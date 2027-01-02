// The installer of the programs for the agents. tests/programs.rs runs this.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout } from "node:timers/promises";

// The installer reads the home folder when it loads.
const home = mkdtempSync(join(tmpdir(), "circus-home-"));
process.env[process.platform === "win32" ? "USERPROFILE" : "HOME"] = home;
const { PROGRAMS, download, installChrome, removeOthers, tryAdapter, writeCommand } = await import("../src/programs/install.mjs");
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

test("the lists of an adapter have its version and a hash for each package, and no package runs a script", () => {
  for (const name of ["claude-agent-acp", "codex-acp"]) {
    const list = (file) => JSON.parse(readFileSync(new URL(`../src/programs/adapters/${name}/${file}`, import.meta.url), "utf8"));
    const wanted = list("package.json").dependencies[`@agentclientprotocol/${name}`];
    assert.equal(PROGRAMS[name].folder, `${name}-${wanted}`);
    const { "": _, ...packages } = list("package-lock.json").packages;
    assert.equal(packages[`node_modules/@agentclientprotocol/${name}`].version, wanted);
    for (const [place, { integrity, hasInstallScript }] of Object.entries(packages)) {
      assert.match(integrity ?? "", /^sha512-/, place);
      assert.ok(!hasInstallScript, place);
    }
  }
});

test("an adapter works only when it answers, and it is gone after the try", async (t) => {
  const folder = mkdtempSync(join(tmpdir(), "circus-install-"));
  t.after(() => rmSync(folder, { recursive: true }));
  const adapter = async (name, source) => {
    const script = join(folder, `${name}.mjs`);
    writeFileSync(script, source);
    const command = join(folder, process.platform === "win32" ? `${name}-command.mjs` : name);
    await writeCommand(command, { script });
    return command;
  };
  const answers = 'process.stdin.on("data", () => console.log(JSON.stringify({ id: 1, result: { protocolVersion: 1 } })));';
  await tryAdapter(await adapter("good", answers));
  await assert.rejects(tryAdapter(await adapter("bad", 'console.error("no space"); process.exit(1);')), /no space/);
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
    console.log(spawn(process.execPath, ["--eval", "setTimeout(() => {}, 60_000)"]).pid);`;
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

test("a command gives the program its settings and every word of the caller", async (t) => {
  const folder = mkdtempSync(join(tmpdir(), "circus Мои 'программы' "));
  t.after(() => rmSync(folder, { recursive: true }));
  const isWindows = process.platform === "win32";
  const fileOf = (name) => join(folder, isWindows ? `${name}.mjs` : name);
  const script = join(folder, "tool.js");
  const own = ["OWN", "GIVEN", "FROM", "LAST"];
  const code = `const { env, argv } = process;
    console.log(JSON.stringify([${JSON.stringify(own)}.map((name) => env[name]), argv.slice(2), env.PATH.endsWith("last")]));
    process.exitCode = 7;`;
  writeFileSync(script, code);
  await writeCommand(fileOf("inner"), {
    env: { OWN: "it's" },
    defaults: { GIVEN: ["no"], FROM: ["$OTHER", "no"], LAST: ["$NOTHING", "end"] },
    lastInPath: "last",
    script,
  });
  await writeCommand(fileOf("outer"), { start: fileOf("inner") });
  await writeCommand(fileOf("program"), { env: { OWN: "mine" }, start: process.execPath });

  const started = (name, words) => {
    const [file, first] = isWindows ? [process.execPath, [fileOf(name)]] : [fileOf(name), []];
    const env = { ...process.env, GIVEN: "caller", OTHER: "other" };
    const { status, stdout, stderr } = spawnSync(file, [...first, ...words], { env, encoding: "utf8" });
    assert.equal(status, 7, stderr);
    return JSON.parse(stdout);
  };
  const words = ["two\nlines", '"q" %PATH% $HOME', "", "Привет"];
  assert.deepEqual(started("outer", words), [["it's", "caller", "other", "end"], words, true]);
  assert.deepEqual(started("program", [script, ...words]), [["mine", "caller", null, null], words, false]);
});

// Windows keeps the files of a running program itself.
const needsShell = { skip: process.platform === "win32" };
test("an update removes the old version only when nothing of it runs", needsShell, async (t) => {
  const root = mkdtempSync(join(tmpdir(), "circus-install-"));
  t.after(() => rmSync(root, { recursive: true }));
  for (const folder of ["tool-1", "tool-2", "tool-3", "other-1"]) mkdirSync(join(root, folder));
  const script = join(root, "tool-1/main.js");
  writeFileSync(script, "console.log('runs'); setTimeout(() => {}, 60_000);");
  const child = spawn(process.execPath, [script]);
  await once(child.stdout, "data");
  const left = () => readdirSync(root).sort();

  await removeOthers(root, "tool-3");
  assert.deepEqual(left(), ["other-1", "tool-1", "tool-3"]);
  child.kill();
  await once(child, "close");
  await removeOthers(root, "tool-3");
  assert.deepEqual(left(), ["other-1", "tool-3"]);
});

// The stand-in for agent-browser is a script of the shell.
test("a Chrome that an interrupted install left is replaced, and one of the user stays", needsShell, async () => {
  const file = process.platform === "darwin" ? "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing" : "chrome";
  const chrome = join(home, ".agent-browser/browsers/chrome-1", file);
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
