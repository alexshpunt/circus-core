// `circus websearch` and the services behind it: the user chooses one and gives it a key. The page Web search in Settings of
// the app uses the same commands.
import { homedir } from "node:os";
import { join } from "node:path";

import { readJson, refusal, writeJson } from "../../json-files.mjs";
import { installed } from "../programs/core.ts";

type Command = { description: string; options?: Record<string, { value?: string; description: string }>; run(facts: any): Promise<{ text: string; json: unknown }> };
type Core = {
  addCommand(usage: string, command: Command): void;
  addProgram(name: string, program: { description: string; start(): Promise<{ file: string; env: Record<string, string> }> }): void;
  keys: { get(service: string): Promise<string | undefined>; set(service: string, key?: string): Promise<void> };
};
type Service = {
  id: string;
  name: string;
  about: string;
  hasPictures?: boolean;
  /** Where the user gets a key, and where the account shows its money. */
  keyPage: string;
  billing: string;
  /** A request that costs nothing. The service refuses its content, but only after it accepted the key. */
  check: { url: string; header: string; body?: object };
  /** Not each service tells what is left. */
  left?(answer: any): string;
};
type Settings = { service?: string };

const file = () => join(homedir(), ".circus", "websearch.json");
const PATIENCE_MS = 15_000;
const WHERE = "the user adds a key in Circus: Settings → Web search";
const number = (value: number) => value.toLocaleString("en-US");

/** The IDs are those of websearch-axi. */
const SERVICES: Service[] = [
  {
    id: "serper",
    name: "Serper",
    about: "The results of Google. Pages, pictures and pictures that look alike.",
    hasPictures: true,
    keyPage: "https://serper.dev/api-keys",
    billing: "https://serper.dev/billing",
    check: { url: "https://google.serper.dev/account", header: "x-api-key" },
    left: ({ balance }) => `${number(balance)} credits left.`,
  },
  {
    id: "brave",
    name: "Brave",
    about: "An index of its own. Pages and pictures.",
    hasPictures: true,
    keyPage: "https://api-dashboard.search.brave.com/app/keys",
    billing: "https://api-dashboard.search.brave.com",
    check: { url: "https://api.search.brave.com/res/v1/web/search", header: "x-subscription-token" },
  },
  {
    id: "tavily",
    name: "Tavily",
    about: "Made for agents, with longer texts. Pages only, up to 20 for a search.",
    keyPage: "https://app.tavily.com",
    billing: "https://app.tavily.com",
    check: { url: "https://api.tavily.com/usage", header: "authorization" },
    left({ account: { plan_limit: limit, plan_usage: used } }) {
      return `${number(Math.max(0, limit - used))} of ${number(limit)} credits left this month.`;
    },
  },
  {
    id: "exa",
    name: "Exa",
    about: "Finds pages by their meaning, with longer texts. Pages only.",
    keyPage: "https://dashboard.exa.ai/api-keys",
    billing: "https://dashboard.exa.ai/billing",
    check: { url: "https://api.exa.ai/search", header: "x-api-key", body: {} },
  },
  {
    id: "parallel",
    name: "Parallel",
    about: "Made for agents, with longer texts. Pages only.",
    keyPage: "https://platform.parallel.ai",
    billing: "https://platform.parallel.ai/settings?tab=billing",
    check: { url: "https://api.parallel.ai/v1/search", header: "x-api-key", body: {} },
  },
];

function serviceOf(id: string) {
  const service = SERVICES.find((service) => service.id === id);
  if (service) return service;
  throw refusal("not_found", `there is no service ${id}`, `use one of ${SERVICES.map(({ id }) => id).join(", ")}`);
}

/** Asks the service whether it knows the key. Resolves with its answer, which can tell what is left. */
async function check({ name, check: { url, header, body } }: Service, key: string) {
  const answer = await fetch(url, {
    method: body ? "POST" : "GET",
    headers: { [header]: header === "authorization" ? `Bearer ${key}` : key, ...(body && { "content-type": "application/json" }) },
    body: body && JSON.stringify(body),
    signal: AbortSignal.timeout(PATIENCE_MS),
    // The key must not go to another address.
    redirect: "error",
  }).catch(() => {
    throw refusal("no_network", `${name} does not answer. Is there a network?`);
  });
  const told: any = await answer.json().catch(() => ({}));
  // Brave answers with the same status to a wrong key and to a search without words.
  if ([401, 403].includes(answer.status) || told.error?.code === "SUBSCRIPTION_TOKEN_INVALID") {
    throw refusal("bad_key", `${name} does not accept this key.`);
  }
  if (!answer.ok && ![400, 422].includes(answer.status)) {
    throw refusal("service_failed", `${name} answered with the error ${answer.status}.`);
  }
  return told;
}

export default function websearch(core: Core) {
  /** The services with a key. The one that searches is the first. */
  async function ready() {
    const { service: chosen }: Settings = await readJson(file(), {});
    const keys = await Promise.all(SERVICES.map(async (service) => ({ service, key: await core.keys.get(service.id) })));
    const found = keys.filter((one): one is { service: Service; key: string } => Boolean(one.key));
    return found.sort((one, other) => Number(other.service.id === chosen) - Number(one.service.id === chosen));
  }
  async function show() {
    const there = await ready();
    const used = there[0]?.service;
    const services = SERVICES.map(({ id, name, about, keyPage, hasPictures = false }) => {
      return { id, name, about, keyPage, hasPictures, isReady: there.some(({ service }) => service.id === id) };
    });
    const rows = services.map(({ id, about, isReady }) => {
      return `${id === used?.id ? "*" : " "} ${id.padEnd(9)} ${isReady ? "ready " : "no key"}  ${about}`;
    });
    const first = used ? `${used.name} searches the web.` : `No service has a key: ${WHERE}.`;
    return { text: [first, ...rows].join("\n"), json: { used: used?.id ?? null, services } };
  }

  core.addProgram("websearch", {
    description: "Search the web and pictures",
    async start() {
      const program = await installed("websearch");
      const there = await ready();
      const env = Object.fromEntries(there.map(({ service, key }) => [`${service.id.toUpperCase()}_API_KEY`, key]));
      // Without a key of Circus, the program looks for one of its own.
      return { ...program, env: { WEBSEARCH_KEY_HINT: WHERE, ...env, ...(there[0] && { WEBSEARCH_SERVICE: there[0].service.id }) } };
    },
  });
  core.addCommand("search-services show", {
    description: "Show which services can search the web, and which one does it",
    run: show,
  });
  core.addCommand("search-services use <service>", {
    description: "Search the web with this service",
    async run({ service: id }) {
      const { name } = serviceOf(id);
      if (!(await core.keys.get(id))) {
        throw refusal("no_key", `there is no key for ${name}`, `run \`circus search-services connect ${id}\` first`);
      }
      await writeJson(file(), { service: id });
      return show();
    },
  });
  core.addCommand("search-services connect <service>", {
    description: "Try the key of a service and save it",
    options: { key: { value: "KEY", description: "The key. The user gets it on the page of the service" } },
    async run({ service: id, key }) {
      const service = serviceOf(id);
      if (!key) throw refusal("usage", `${service.name} needs a key`, `get it at ${service.keyPage} and give it with --key`);
      await check(service, key);
      // The first service with a key stays the one that searches.
      const used = (await ready())[0]?.service.id ?? id;
      await core.keys.set(id, key);
      await writeJson(file(), { service: used });
      return show();
    },
  });
  core.addCommand("search-services forget <service>", {
    description: "Delete the key of a service",
    async run({ service: id }) {
      serviceOf(id);
      await core.keys.set(id);
      return show();
    },
  });
  core.addCommand("search-services credit", {
    description: "Show what is left at the services with a key",
    async run() {
      const services = await Promise.all(
        (await ready()).map(async ({ service, key }) => {
          const { id, name, billing: page, left } = service;
          if (!left) return { id, name, page, text: "The balance is only on its website." };
          try {
            return { id, name, page, text: left(await check(service, key)) };
          } catch (error: any) {
            return { id, name, page, text: error.message as string, problem: error.message as string };
          }
        }),
      );
      const rows = services.map(({ name, text, page }) => `${name}: ${text}\n  ${page}`);
      return { text: rows.join("\n") || `No service has a key: ${WHERE}.`, json: { services } };
    },
  });
}
