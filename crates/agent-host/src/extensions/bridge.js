// Runs in each Pi of Circus and passes on what the host sends to the extensions there.
// The host writes `/circus-switch` and `/circus-send` with JSON to the input of Pi.
const SWITCHES = Symbol.for('circus:switches');

export default function (pi) {
  // A reload of the extensions makes them forget their switch, and the host does not know of the reload.
  const switches = globalThis[SWITCHES] ??= new Map();
  pi.registerCommand('circus-switch', {
    description: 'Circus turned one of its extensions on or off',
    handler: async args => {
      const { name, on } = JSON.parse(args);
      switches.set(name, on);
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
}
