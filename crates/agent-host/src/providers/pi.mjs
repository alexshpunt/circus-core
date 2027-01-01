// The providers of Pi and their logins. Pi has no command for this in its RPC mode, so the helper asks the
// package of the installed Pi. Arguments: the command of Pi, then `list`, `login <provider> <way>` or
// `logout <provider>`.
const [program, action, provider, way] = process.argv.slice(1);
const pi = await loadPi(program);
const runtime = await pi.ModelRuntime.create();

/** What the user is logged in with, if with anything. */
function connectionOf(id, stored) {
  const status = runtime.getProviderAuthStatus(id);
  const type = stored.get(id);
  if (type) return { kind: type === 'oauth' ? 'subscription' : 'key' };
  if (!status.configured) return undefined;
  if (status.source === 'environment') return { kind: 'env', name: status.label };
  return { kind: 'config' };
}

async function list() {
  const stored = new Map((await runtime.listCredentials()).map(({ providerId, type }) => [providerId, type]));
  const providers = runtime.getProviders().map(({ id, name, auth }) => ({
    id,
    name,
    ways: [auth.oauth && 'browser', auth.apiKey?.login && 'key'].filter(Boolean),
    connection: connectionOf(id, stored),
  }));
  return { providers: providers.filter(({ ways, connection }) => ways.length || connection) };
}

/** The questions of Pi as the interface asks them. */
function interaction() {
  let page;
  return {
    signal: stop.signal,
    async prompt(prompt) {
      const { type, message, placeholder, signal } = prompt;
      if (type === 'select') {
        return ask({ type, message, options: prompt.options.map(({ id, label }) => ({ id, label })) }, signal);
      }
      const question = type === 'manual_code'
        ? { type: 'browser', url: page, isPasted: true }
        : { type, message, placeholder, isOptional: /blank|optional|empty/i.test(message) };
      const value = await ask(question, signal);
      write({ question: { type: 'checks' } });
      return value;
    },
    notify(event) {
      if (event.type === 'auth_url') {
        page = event.url;
        write({ question: { type: 'browser', url: page } });
      } else if (event.type === 'device_code') {
        const url = event.verificationUriComplete ?? event.verificationUri;
        write({ question: { type: 'code', userCode: event.userCode, url } });
      }
    },
  };
}

async function login() {
  const settings = () => pi.SettingsManager.create(process.cwd());
  let device;
  try {
    await runtime.login(provider, way === 'key' ? 'api_key' : 'oauth', interaction(), {
      getDeviceId: () => (device ??= settings()).getOrCreateDeviceId(),
    });
  } catch (error) {
    // The credential is saved, only the models of this process are not up to date.
    if (error?.name !== 'CredentialSynchronizationError' && !(error instanceof pi.CredentialSynchronizationError)) throw error;
  }
  await device?.flush?.();
  await runtime.settleCredentialWrites?.();
}

await run(action === 'login' ? login : action === 'logout' ? () => runtime.logout(provider) : list);
