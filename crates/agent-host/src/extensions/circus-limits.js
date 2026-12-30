// The limits of the provider that the model of this Pi uses. Pi has the logins, so it asks in place of the host. It alone
// refreshes a login, and the token goes only to the official address of its provider.
// All Pi of this machine share the answers in files, so together they ask a provider at most once in five minutes.
import { createHash, randomUUID } from 'node:crypto';
import { closeSync, mkdirSync, openSync, readFileSync, renameSync, statSync, unlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as wait } from 'node:timers/promises';

const MINUTE = 60_000, DAY = 24 * 60 * MINUTE;
const PAUSE = 5 * MINUTE;
// After a refusal for too many requests, also if the provider names a shorter time.
const LONG_PAUSE = 15 * MINUTE;
const TIMEOUT = 10_000;
const LARGEST_ANSWER = 256 * 1024;
const OLD_LOCK = 5000;

const isNumber = value => typeof value === 'number' && Number.isFinite(value);
const list = value => Array.isArray(value) ? value : [];
const timeOf = value => {
  const time = isNumber(value) ? value * 1000 : typeof value === 'string' ? Date.parse(value) : NaN;
  return Math.abs(time) < 8.64e15 ? new Date(time).toISOString() : undefined;
};
/** Nothing without a used part, because these answers have no description and can change. */
const meter = (meterId, label, window, usedPercent, resetsAt, isExceeded) => {
  if (!isNumber(usedPercent)) return [];
  const used = Math.max(0, usedPercent), time = timeOf(resetsAt);
  const status = isExceeded || used >= 100 ? 'exceeded' : used >= 80 ? 'warning' : 'ok';
  return [{ meterId, label, ...window && { window }, usedPercent: used, ...time && { resetsAt: time }, status }];
};
const pool = (poolId, label, meters) => meters.length ? [{ poolId, label, meters }] : [];

const claude = answer => {
  const told = list(answer.limits);
  const of = kind => told.find(limit => limit?.kind === kind);
  const read = (limit, former) => [limit?.percent ?? former?.utilization, limit?.resets_at ?? former?.resets_at];
  const plan = pool('plan', 'Plan', [
    ...meter('session', '5 hours', 'PT5H', ...read(of('session'), answer.five_hour)),
    ...meter('week', 'Week', 'P7D', ...read(of('weekly_all'), answer.seven_day)),
  ]);
  const week = (name, ...limit) => pool(`week-${name.toLowerCase()}`, `${name} weekly`, meter('week', 'Week', 'P7D', ...limit));
  const scoped = told.filter(limit => limit?.kind === 'weekly_scoped' && typeof limit.scope?.model?.display_name === 'string');
  const models = scoped.length ? scoped.flatMap(limit => week(limit.scope.model.display_name, ...read(limit)))
    : ['Opus', 'Sonnet'].flatMap(name => week(name, ...read(undefined, answer[`seven_day_${name.toLowerCase()}`])));
  return [...plan, ...models];
};
const lengthOf = seconds => {
  if (!isNumber(seconds) || seconds <= 0) return undefined;
  return seconds % 86400 ? `PT${Math.round(seconds / 3600)}H` : `P${seconds / 86400}D`;
};
const LENGTHS = { PT5H: '5 hours', P7D: 'week', P30D: 'month' };
const codex = answer => {
  const read = limit => ['primary', 'secondary'].flatMap(name => {
    const window = limit?.[`${name}_window`];
    return meter(name, name === 'primary' ? 'Limit' : 'Long limit', lengthOf(window?.limit_window_seconds), window?.used_percent, window?.reset_at);
  });
  const more = list(answer.additional_rate_limits).flatMap(limit => {
    const name = limit?.limit_name ?? limit?.metered_feature;
    if (typeof name !== 'string') return [];
    // Each one has a name of its own and no window, so nobody takes it for the limit of the whole plan.
    return read(limit.rate_limit).flatMap(({ window, ...limitOfModel }) =>
      pool(`model-${limit.metered_feature ?? name}-${limitOfModel.meterId}`, [name, LENGTHS[window]].filter(Boolean).join(', '), [limitOfModel]));
  });
  return [...pool('plan', 'Plan', read(answer.rate_limit)), ...more];
};
const copilot = answer => {
  const reset = answer.quota_reset_date_utc ?? answer.quota_reset_date ?? answer.limited_user_reset_date;
  const month = (id, label, whole, left) => pool(id, label, isNumber(left) && whole > 0
    ? meter('month', label, 'P1M', (whole - left) / whole * 100, reset) : []);
  const paid = answer.quota_snapshots?.premium_interactions;
  if (paid) return paid.unlimited ? [] : month('premium', 'Premium requests', paid.entitlement, paid.quota_remaining ?? paid.remaining);
  return month('chat', 'Chat messages', answer.monthly_quotas?.chat, answer.limited_user_quotas?.chat);
};
const openCode = ({ usage }) => pool('plan', 'Plan', [['rolling', '5 hours', 'PT5H'], ['weekly', 'Week', 'P7D'], ['monthly', 'Month', 'P1M']]
  .flatMap(([name, label, window]) => meter(name, label, window, usage?.[name]?.percent, usage?.[name]?.resetsAt, usage?.[name]?.status === 'rate-limited')));

/** The account in the token of ChatGPT. */
const accountOf = token => {
  try {
    return JSON.parse(Buffer.from(token.split('.')[1], 'base64url'))['https://api.openai.com/auth'].chatgpt_account_id;
  } catch {
    return undefined;
  }
};
/**
 * official: the addresses whose token may go to url. login(token): {token, account, headers} for the question, or nothing.
 * account: what stays the same when Pi refreshes the login.
 */
const SOURCES = {
  anthropic: {
    name: 'Claude', url: 'https://api.anthropic.com/api/oauth/usage', official: /^https:\/\/api\.anthropic\.com$/, needsLogin: true, read: claude,
    // Anthropic refuses the question of an unknown program.
    login: token => ({ token, account: '', headers: { 'anthropic-beta': 'oauth-2025-04-20', 'user-agent': 'claude-code/2.1.0' } }),
  },
  'openai-codex': {
    name: 'Codex', url: 'https://chatgpt.com/backend-api/wham/usage', official: /^https:\/\/chatgpt\.com$/, needsLogin: true, read: codex,
    login(token) {
      const account = accountOf(token);
      return { token, account: account ?? '', headers: account ? { 'chatgpt-account-id': account } : {} };
    },
  },
  'github-copilot': {
    name: 'GitHub Copilot', url: 'https://api.github.com/copilot_internal/user', official: /^https:\/\/api\.[a-z0-9-]+\.githubcopilot\.com$/, needsLogin: true, read: copilot,
    // GitHub answers only to the token that Pi exchanges for the one of the model.
    login(token, stored) {
      if (stored?.type !== 'oauth' || stored.access !== token || !stored.refresh || stored.enterpriseUrl) return undefined;
      return { token: stored.refresh, account: stored.refresh, headers: { 'x-github-api-version': '2025-05-01' } };
    },
  },
  'opencode-go': {
    name: 'OpenCode Go', url: 'https://opencode.ai/zen/go/v1/usage', official: /^https:\/\/opencode\.ai$/, read: openCode,
    login: token => ({ token, account: token, headers: {} }),
  },
};

const originOf = address => {
  try {
    return new URL(address).origin;
  } catch {
    return undefined;
  }
};
const storedLogin = async provider => (await import('@earendil-works/pi-coding-agent')).readStoredCredential(provider);

/** folder: where all Pi of this machine keep the answers. */
export const createLimits = ({ folder, fetch = globalThis.fetch, now = Date.now, readStored = storedLogin }) => {
  /** Nothing without a login that may go to the official address. */
  async function loginFor({ model, modelRegistry }, source) {
    const { provider } = model;
    if (source.needsLogin && !modelRegistry.isUsingOAuth(model)) return undefined;
    const auth = (await modelRegistry.getProviderAuth(provider))?.auth;
    const addresses = [model.baseUrl, modelRegistry.getProvider(provider)?.baseUrl, auth?.baseUrl].filter(Boolean);
    if (!addresses.length || !addresses.every(address => source.official.test(originOf(address)))) return undefined;
    const bearer = Object.entries(auth?.headers ?? {}).find(([name]) => name.toLowerCase() === 'authorization')?.[1];
    const token = auth?.apiKey ?? /^Bearer (.+)$/i.exec(bearer ?? '')?.[1];
    return token && source.login(token, provider === 'github-copilot' ? await readStored(provider) : undefined);
  }

  const read = file => {
    try {
      const kept = JSON.parse(readFileSync(file, 'utf8'));
      // The clock can go back.
      return isNumber(kept.until) && kept.until - now() <= DAY ? kept : undefined;
    } catch {
      return undefined;
    }
  };
  // Another Pi never sees half a file.
  const keep = (file, kept) => {
    const part = `${file}.${randomUUID()}`;
    writeFileSync(part, JSON.stringify(kept), { mode: 0o600 });
    renameSync(part, file);
  };
  /** Runs work while no other Pi does it with the same file. */
  async function alone(file, work) {
    const lock = `${file}.lock`;
    for (;;) {
      try {
        closeSync(openSync(lock, 'wx', 0o600));
        break;
      } catch (error) {
        if (error.code !== 'EEXIST') throw error;
        // Its Pi ended in the middle of the work, which takes less than a millisecond.
        try {
          if (Date.now() - statSync(lock).mtimeMs > OLD_LOCK) unlinkSync(lock);
        } catch {}
        await wait(20);
      }
    }
    try {
      return work();
    } finally {
      unlinkSync(lock);
    }
  }

  /** {pools} or {pause}. The former limits stay when the provider only does not answer now. */
  async function ask({ url, read: toPools }, { token, headers }) {
    let answer;
    try {
      answer = await fetch(url, {
        headers: { accept: 'application/json', 'user-agent': 'circus', ...headers, authorization: `Bearer ${token}` },
        redirect: 'error', signal: AbortSignal.timeout(TIMEOUT),
      });
      if (answer.status === 429) {
        const told = answer.headers.get('retry-after') ?? '';
        const pause = /^\d+$/.test(told) ? told * 1000 : Date.parse(told) - now();
        return { pause: Math.min(DAY, Math.max(LONG_PAUSE, pause || 0)) };
      }
      if (answer.status >= 500) return {};
    } catch {
      return {};
    }
    try {
      const text = answer.ok ? await answer.text() : '';
      return { pools: text.length > LARGEST_ANSWER ? [] : toPools(JSON.parse(text)) };
    } catch {
      return { pools: [] };
    }
  }

  async function poolsOf(provider, source, login) {
    mkdirSync(folder, { recursive: true, mode: 0o700 });
    const account = createHash('sha256').update(`${provider}\n${login.account}`).digest('hex').slice(0, 16);
    const file = join(folder, `${provider}-${account}.json`);
    for (;;) {
      const { kept, isMine } = await alone(file, () => {
        const kept = read(file);
        if (kept && now() < kept.until) return { kept };
        // Kept before the question, so that it also counts when this Pi ends without an answer.
        keep(file, { askedAt: now(), until: now() + PAUSE, isAsking: true, pools: kept?.pools ?? [] });
        return { kept, isMine: true };
      });
      if (isMine) {
        const askedAt = now(), { pools = kept?.pools ?? [], pause = PAUSE } = await ask(source, login);
        await alone(file, () => keep(file, { askedAt, until: askedAt + pause, pools }));
        return pools;
      }
      if (!kept.isAsking || now() - kept.askedAt > TIMEOUT + 2000) return kept.pools;
      await wait(100);
    }
  }

  /** {provider, name, pools}. Without pools nobody knows the limits. Never fails. */
  return async function limitsOf(ctx) {
    const provider = ctx.model?.provider, source = Object.hasOwn(SOURCES, provider ?? '') ? SOURCES[provider] : undefined;
    const limits = { provider, name: source?.name ?? provider, pools: [] };
    try {
      const login = source && await loginFor(ctx, source);
      if (login) limits.pools = await poolsOf(provider, source, login);
    } catch {
      // An error can name the login, so nobody gets its text.
    }
    return limits;
  };
};
