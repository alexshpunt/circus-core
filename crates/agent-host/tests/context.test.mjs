// What the bridge tells about the context of a Pi. tests/extensions.rs runs this.
import assert from "node:assert/strict";
import test from "node:test";
import { createContext } from "../src/extensions/circus-context.js";

const MODEL = { provider: "fake", api: "fake-api", id: "large" };

/** A session with these messages. Each one is an entry with its place as the ID. */
const sessionOf = (messages) => ({
  buildSessionProjection: () => ({
    messages: messages.filter(Boolean),
    // A gap in the list is an entry that is gone.
    entries: messages.flatMap((message, id) => message ? [{ sourceEntry: { id }, messages: [message] }] : []),
  }),
});

/** Returns the report about the stored messages after a request with the messages `sent`. */
function report(stored, { sent, later = stored, forced, hiddenTools, model, ...usage } = {}) {
  const context = createContext((message) => message);
  // Pi gives the extensions a copy.
  if (sent) context.onRequest(structuredClone(sent), { sessionManager: sessionOf(stored) }, forced);
  return context.report({
    model,
    sessionManager: sessionOf(later),
    getContextUsage: () => usage,
    getSystemPromptOptions: () => ({ hiddenTools }),
  });
}

/** The items of one kind as [name, text, requestOnly]. */
const itemsOf = ({ parts }, kind) =>
  (parts.find((part) => part.kind === kind)?.items ?? []).map(({ name, text, requestOnly }) => [name, text, requestOnly]);

const text = (words) => [{ type: "text", text: words }];
const FULL_CONTEXT = [
  {
    role: "system",
    content: "",
    sections: {
      preamble: "You help.",
      rules: "<rules>\nOld\n</rules>",
      project_context: '<project_context>\n\n<project_instructions path="/shop/AGENTS.md">\nUse tabs.\n</project_instructions>\n\n</project_context>',
      skills: "<skills>\n  <skill>\n    <name>fix</name>\n    <description>Use for &quot;bugs&quot;</description>\n  </skill>\n</skills>",
    },
    toolsAdded: [{ name: "read", description: "Read a file", parameters: { type: "object" } }, { name: "gone", description: "" }],
  },
  { role: "user", content: text("Look") },
  { role: "system", content: "", sections: { rules: "<rules>\nNew\n</rules>" }, toolsRemoved: [{ name: "gone" }] },
  { role: "assistant", content: [{ type: "thinking", thinking: "Hm" }, { type: "toolCall", id: "t1", name: "read", arguments: { path: "a.txt" } }] },
  { role: "toolResult", toolCallId: "t1", toolName: "read", content: [...text("Hello"), { type: "image" }] },
  { role: "bashExecution", command: "secret", output: "", excludeFromContext: true },
  { role: "assistant", content: text("Done") },
];

test("the context has its parts with their text, as the last system message left them", () => {
  const { parts } = report(FULL_CONTEXT, { tokens: 1000, contextWindow: 5000 });
  const seen = Object.fromEntries(parts.map(({ kind, items }) => [kind, items.map(({ name, text }) => [name, text])]));
  assert.deepEqual(seen.files, [["/shop/AGENTS.md", "Use tabs."]]);
  assert.equal(seen.skills[0][0], "fix");
  assert.equal(parts.find(({ kind }) => kind === "skills").items[0].detail, 'Use for "bugs"');
  assert.deepEqual(seen.tools.map(([name]) => name), ["read"]);
  assert.deepEqual(seen.prompt.slice(0, 2), [["Base prompt", "You help."], ["rules", "<rules>\nNew\n</rules>"]]);
  assert.deepEqual(seen.talk, [["user", "Look"], ["thinking", "Hm"], ["read", '{"path":"a.txt"}'], ["assistant", "Done"]]);
  assert.deepEqual(seen.results, [["read", "Hello"]]);
  const [result] = parts.find(({ kind }) => kind === "results").items;
  assert.equal(result.detail, "a.txt");
  // A picture counts, although it has no text.
  assert.ok(result.tokens > 500, String(result.tokens));
});

test("the sizes of the parts add up to the total that Pi knows", () => {
  const sum = ({ parts }) => parts.flatMap(({ items }) => items).reduce((all, { tokens }) => all + tokens, 0);
  for (const tokens of [7, 1000, 123_457]) {
    const told = report(FULL_CONTEXT, { tokens, contextWindow: 200_000 });
    assert.deepEqual([told.used, told.size, sum(told)], [tokens, 200_000, tokens]);
  }
  // Pi does not know the total between a compaction and the next answer.
  const told = report(FULL_CONTEXT, { tokens: null, contextWindow: 200_000 });
  assert.equal(told.used, null);
  assert.ok(sum(told) > 1000);
});

test("an empty session has no parts", () => {
  assert.deepEqual(report([], { tokens: 0, contextWindow: 9 }), { used: 0, size: 9, parts: [] });
});

test("a tool that Pi hides from the model is not there", () => {
  const names = (hiddenTools) => itemsOf(report(FULL_CONTEXT, { hiddenTools }), "tools").map(([name]) => name);
  assert.deepEqual(names(["other"]), ["read"]);
  assert.deepEqual(names(["read"]), []);
});

const user = (words, timestamp) => ({ role: "user", content: text(words), timestamp });
const answer = (content, more) => ({ role: "assistant", content, provider: MODEL.provider, api: MODEL.api, model: MODEL.id, ...more });
const thinkingOf = (message, more) =>
  report([user("Go", 1), message], { model: MODEL, tokens: null, ...more }).parts[0].items
    .filter(({ role }) => role === "thinking").map(({ text, tokens }) => [text, tokens]);

test("hidden thinking has the size that the provider counted, also next to scaled estimates", () => {
  const hidden = [{ type: "thinking", thinking: "", thinkingSignature: "secret" }, { type: "text", text: "Done" }];
  assert.deepEqual(thinkingOf(answer(hidden, { usage: { reasoning: 700 } })), [["", 700]]);
  assert.deepEqual(thinkingOf(answer(hidden, { usage: { reasoning: 700 } }), { tokens: 1000 }), [["", 700]]);
  const summary = [{ type: "thinking", thinking: "Four" }, { type: "thinking", thinking: "Five5678" }];
  assert.deepEqual(thinkingOf(answer(summary, { usage: { reasoning: 700 } })), [["Four", 698], ["Five5678", 2]]);
  assert.deepEqual(thinkingOf(answer(summary, { usage: { reasoning: 1 } })), [["Four", 1], ["Five5678", 2]], "all of it is visible");
  const inCall = [{ type: "toolCall", id: "t1", name: "read", arguments: {}, thoughtSignature: "secret" }];
  assert.deepEqual(thinkingOf(answer(inCall, { usage: { reasoning: 700 } })), [["", 700]]);
});

test("thinking that Pi does not send again is not there", () => {
  const signed = [{ type: "thinking", thinking: "Hm", thinkingSignature: "secret" }], usage = { reasoning: 700 };
  assert.deepEqual(thinkingOf(answer(signed, { usage, model: "small" })), []);
  assert.deepEqual(thinkingOf(answer([{ type: "thinking", thinking: " " }], { usage })), [], "nothing to send");
  assert.deepEqual(thinkingOf(answer(signed, { usage, stopReason: "aborted" })), []);
  // A virtual model goes on with the model of its last answer.
  assert.deepEqual(thinkingOf(answer(signed, { usage }), { model: { provider: "pi", api: "pi-virtual", id: "auto" } }), [["Hm", 700]]);
});

const TALK = [
  user("First", 1),
  { ...answer([{ type: "thinking", thinking: "Hm" }, { type: "text", text: "Old answer" }]), timestamp: 2 },
  user("Second", 3),
];

test("a text that was only in the last request, was changed there or was not there has a mark", () => {
  const [first, old, second] = TALK;
  const sent = [
    { role: "custom", customType: "weather", content: "Rain", timestamp: 9 },
    { ...first, content: text("First, but short") },
    { ...old, content: old.content.slice(1) },
    user("Stay kind", 10),
  ];
  const { parts } = report(TALK, { sent, tokens: null });
  assert.deepEqual(itemsOf({ parts }, "talk"), [
    ["weather", "Rain", "added"],
    ["user", "First, but short", "changed"],
    ["thinking", "Hm", "removed"],
    ["assistant", "Old answer", undefined],
    ["An extension", "Stay kind", "added"],
    ["user", "Second", "removed"],
  ]);
  assert.deepEqual(parts[0].items.filter(({ requestOnly }) => requestOnly === "removed").map(({ tokens }) => tokens), [0, 0]);
  assert.equal(parts[0].items[4].role, undefined, "the user did not write it");
});

test("a request that is the same as the session leaves no marks", () => {
  // The live message of an extension can have another time than its entry.
  const custom = { role: "custom", customType: "note", content: "Hello", timestamp: 4 };
  const failed = { ...answer(text("Half")), stopReason: "error", timestamp: 5 };
  const stored = [...FULL_CONTEXT, ...TALK, custom, failed];
  const sent = [...FULL_CONTEXT, ...TALK, { ...custom, timestamp: 6 }];
  assert.deepEqual(report(stored, { sent, tokens: 9000 }), report(stored, { tokens: 9000 }));
});

test("the changes of the last request end with the messages that they belong to", () => {
  const [first, old, second] = TALK, added = { role: "custom", customType: "weather", content: "Rain", timestamp: 9 };
  const sent = [first, old, { ...second, content: text("Changed") }, added];
  const next = answer(text("New answer"));
  assert.deepEqual(itemsOf(report(TALK, { sent, later: [...TALK, next] }), "talk").slice(-3), [
    ["user", "Changed", "changed"], ["weather", "Rain", "added"], ["assistant", "New answer", undefined],
  ]);
  const summary = { role: "compactionSummary", summary: "All of it" };
  assert.deepEqual(itemsOf(report(TALK, { sent, later: [, , , summary] }), "talk"), [["compactionSummary", "All of it", undefined]]);
  const edited = { ...second, content: text("Edited in the session") };
  assert.deepEqual(itemsOf(report(TALK, { sent, later: [first, old, edited] }), "talk")[3], ["user", "Edited in the session", undefined]);
});

test("the prompt and the tools of the last request have the same marks", () => {
  const [system, ...talk] = FULL_CONTEXT;
  const sections = { ...system.sections, rules: undefined, weather: "Rain" };
  sections.project_context = sections.project_context.replace("tabs", "spaces");
  const sent = [{ ...system, sections: JSON.parse(JSON.stringify(sections)), toolsAdded: [{ name: "read", description: "Read" }, { name: "own" }] }, ...talk.filter(({ role }) => role !== "system")];
  const seen = report(FULL_CONTEXT, { sent });
  assert.deepEqual(itemsOf(seen, "files"), [["/shop/AGENTS.md", "Use spaces.", "changed"]]);
  assert.deepEqual(itemsOf(seen, "tools").map(([name, , mark]) => [name, mark]), [["read", "changed"], ["own", "added"]]);
  const marked = itemsOf(seen, "prompt").filter(([, , mark]) => mark);
  assert.deepEqual(marked, [["rules", "<rules>\nNew\n</rules>", "removed"], ["weather", "Rain", "added"]]);
  assert.equal(itemsOf(seen, "skills")[0][2], undefined);
  assert.deepEqual(itemsOf(seen, "talk").filter(([, , mark]) => mark), []);
});

test("a prompt that an extension forces shows the text of the extension", () => {
  const texts = ["You help.", "<rules>\nNew\n</rules>", FULL_CONTEXT[0].sections.project_context, FULL_CONTEXT[0].sections.skills];
  const seen = report(FULL_CONTEXT, { sent: FULL_CONTEXT, forced: [...texts, "Stay kind."].join("\n\n") });
  assert.deepEqual(itemsOf(seen, "prompt").filter(([, , mark]) => mark), [["An extension", "Stay kind.", "added"]]);
  const same = report(FULL_CONTEXT, { sent: FULL_CONTEXT, forced: texts.join("\n\n") });
  assert.deepEqual(same, report(FULL_CONTEXT));
  const other = itemsOf(report(FULL_CONTEXT, { sent: FULL_CONTEXT, forced: "You paint." }), "prompt");
  assert.deepEqual(other.filter(([, , mark]) => mark !== "removed"), [["An extension", "You paint.", "added"]]);
});

test("a section that a forced prompt has with another text shows as changed", () => {
  const { project_context, skills } = FULL_CONTEXT[0].sections;
  const promptOf = (...texts) => itemsOf(report(FULL_CONTEXT, { sent: FULL_CONTEXT, forced: texts.join("\n\n") }), "prompt").filter(([, , mark]) => mark);
  const longer = "<rules>\nNew\nBe short.\n</rules>";
  assert.deepEqual(promptOf("You help.", longer, project_context, skills), [["rules", longer, "changed"]]);
  assert.deepEqual(promptOf("You help.", longer, project_context, "Stay kind."), [
    ["rules", longer, "changed"], ["skills", "<skills>\n</skills>", "removed"], ["An extension", "Stay kind.", "added"],
  ]);
});

test("the same tag inside a changed section, or one without an end, does not break the report", () => {
  const { project_context, skills } = FULL_CONTEXT[0].sections;
  const promptOf = (rules) => itemsOf(report(FULL_CONTEXT, { sent: FULL_CONTEXT, forced: ["You help.", rules, project_context, skills, "Stay kind."].join("\n\n") }), "prompt").filter(([, , mark]) => mark);
  for (const inside of ["<rules>\nInner\n</rules>", "Write <rules> or </rules> in the text."]) {
    const nested = `<rules>\nNew\n${inside}\nBe short.\n</rules>`;
    assert.deepEqual(promptOf(nested), [["rules", nested, "changed"], ["An extension", "Stay kind.", "added"]]);
  }
  const [removed, added, ...others] = promptOf("<rules>\nNew\nBe short.");
  assert.deepEqual(removed, ["rules", "<rules>\nNew\n</rules>", "removed"]);
  assert.deepEqual([added[0], added[2], others], ["An extension", "added", []]);
  assert.match(added[1], /^<rules>\nNew\nBe short\.\s+Stay kind\.$/);
});
