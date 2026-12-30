// A language server that finds an error only seconds after the edit, as a real one does in a large project:
// each line of a file *.slow with the word "broken" is an error.
const DELAY_MS = 6_000;
const timers = new Map();
let input = Buffer.alloc(0);

function send(message) {
  const body = JSON.stringify({ jsonrpc: "2.0", ...message });
  process.stdout.write("Content-Length: " + Buffer.byteLength(body) + "\r\n\r\n" + body);
}

function check(uri, text) {
  clearTimeout(timers.get(uri));
  const diagnostics = text.split("\n").flatMap((words, line) => {
    if (!words.includes("broken")) return [];
    const range = { start: { line, character: 0 }, end: { line, character: words.length } };
    return { range, severity: 1, source: "slow", message: "The word broken is an error: code " + (40 + 2) };
  });
  const tell = () => send({ method: "textDocument/publishDiagnostics", params: { uri, diagnostics } });
  timers.set(uri, setTimeout(tell, DELAY_MS));
}

function take({ id, method, params }) {
  if (method === "initialize") send({ id, result: { capabilities: { textDocumentSync: 1 } } });
  else if (method === "textDocument/didOpen") check(params.textDocument.uri, params.textDocument.text);
  else if (method === "textDocument/didChange") check(params.textDocument.uri, params.contentChanges.at(-1).text);
  else if (method === "exit") process.exit();
  else if (id !== undefined && method) send({ id, result: null });
}

process.stdin.on("data", (chunk) => {
  input = Buffer.concat([input, chunk]);
  for (;;) {
    const end = input.indexOf("\r\n\r\n");
    const length = Number(/Content-Length: (\d+)/i.exec(input.subarray(0, end))?.[1]);
    if (end < 0 || input.length < end + 4 + length) return;
    const body = input.subarray(end + 4, end + 4 + length);
    input = input.subarray(end + 4 + length);
    take(JSON.parse(body));
  }
});
process.stdin.on("end", () => process.exit());
