// A small ACP v2 agent for the tests. The first argument selects its behavior.
import readline from 'node:readline';

const behavior = process.argv[2];
// Claude Code names its sessions with a UUID, and its transcripts too.
const session = /^[0-9a-f-]{36}$/.test(behavior) ? behavior : 's1';
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
const update = (update) => send({ method: 'session/update', params: { sessionId: session, update } });

let isOpen = false;
const answers = {
  'initialize': () => ({
    protocolVersion: behavior === 'version-1' ? 1 : 2,
    capabilities: { session: {} },
    info: { name: 'fake', version: '1.0.0' },
  }),
  'session/new': () => {
    isOpen = true;
    return { sessionId: session };
  },
  // Like Claude Code, it knows its limits only with a session.
  'quota/status': () => ({ pools: isOpen ? [{ poolId: 'plan', state: 'available', meters: [] }] : [] }),
  'session/prompt': () => {
    update({ sessionUpdate: 'agent_message_chunk', messageId: 'm1', content: { type: 'text', text: 'Hello' } });
    update({ sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'No message ID' } });
    return { messageId: 'u1' };
  },
};

let announced = {};
if (behavior === 'ignores-stop') setInterval(() => {}, 1000);

for await (const line of readline.createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line);
  if (answers[method]) send({ id, result: answers[method]() });
  // As the protocol wants it, only a client that announced suggestions gets them.
  if (behavior === 'suggests' && method === 'initialize') announced = params.capabilities.session ?? {};
  if (behavior === 'suggests' && method === 'session/prompt' && announced.promptSuggestions) {
    update({ sessionUpdate: 'prompt_suggestions_update', suggestions: [{ prompt: [{ type: 'text', text: 'Run the tests' }] }] });
  }
}
