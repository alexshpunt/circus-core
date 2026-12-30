// Tells what the model of this Pi gets: the stored conversation with what the extensions changed in the last request.
// The bridge gives it each request. It keeps only the changes, and compares them again with the session for each report.
import { isDeepStrictEqual } from 'node:util';

// The sizes are those that Pi estimates for its own compaction: four characters for a token.
const IMAGE_CHARACTERS = 4800;
const FILE = /<project_instructions path="([^"]*)">\n([\s\S]*?)\n<\/project_instructions>\n*/g;
const SKILL = /[ \t]*<skill>\s*<name>([\s\S]*?)<\/name>[\s\S]*?<\/skill>\n*/g;
// Pi puts each tag of a section on a line of its own.
const TAG_LINE = /^<\/?[a-z][a-z0-9_-]*>$/gm;
const SIGNS = { quot: '"', apos: "'", lt: '<', gt: '>', amp: '&' };
const KINDS = ['prompt', 'tools', 'files', 'skills', 'talk', 'results'];
// Nobody can tell which extension wrote a text that has no type of its own.
const UNKNOWN = 'An extension';
// Pi selects the real model of a virtual one for each request.
const VIRTUAL = 'pi-virtual';

/** ours(message): how Circus itself changes a stored message for a request. */
export const createContext = ours => {
  // What the last request had in another way than the session: {prompt, talk}.
  let last = { prompt: [], talk: [] };
  return {
    /** messages: what the extensions made of the request. forced: a prompt that takes the place of the stored one. */
    onRequest(messages, { sessionManager }, forced) {
      const stored = sessionManager.buildSessionProjection();
      last = {
        prompt: changesOf(promptItems(stored.messages), promptItems(messages, forced)),
        talk: talkChanges(storedTalk(stored), messages.filter(isTalk), ours),
      };
    },
    /** {used, size, parts: [{kind, items: [{name, role, detail, tokens, text, requestOnly, source}]}]} */
    report(ctx) {
      const stored = ctx.sessionManager.buildSessionProjection();
      const { tokens = null, contextWindow = null } = ctx.getContextUsage() ?? {};
      // Pi declares these tools in the session, but leaves them out of each request.
      const hidden = new Set(ctx.getSystemPromptOptions().hiddenTools);
      const prompt = withChanges(promptItems(stored.messages), last.prompt)
        .filter(({ kind, name }) => kind !== 'tools' || !hidden.has(name));
      const items = [...prompt, ...talkItems(storedTalk(stored), last.talk, modelOf(ctx.model, stored.messages))];
      return { used: tokens, size: contextWindow, parts: partsOf(fitTo(tokens, items)) };
    },
  };
};

export const textOf = ({ content }) => typeof content === 'string' ? content : content.map(({ text = '' }) => text).join('');

const partsOf = items => KINDS.map(kind => ({
  kind,
  items: items.filter(item => item.kind === kind).map(({ kind, isCounted, ...item }) => item),
})).filter(({ items }) => items.length);

const itemOf = (kind, name, text, { images = 0, characters = text.length, ...more } = {}) =>
  ({ kind, name, tokens: (characters + images * IMAGE_CHARACTERS) / 4, text, ...more });
const isThere = ({ text, tokens }) => text || tokens;

// Later system messages change the first one: they add text, replace sections, and add and remove tools.
const promptItems = (messages, forced) => {
  const base = [], sections = new Map(), tools = new Map();
  for (const message of messages.filter(({ role }) => role === 'system')) {
    base.push(['Base prompt', textOf(message)]);
    for (const [name, text] of Object.entries(message.sections ?? {})) {
      if (text === null) sections.delete(name);
      else sections.set(name, text);
    }
    for (const { name } of message.toolsRemoved ?? []) tools.delete(name);
    for (const tool of message.toolsAdded ?? []) tools.set(tool.name, tool);
  }
  let texts = [...base, ...[...sections].map(([name, text]) => [name === 'preamble' ? 'Base prompt' : name, text])];
  if (forced !== undefined) texts = splitForced(forced, texts);
  return [...texts.flatMap(([name, text]) => promptTextItems(name, text)), ...[...tools.values()].map(toolItem)].filter(isThere);
};
// Most extensions that force a prompt add their text to the one of Pi. So the known sections stay, and the rest is theirs.
const splitForced = (forced, texts) => {
  let rest = forced;
  const take = text => {
    const start = text === undefined ? -1 : rest.indexOf(text);
    if (start === -1) return undefined;
    rest = rest.slice(0, start) + rest.slice(start + text.length);
    return text;
  };
  // The unchanged sections go first, so that a tag in their text cannot pass for a changed section.
  const same = texts.map(([name, text]) => [name, take(text)]);
  const found = same.map(([name, text]) => [name, text ?? take(taggedText(rest, name))]);
  return [...found.filter(([, text]) => text !== undefined), [UNKNOWN, rest]];
};
// Returns the section with its tags. The same tags inside it come in pairs.
const taggedText = (text, name) => {
  let start, depth = 0;
  for (const { 0: tag, index } of text.matchAll(TAG_LINE)) {
    if (tag === `<${name}>`) {
      start ??= index;
      depth++;
    } else if (tag === `</${name}>` && depth) {
      depth--;
      if (!depth) return text.slice(start, index + tag.length);
    }
  }
};
// The instruction files and the skills are parts of the prompt.
const promptTextItems = (name, text) => {
  const items = [];
  const rest = text.replace(FILE, (whole, path, content) => {
    items.push(itemOf('files', path, content));
    return '';
  }).replace(SKILL, (whole, skill) => {
    const detail = /<description>([\s\S]*?)<\/description>/.exec(whole)?.[1];
    items.push(itemOf('skills', skill, whole.trim(), {
      detail: detail?.replace(/&(quot|apos|lt|gt|amp);/g, (code, sign) => SIGNS[sign]),
    }));
    return '';
  });
  return [itemOf('prompt', name, rest.trim()), ...items];
};
const toolItem = tool => {
  const { name, description = '', parameters = {} } = tool;
  // The model gets the declaration without the spaces.
  const characters = JSON.stringify(tool).length;
  return itemOf('tools', name, `${description}\n\n${JSON.stringify(parameters, null, 2)}`, { characters, detail: description.slice(0, 200) });
};

// A change is {before, after} with two items. One of them is missing for an item that was added or removed.
const isSameItem = (one, other) =>
  one.kind === other.kind && one.name === other.name && one.text === other.text && one.tokens === other.tokens;
const changesOf = (stored, sent) => {
  const left = [...stored];
  const take = test => {
    const index = left.findIndex(test);
    return index === -1 ? undefined : left.splice(index, 1)[0];
  };
  const others = sent.filter(item => !take(before => isSameItem(before, item)));
  const changes = others.map(after => ({ before: take(({ kind, name }) => kind === after.kind && name === after.name), after }));
  return [...changes, ...left.map(before => ({ before }))];
};
const withChanges = (items, changes, source) => {
  const all = [...items];
  for (const { before, after } of changes) {
    const index = before ? all.findIndex(item => isSameItem(item, before)) : -1;
    if (index !== -1) all[index] = after ? { ...after, requestOnly: 'changed', source } : asRemoved(before);
    // Without its old text in the session, a change is of the past.
    else if (!before && !all.some(item => isSameItem(item, after))) all.push({ ...after, requestOnly: 'added' });
  }
  return all;
};
// The model did not get it, so it takes no space.
const asRemoved = item => ({ ...item, tokens: 0, isCounted: false, requestOnly: 'removed' });

// Pi sends no answer that failed or that the user stopped.
const isTalk = ({ role, stopReason }) => role !== 'system' && stopReason !== 'error' && stopReason !== 'aborted';
const storedTalk = ({ entries }) => entries.flatMap(({ sourceEntry, messages }) =>
  messages.filter(isTalk).map(message => ({ id: sourceEntry.id, message })));

const modelPart = ({ role, customType, content, summary, command, output }) => [role, customType, content, summary, command, output];
const contentKey = message => JSON.stringify(modelPart(message));
// The JSON is slow for pictures, and it is the same for objects of another class.
const isSameMessage = (one, other) => isDeepStrictEqual(modelPart(one), modelPart(other)) || contentKey(one) === contentKey(other);
const identityOf = ({ role, timestamp, toolCallId, customType }) => JSON.stringify([role, timestamp, toolCallId, customType]);

// Returns {id, before, after, source} for a message that was changed or, without `after`, removed, and {behind, after} for
// one that was added behind the stored entry with this ID.
const talkChanges = (stored, sent, ours) => {
  const pairs = new Map();
  let left = stored;
  // A copy keeps its time. The time of a live message can differ from the one of its entry, so the content finds the others.
  for (const keyOf of [identityOf, contentKey]) {
    const found = Map.groupBy(left, ({ message }) => keyOf(message));
    for (const message of sent) {
      const entry = pairs.has(message) ? undefined : found.get(keyOf(message))?.shift();
      if (entry) pairs.set(message, entry);
    }
    const taken = new Set(pairs.values());
    left = left.filter(entry => !taken.has(entry));
  }
  const changes = left.map(({ id, message }) => ({ id, before: message }));
  let behind;
  for (const after of sent) {
    const entry = pairs.get(after);
    if (!entry) {
      changes.push({ behind, after });
      continue;
    }
    behind = entry.id;
    const before = entry.message;
    if (isSameMessage(before, after)) continue;
    changes.push({ id: entry.id, before, after, source: isSameMessage(ours(before), after) ? 'Circus' : undefined });
  }
  return changes;
};

const talkItems = (stored, changes, model) => {
  const added = Map.groupBy(changes.filter(({ before }) => !before), ({ behind }) => behind);
  const changed = new Map(changes.filter(({ before }) => before).map(change => [change.id, change]));
  const calls = new Map();
  const itemsOf = message => messageItems(message, calls, model).filter(isThere);
  const addedBehind = id => (added.get(id) ?? []).flatMap(({ after }) => itemsOf(after)).map(asAdded);
  return [...addedBehind(undefined), ...stored.flatMap(({ id, message }) => {
    const { before, after, source } = changed.get(id) ?? {}, items = itemsOf(message);
    // The session can change the message after the request too.
    const isChanged = before && isSameMessage(before, message);
    const now = !isChanged ? items : after ? withChanges(items, changesOf(items, itemsOf(after)), source) : items.map(asRemoved);
    return [...now, ...addedBehind(id)];
  })];
};
// The user did not write it, and the model did not either.
const asAdded = ({ role, ...item }) => ({ ...item, name: role === 'user' || role === 'assistant' ? UNKNOWN : item.name, requestOnly: 'added' });

const messageItems = (message, calls, model) => {
  const { role, content } = message;
  const images = Array.isArray(content) ? content.filter(({ type }) => type === 'image').length : 0;
  if (role === 'user') return [itemOf('talk', role, textOf(message), { role, images })];
  if (role === 'custom') return [itemOf('talk', message.customType, textOf(message), { images })];
  if (role === 'compactionSummary' || role === 'branchSummary') return [itemOf('talk', role, message.summary, { role: 'summary' })];
  if (role === 'toolResult') {
    return [itemOf('results', message.toolName, textOf(message), { images, detail: calls.get(message.toolCallId) })];
  }
  if (role === 'bashExecution' && !message.excludeFromContext) {
    return [itemOf('results', 'bash', `${message.command}\n${message.output}`, { detail: message.command })];
  }
  return role === 'assistant' ? answerItems(message, calls, model) : [];
};
const answerItems = (message, calls, model) => {
  const { content } = message, thinking = thinkingItems(message, model);
  return [...thinking.filter(({ block }) => !block).map(({ item }) => item), ...content.flatMap(block => {
    if (block.type === 'text') return [itemOf('talk', 'assistant', block.text, { role: 'assistant' })];
    if (block.type === 'thinking') return thinking.filter(thought => thought.block === block).map(({ item }) => item);
    if (block.type !== 'toolCall') return [];
    const detail = Object.values(block.arguments ?? {}).find(value => typeof value === 'string')?.slice(0, 200);
    calls.set(block.id, detail);
    return [itemOf('talk', block.name, JSON.stringify(block.arguments ?? {}), { detail })];
  })];
};
// Returns {block, item} for the thinking that Pi sends again. A provider can hide it or give only a summary, but it counts
// the whole of it. The part that is not visible goes to the first block.
const thinkingItems = ({ content, usage, api, provider, model: id }, model) => {
  // Only the model that thought can read it.
  if (model && (provider !== model.provider || api !== model.api || id !== model.id)) return [];
  const blocks = content.filter(({ type, thinking, thinkingSignature, redacted }) =>
    type === 'thinking' && (thinking?.trim() || thinkingSignature || redacted));
  // Some providers put the hidden thinking into a call.
  if (!blocks.length && content.some(({ thoughtSignature }) => thoughtSignature)) blocks.push(undefined);
  const texts = blocks.map(block => block?.thinking ?? '');
  // With this protocol the count is what the thinking cost, and not what comes back to the model.
  const counted = api === 'openai-completions' ? 0 : usage?.reasoning ?? 0;
  const hidden = Math.max(0, counted - texts.join('').length / 4);
  return blocks.map((block, index) => {
    const item = itemOf('talk', 'thinking', texts[index], { role: 'thinking', isCounted: hidden > 0 });
    return { block, item: index ? item : { ...item, tokens: item.tokens + hidden } };
  });
};
const modelOf = (model, messages) => {
  if (model?.api !== VIRTUAL) return model;
  const answer = messages.findLast(message => message.role === 'assistant' && isTalk(message));
  return answer && { provider: answer.provider, api: answer.api, id: answer.model };
};

// The provider counts the whole context and the thinking. The other items share the rest by their estimates.
// Without a total, such as after a compaction, the estimates stay as they are.
const fitTo = (total, items) => {
  const sum = items => items.reduce((all, { tokens }) => all + tokens, 0);
  const all = sum(items), counted = sum(items.filter(({ isCounted }) => isCounted));
  // With too little room for the others, the model did not get all of the thinking again.
  const isExact = total !== null && total >= all && all > counted;
  const factor = total === null || !all ? 1 : isExact ? (total - counted) / (all - counted) : total / all;
  let before = 0;
  // The rounded sizes add up to the rounded total.
  return items.map(item => {
    const start = Math.round(before);
    before += item.tokens * (isExact && item.isCounted ? 1 : factor);
    return { ...item, tokens: Math.round(before) - start };
  });
};
