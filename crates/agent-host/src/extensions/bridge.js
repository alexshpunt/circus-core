// Runs in each Pi of Circus and passes on what the host sends to the extensions there.
// The host writes `/circus-switch`, `/circus-send`, `/circus-fork`, `/circus-rewind`, `/circus-context` and
// `/circus-limits` with JSON to the input of Pi.
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createContext, textOf } from './circus-context.js';
import { createLimits } from './circus-limits.js';
import { laterRecords } from './circus-records.js';

const SWITCHES = Symbol.for('circus:switches');
const INSTRUCTIONS = Symbol.for('circus:instructions');
// The type of the stored entry that comes before a message of an extension.
const EXTENSION_MESSAGE = 'circus:extension-message';
// The status line that tells the host which voice this Pi takes. The host does not show it.
const VOICE = 'circus:voice';
// The same for a model that a subscription pays.
const SUBSCRIPTION = 'circus:subscription';
// The same for the limits of the provider of the model.
const LIMITS = 'circus:limits';
// Whether the user wants them. Nothing asks a provider before the host says so.
const WANTS_LIMITS = Symbol.for('circus:wants-limits');
const MINUTE = 60_000;

const RECORDING = /^<voice-message path="([^"\r\n]+)\.wav"\/>$/gm;

export default function (pi, limitsOf = createLimits({ folder: join(dirname(fileURLToPath(import.meta.url)), 'limits') })) {
  // A reload of the extensions makes them forget their switch, and the host does not know of the reload.
  const switches = globalThis[SWITCHES] ??= new Map();
  const instructions = globalThis[INSTRUCTIONS] ??= new Map();
  let voice, ui, subscription;
  // The options of the prompt of this run. Extensions still change them when the bridge gets them.
  let options;
  const context = createContext(message => voice?.message !== true && message.role === 'user' ? withWords(message) : message);
  const tellVoice = () => ui?.setStatus(VOICE, voice?.message === true ? JSON.stringify({ message: true }) : undefined);
  const tellSubscription = ctx => {
    subscription = isOnSubscription(ctx);
    ui?.setStatus(SUBSCRIPTION, subscription ? 'true' : undefined);
  };
  let look = 0, lookedAt, told;
  const tellLimits = async (ctx, isAsked) => {
    if (!globalThis[WANTS_LIMITS]) return;
    const own = ++look;
    lookedAt = { provider: ctx.model?.provider, time: Date.now() };
    const limits = JSON.stringify(await limitsOf(ctx));
    // The model can change during the question.
    if (own !== look || !globalThis[WANTS_LIMITS] || (!isAsked && limits === told)) return;
    told = limits;
    ui?.setStatus(LIMITS, limits);
  };
  pi.registerCommand('circus-limits', {
    description: 'Circus shows the limits of the provider',
    handler: async (args, ctx) => {
      // Without `on`, the host only wants a new look.
      globalThis[WANTS_LIMITS] = JSON.parse(args).on ?? globalThis[WANTS_LIMITS];
      await tellLimits(ctx, true);
    },
  });
  // The work does not wait for the limits.
  pi.on('turn_end', (event, { model, modelRegistry }) => {
    if (lookedAt?.provider === model?.provider && Date.now() - lookedAt?.time < MINUTE) return;
    void tellLimits({ model, modelRegistry });
  });
  pi.registerCommand('circus-switch', {
    description: 'Circus turned one of its extensions on or off',
    handler: async (args, ctx) => {
      const { name, on, instructions: text } = JSON.parse(args);
      switches.set(name, on);
      instructions.set(name, text);
      pi.events.emit('circus:switch', { name, on });
      // A new host turns on all extensions again, and it does not know what this Pi said before.
      tellVoice();
      tellSubscription(ctx);
    },
  });
  pi.registerCommand('circus-send', {
    description: 'An extension of Circus sent data to its half in Pi',
    handler: async args => {
      const { name, type, data } = JSON.parse(args);
      pi.events.emit('circus:data', { name, type, data });
    },
  });
  pi.registerCommand('circus-fork', {
    description: 'Circus continues this session from an earlier answer in a new one',
    handler: async (args, ctx) => {
      const { entry } = JSON.parse(args);
      await ctx.fork(entry, { position: 'at' });
    },
  });
  pi.registerCommand('circus-rewind', {
    description: 'Circus continues this session from the place before a message of the user',
    handler: async (args, ctx) => {
      const { entry } = JSON.parse(args);
      // The host stops the work first, and Pi needs a moment for this.
      await ctx.waitForIdle();
      await ctx.navigateTree(entry, { summarize: false });
    },
  });
  pi.registerCommand('circus-context', {
    description: 'Circus shows what fills the context',
    handler: async (args, ctx) => {
      const { path } = JSON.parse(args);
      // Only the user may read the conversation.
      writeFileSync(path, JSON.stringify(context.report(ctx)), { flag: 'wx', mode: 0o600 });
    },
  });
  // An extension that gives recordings to the model says so with circus:voice, and says it again when that changes.
  pi.events.on('circus:voice', declared => {
    voice = declared;
    tellVoice();
  });
  pi.on('session_start', async (event, ctx) => {
    // In a terminal the user would see the line.
    if (ctx.mode === 'rpc') ui = ctx.ui;
    // Also without a voice: before a reload an extension could have one.
    tellVoice();
    tellSubscription(ctx);
    for (const [name, on] of switches) pi.events.emit('circus:switch', { name, on });
    if (process.platform === 'win32') useShellThatIsThere(pi, await shellsOfPi(ctx.cwd));
  });
  pi.on('model_select', ({ model }, { modelRegistry }) => {
    tellSubscription({ model, modelRegistry });
    void tellLimits({ model, modelRegistry });
  });
  // A model that does not hear gets the words of a recording. The session keeps the recording, for a model that hears.
  pi.on('context', ({ messages }) => {
    if (voice?.message === true) return;
    return { messages: messages.map(message => message.role === 'user' ? withWords(message) : message) };
  });
  // All changes of `context` are there. Other extensions run after the bridge, so it does not see what they do here.
  pi.on('context_with_system', ({ messages }, ctx) => context.onRequest(messages, ctx, options?.forceSystemPrompt));
  // A section of its own keeps the rest of the prompt in the cache of the provider.
  pi.on('before_agent_start', ({ systemPromptOptions }, ctx) => {
    options = systemPromptOptions;
    // The user can sign in or out between two messages.
    if (isOnSubscription(ctx) !== subscription) tellSubscription(ctx);
    options.sections ??= {};
    for (const [name, on] of switches) {
      const section = `circus_${name}`;
      if (on && instructions.get(name)) options.sections[section] = instructions.get(name);
      else delete options.sections[section];
    }
  });
  // Records of the memory that came later than their message. The host does not show them. The result of a call that another
  // tool made goes to that tool and not to the agent.
  pi.on('tool_result', async ({ content, parentToolCallId }, ctx) => {
    if (parentToolCallId) return;
    const text = await laterRecords('pi', ctx.sessionManager.getSessionId());
    if (text) return { content: [...content, { type: 'text', text }] };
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

// Pi knows which sign-ins are subscriptions. An API key can belong to a plan too, so without this sign-in nobody knows.
const isOnSubscription = ({ model, modelRegistry }) => !!model && modelRegistry.isUsingOAuth(model)
  && modelRegistry.getProvider(model.provider)?.auth?.oauth?.isSubscription === true;

const withWords = message => {
  const { content } = message;
  if (typeof content === 'string') return { ...message, content: toWords(content) };
  return { ...message, content: content.map(block => block.type === 'text' ? { ...block, text: toWords(block.text) } : block) };
};
const toWords = text => text.replace(RECORDING, (line, path) => {
  try {
    return readFileSync(`${path}.txt`, 'utf8');
  } catch {
    // Nobody made its text.
    return line;
  }
});

/** A Windows without Git has no Bash, and Pi leaves its tool for PowerShell off. Then the agent could run no command. */
export function useShellThatIsThere(pi, { hasBash, hasPowerShell }) {
  if (hasBash || !hasPowerShell) return;
  const active = pi.getActiveTools();
  // Without `bash` the user chose the tools, and an older Pi has no `powershell`.
  if (!active.includes('bash')) return;
  if (!pi.getAllTools().some(({ name }) => name === 'powershell')) return;
  const others = active.filter(name => name !== 'bash' && name !== 'powershell');
  pi.setActiveTools([...others, 'powershell']);
}

async function shellsOfPi(folder) {
  // Only an extension that runs in Pi can load this name. An older Pi has another one, and then its tools stay.
  const pi = await import('@earendil-works/pi-coding-agent').catch(() => ({}));
  const { SettingsManager, getPowerShellConfig, getShellConfig } = pi;
  const isThere = find => {
    try {
      return !!find();
    } catch {
      return false;
    }
  };
  // A shell that the user named stays, also when it is missing: Pi tells the reason then.
  const chosen = SettingsManager?.create(folder).getShellPath();
  return {
    hasBash: !!chosen || !getShellConfig || isThere(() => getShellConfig()),
    hasPowerShell: !!getPowerShellConfig && isThere(getPowerShellConfig),
  };
}
