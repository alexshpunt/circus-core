// The limits of the providers that OpenCode has logins for. It runs after extensions/circus-limits.js, which asks the
// providers. OpenCode keeps the logins in its database, and only it refreshes them: an old token gives no question, so
// that the login of OpenCode stays as it is.

/** The source in circus-limits for a provider of OpenCode. */
const SOURCE_OF = { anthropic: 'anthropic', openai: 'openai-codex', 'github-copilot': 'github-copilot', 'opencode-go': 'opencode-go' };
const ADDRESSES = {
  anthropic: 'https://api.anthropic.com', 'openai-codex': 'https://chatgpt.com/backend-api',
  'github-copilot': 'https://api.individual.githubcopilot.com', 'opencode-go': 'https://opencode.ai/zen/go',
};
// A token that ends now fails at the provider.
const SOON = 60_000;

/** What circus-limits wants to know about the login of one provider. */
const contextOf = (provider, credential) => ({
  model: { provider, baseUrl: ADDRESSES[provider] },
  modelRegistry: {
    isUsingOAuth: () => credential.type === 'oauth',
    getProvider: () => undefined,
    getProviderAuth: async () => ({ auth: { apiKey: credential.type === 'oauth' ? credential.access : credential.key } }),
  },
});

const storedIn = async database => {
  const { DatabaseSync } = await import('node:sqlite');
  const opened = new DatabaseSync(database, { readOnly: true });
  try {
    // The newest login of each provider wins.
    return opened.prepare('select integration_id as id, value from credential order by time_updated').all()
      .map(({ id, value }) => [id, JSON.parse(value)]);
  } finally {
    opened.close();
  }
};

/**
 * {pools} of all providers with a login, each with its provider. folder: where all agents of this machine keep the
 * answers. Never fails.
 */
export const openCodeLimits = async ({ createLimits, folder, database, fetch, now = Date.now, stored = storedIn }) => {
  let logins;
  try {
    logins = new Map(await stored(database));
  } catch {
    return { pools: [] };
  }
  const told = await Promise.all([...logins].map(async ([id, credential]) => {
    const provider = Object.hasOwn(SOURCE_OF, id) ? SOURCE_OF[id] : undefined;
    if (!provider || credential.type === 'oauth' && credential.expires && credential.expires < now() + SOON) return [];
    const readStored = async () => ({ ...credential, enterpriseUrl: credential.enterpriseUrl ?? credential.metadata?.enterpriseUrl });
    const limitsOf = createLimits({ folder, now, readStored, ...fetch && { fetch } });
    const { name, pools } = await limitsOf(contextOf(provider, credential));
    return pools.map(pool => ({ ...pool, poolId: `${id}/${pool.poolId}`, _meta: { 'app.circus/provider': { id, name } } }));
  }));
  return { pools: told.flat() };
};
