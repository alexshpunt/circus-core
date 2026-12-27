// Runs in each Pi of Circus and passes on what the host sends to the extensions there.
// The host writes `/circus-switch` and `/circus-send` with JSON to the input of Pi.
const SWITCHES = Symbol.for('circus:switches');
const INSTRUCTIONS = Symbol.for('circus:instructions');
// The type of the stored entry that comes before a message of an extension.
const EXTENSION_MESSAGE = 'circus:extension-message';

export default function (pi) {
  // A reload of the extensions makes them forget their switch, and the host does not know of the reload.
  const switches = globalThis[SWITCHES] ??= new Map();
  const instructions = globalThis[INSTRUCTIONS] ??= new Map();
  pi.registerCommand('circus-switch', {
    description: 'Circus turned one of its extensions on or off',
    handler: async args => {
      const { name, on, instructions: text } = JSON.parse(args);
      switches.set(name, on);
      instructions.set(name, text);
      pi.events.emit('circus:switch', { name, on });
    },
  });
  pi.registerCommand('circus-send', {
    description: 'An extension of Circus sent data to its half in Pi',
    handler: async args => {
      const { name, type, data } = JSON.parse(args);
      pi.events.emit('circus:data', { name, type, data });
    },
  });
  pi.on('session_start', () => {
    for (const [name, on] of switches) pi.events.emit('circus:switch', { name, on });
  });
  // A section of its own keeps the rest of the prompt in the cache of the provider.
  pi.on('before_agent_start', ({ systemPromptOptions: options }) => {
    options.sections ??= {};
    for (const [name, on] of switches) {
      const section = `circus_${name}`;
      if (on && instructions.get(name)) options.sections[section] = instructions.get(name);
      else delete options.sections[section];
    }
  });
  // An extension can write in the name of the user. Pi tells this only when the text comes in, and the message can wait
  // in a queue after that. The session keeps the entry, so a replay knows it too.
  let fromExtensions = [];
  pi.on('input', ({ source, text }) => {
    if (source === 'extension') fromExtensions.push(text);
    // A text of an extension can be lost on its way. Then the same words of the user must not count as its message.
    else fromExtensions = fromExtensions.filter((other) => other !== text);
  });
  pi.on('message_start', ({ message }) => {
    if (message.role !== 'user') return;
    const index = fromExtensions.indexOf(textOf(message));
    if (index === -1) return;
    fromExtensions.splice(index, 1);
    pi.appendEntry(EXTENSION_MESSAGE, { timestamp: message.timestamp });
  });
}

const textOf = ({ content }) => typeof content === 'string' ? content : content.map(({ text = '' }) => text).join('');
