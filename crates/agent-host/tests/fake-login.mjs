// A small ACP v2 agent without an account. As in Claude Code, one login is a command of the agent, and as in Codex, the
// other one is a request with a key. The first argument is the folder for the traces of the login.
import { spawn } from 'node:child_process';
import { appendFileSync } from 'node:fs';
import { join } from 'node:path';
import readline from 'node:readline';

const [folder, command, outcome] = process.argv.slice(2);
const trace = (text) => appendFileSync(join(folder, 'traces'), text + '\n');

if (command === 'login') {
  console.log('https://login.example/secret-address');
  // The page of the login waits in a process of its own.
  const page = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' });
  trace(`${outcome} ${process.env.LOGIN_PLACE} ${page.pid}`);
  if (outcome !== 'waits') {
    page.kill();
    process.exit(outcome === 'works' ? 0 : 3);
  }
} else {
  const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
  const method = (methodId, args) => ({
    type: 'terminal', methodId, name: methodId, args, env: [{ name: 'LOGIN_PLACE', value: 'browser' }],
  });
  const answers = {
    'initialize': ({ capabilities }) => ({
      protocolVersion: 2,
      capabilities: { session: {}, auth: { status: {} } },
      info: { name: 'fake', version: '1.0.0' },
      authMethods: [
        { type: 'agent', methodId: 'key', name: 'Key' },
        ...(capabilities.auth?.terminal ? ['works', 'fails', 'waits'].map((name) => method(name, ['login', name])) : []),
      ],
    }),
    'auth/login': ({ _meta }) => {
      trace(`key ${_meta['api-key'].apiKey.length}`);
      return {};
    },
  };
  for await (const line of readline.createInterface({ input: process.stdin })) {
    const { id, method, params } = JSON.parse(line);
    if (answers[method]) send({ id, result: answers[method](params) });
  }
}
