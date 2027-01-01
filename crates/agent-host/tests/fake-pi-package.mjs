// A stand-in for the package of Pi: the part that the logins need, see providers.rs.
import { existsSync, readFileSync, writeFileSync } from 'node:fs';

const FILE = new URL('../auth.json', import.meta.url);
const read = () => existsSync(FILE) ? JSON.parse(readFileSync(FILE, 'utf8')) : {};
const save = auth => writeFileSync(FILE, JSON.stringify(auth));
const PROVIDERS = [
  { id: 'anthropic', name: 'Anthropic', auth: { oauth: {}, apiKey: { login() {} } } },
  { id: 'ambient', name: 'Ambient', auth: { apiKey: {} } },
];

export class CredentialSynchronizationError extends Error {}
export const SettingsManager = { create: () => ({ getOrCreateDeviceId: () => 'device', flush() {} }) };

export class ModelRuntime {
  static async create() {
    return new ModelRuntime();
  }
  getProviders() {
    return PROVIDERS;
  }
  getProviderAuthStatus(id) {
    return { configured: id in read() };
  }
  async listCredentials() {
    return Object.entries(read()).map(([providerId, type]) => ({ providerId, type }));
  }
  async login(provider, type, interaction) {
    if (type === 'api_key') {
      const key = await interaction.prompt({ type: 'secret', message: 'Enter the key' });
      if (key === 'wrong-key') throw new Error(`The provider refused ${key}`);
    } else {
      interaction.notify({ type: 'auth_url', url: 'https://example.com/login' });
      await interaction.prompt({ type: 'manual_code', message: 'Paste the code' });
    }
    save({ ...read(), [provider]: type });
  }
  async logout(provider) {
    const auth = read();
    delete auth[provider];
    save(auth);
  }
}
