// Asks the decision models of the installed Pi, with the logins that the user has there. Pi has no command for this, so
// the script uses its package. A process of its own, because Pi takes over 100 MB.
import { existsSync, readFileSync, realpathSync } from "node:fs";
import { delimiter, dirname, join } from "node:path";
import { pathToFileURL } from "node:url";

import { refusal } from "./json-files.mjs";
import { answerLines } from "./line-process.mjs";

const IS_WINDOWS = process.platform === "win32";
/** Pi fails the whole request when the model refuses one question, and names it only in this text. */
const REFUSED = /refused to answer (\w+)$/u;

let runtime;
const start = async () => {
  const folder = join(findPackage(), "dist");
  // The whole package has the interface of Pi too, and takes twice the time and 50 MB more.
  const alone = join(folder, "core/model-runtime.js");
  const { ModelRuntime } = await import(pathToFileURL(existsSync(alone) ? alone : join(folder, "index.js")).href);
  return ModelRuntime.create();
};

answerLines(async ({ list, model, state, questions }, signal) => {
  runtime ??= start().catch((error) => {
    // The next question tries it again.
    runtime = undefined;
    throw error;
  });
  const models = await runtime;
  const known = await models.getAvailableOfType("classifier");
  if (list) return known.map(({ provider, id, name }) => ({ provider, id, name }));
  const chosen = known.find(({ provider, id }) => `${provider}/${id}` === model);
  if (!chosen) throw refusal("not_ready", `Pi has no login for ${model}`, "log in with /login in Pi");
  return decide(models, chosen, state, questions, signal);
});

/** Without the questions that the model refused. */
async function decide(models, model, state, questions, signal) {
  const open = Object.entries(questions).map(([name, question]) => [name, { type: "bool", ...question }]);
  while (open.length) {
    const told = await models.classify(model, { state, questions: Object.fromEntries(open) }, { signal });
    if (told.stopReason === "stop") {
      return Object.fromEntries(open.map(([name]) => [name, told.answers[name]?.probability]));
    }
    const refused = REFUSED.exec(told.errorMessage ?? "")?.[1];
    const at = open.findIndex(([name]) => name === refused);
    if (at < 0) throw refusal("service_failed", told.errorMessage || `${model.name} gave no decision`);
    open.splice(at, 1);
  }
  return {};
}

/** On Windows npm writes a script that starts the program, and no link to it. */
function programIn(folder) {
  if (!IS_WINDOWS) return join(folder, "pi");
  const script = join(folder, "pi.cmd");
  const inner = existsSync(script) && /"%(?:~dp0|dp0%)\\?([^"]+\.[cm]?js)"/.exec(readFileSync(script, "utf8"))?.[1];
  return inner ? join(folder, inner) : script;
}

function findPackage() {
  const program = process.env.PATH.split(delimiter).map(programIn).find(existsSync);
  if (!program) throw refusal("not_ready", "Pi is not installed");
  let folder = dirname(realpathSync(program));
  while (!existsSync(join(folder, "package.json"))) {
    if (folder === dirname(folder)) throw refusal("not_ready", `${program} is not in a package`);
    folder = dirname(folder);
  }
  return folder;
}
