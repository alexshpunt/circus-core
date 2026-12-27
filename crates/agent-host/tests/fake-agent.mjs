// A small ACP v2 agent for the tests. The first argument selects its behavior.
import readline from 'node:readline';

const behavior = process.argv[2];
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
const update = (update) => send({ method: 'session/update', params: { sessionId: 's1', update } });

const answers = {
  'initialize': () => ({
    protocolVersion: behavior === 'version-1' ? 1 : 2,
    capabilities: { session: {} },
    info: { name: 'fake', version: '1.0.0' },
  }),
  'session/new': () => ({ sessionId: 's1' }),
  'session/prompt': () => {
    update({ sessionUpdate: 'agent_message_chunk', messageId: 'm1', content: { type: 'text', text: 'Hello' } });
    update({ sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'No message ID' } });
    return { messageId: 'u1' };
  },
};

if (behavior === 'ignores-stop') setInterval(() => {}, 1000);

for await (const line of readline.createInterface({ input: process.stdin })) {
  const { id, method } = JSON.parse(line);
  if (answers[method]) send({ id, result: answers[method]() });
}
