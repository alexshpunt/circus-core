// The providers of OpenCode and their logins, which its background service keeps. The address and the password
// of the service are in the environment. Arguments: `list`, `login <provider> <way>` or `logout <provider>`.
import { setTimeout as sleep } from 'node:timers/promises';

const [action, provider, way] = process.argv.slice(1);
const { CIRCUS_OPENCODE_URL: base, CIRCUS_OPENCODE_PASSWORD: password } = process.env;
const authorization = `Basic ${Buffer.from(`opencode:${password}`).toString('base64')}`;
// The service knows its providers a few seconds after its start.
const PATIENCE = 30;
const POLL_EVERY = 1000;

async function api(method, path, body) {
  const headers = { authorization, ...(body && { 'content-type': 'application/json' }) };
  const answer = await fetch(new URL(path, base), { method, headers, body: body && JSON.stringify(body) });
  const text = await answer.text();
  const json = text && JSON.parse(text);
  if (!answer.ok) throw new Error(json?.message ?? `OpenCode answered ${answer.status}`);
  return json?.data;
}

async function integrations() {
  for (let tries = 0; ; tries += 1) {
    const list = await api('GET', '/api/integration');
    if (list.length || tries === PATIENCE) return list;
    await sleep(500);
  }
}

const credentials = ({ connections = [] }) => connections.filter(({ type }) => type === 'credential');

function connectionOf(integration) {
  const [own] = credentials(integration);
  if (own) return { kind: { oauth: 'subscription', key: 'key' }[own.method] ?? 'config' };
  const env = integration.connections?.find(({ type }) => type === 'env');
  return env && { kind: 'env', name: env.name };
}

const methodsOf = ({ methods }, type) => methods.filter(method => method.type === type);

async function list() {
  const providers = (await integrations()).map(integration => ({
    id: integration.id,
    name: integration.name,
    ways: [methodsOf(integration, 'oauth').length && 'browser', methodsOf(integration, 'key').length && 'key'].filter(Boolean),
    connection: connectionOf(integration),
  }));
  return { providers: providers.filter(({ ways, connection }) => ways.length || connection) };
}

const applies = ({ when = [] }, answer) => when.every(({ key, op, value }) => (answer[key] === value) === (op === 'eq'));

/** Asks the fields of a form of OpenCode, one after the other. */
async function fill(fields = []) {
  const answer = {};
  for (const field of fields) {
    const { key, type, title = key, options, custom, placeholder, hidden, required } = field;
    if (!applies(field, answer)) continue;
    if (hidden || type === 'external' || type === 'multiselect') {
      if (field.default !== undefined) answer[key] = field.default;
      continue;
    }
    if (type === 'boolean') {
      const choice = await ask({ type: 'select', message: title, options: [{ id: 'yes', label: 'Yes' }, { id: 'no', label: 'No' }] }, stop.signal);
      answer[key] = choice === 'yes';
    } else if (options?.length && !custom) {
      const choices = options.map(({ value, label }) => ({ id: value, label }));
      answer[key] = await ask({ type: 'select', message: title, options: choices }, stop.signal);
    } else {
      const isOptional = !required || field.default !== undefined;
      const value = await ask({ type: 'text', message: title, placeholder: placeholder ?? field.default, isOptional }, stop.signal);
      if (value) answer[key] = type === 'string' ? value : Number(value);
      else if (field.default !== undefined) answer[key] = field.default;
    }
  }
  return answer;
}

async function enterKey(path, method) {
  const answer = await fill(method.form);
  const key = await ask({ type: 'secret' }, stop.signal);
  write({ question: { type: 'checks' } });
  await api('POST', `${path}/connect/key`, { key, answer });
}

async function openBrowser(path, methods) {
  let [method] = methods;
  if (methods.length > 1) {
    const options = methods.map(({ id, label }) => ({ id, label }));
    const chosen = await ask({ type: 'select', message: 'How do you log in?', options }, stop.signal);
    method = methods.find(({ id }) => id === chosen);
  }
  const answer = await fill(method.form);
  const attempt = await api('POST', `${path}/connect/oauth`, { methodID: method.id, answer });
  const at = `${path}/connect/oauth/${attempt.attemptID}`;
  const done = new AbortController();
  const userCode = attempt.instructions?.match(/code:?\s+([A-Z0-9]{4,}(?:-[A-Z0-9]{4,})*)\b/)?.[1];
  const isPasted = attempt.mode === 'code' || !!attempt.paste;
  const signal = AbortSignal.any([stop.signal, done.signal]);
  let failure;
  if (isPasted) {
    ask({ type: 'browser', url: attempt.url, isPasted }, signal).then(async code => {
      write({ question: { type: 'checks' } });
      await api('POST', `${at}/complete`, { code });
    }).catch(error => { if (!signal.aborted) failure = error; });
  } else if (userCode) write({ question: { type: 'code', userCode, url: attempt.url } });
  else write({ question: { type: 'browser', url: attempt.url } });
  try {
    for (;;) {
      if (failure) throw failure;
      if (stop.signal.aborted) throw new Error('Login cancelled');
      const { status, message } = await api('GET', at);
      if (status === 'complete') return;
      if (status === 'failed') throw new Error(message);
      if (status === 'expired') throw new Error('The login was not finished in time.');
      await sleep(POLL_EVERY, undefined, { signal: stop.signal }).catch(() => {});
    }
  } catch (error) {
    await api('DELETE', at).catch(() => {});
    throw error;
  } finally {
    done.abort();
  }
}

async function find() {
  const integration = (await integrations()).find(({ id }) => id === provider);
  if (!integration) throw new Error(`OpenCode has no provider ${provider}`);
  return integration;
}

async function login() {
  const integration = await find();
  const path = `/api/integration/${encodeURIComponent(provider)}`;
  const methods = methodsOf(integration, way === 'key' ? 'key' : 'oauth');
  if (!methods.length) throw new Error(`${integration.name} has no such login`);
  await (way === 'key' ? enterKey(path, methods[0]) : openBrowser(path, methods));
}

async function logout() {
  for (const { id } of credentials(await find())) await api('DELETE', `/api/credential/${encodeURIComponent(id)}`);
}

await run(action === 'login' ? login : action === 'logout' ? logout : list);
