// The installer of the programs for the agents. tests/programs.rs runs this.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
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
