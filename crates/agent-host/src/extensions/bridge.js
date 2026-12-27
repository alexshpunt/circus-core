// Runs in each Pi of Circus and passes on what the host sends to the extensions there.
// The host writes `/circus-switch` and `/circus-send` with JSON to the input of Pi.
const SWITCHES = Symbol.for('circus:switches');
const INSTRUCTIONS = Symbol.for('circus:instructions');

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
}
