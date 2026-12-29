// The installer of the programs for the agents. tests/programs.rs runs this.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { download } from "../src/programs/install.mjs";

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

test("the installer and what it started end with the host", async () => {
  const installer = JSON.stringify(new URL("../src/programs/install.mjs", import.meta.url).href);
  const code = `import { endWithHost } from ${installer};
    import { spawn } from "node:child_process";
    endWithHost();
    console.log(spawn("sleep", ["60"]).pid);`;
  const child = spawn(process.execPath, ["--input-type=module", "--eval", code], { detached: true });
  const [printed] = await once(child.stdout, "data");
  child.stdin.end();
  // Also the program closed its output.
  await once(child, "close");
  assert.throws(() => process.kill(Number(printed), 0));
});
