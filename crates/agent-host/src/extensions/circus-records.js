// Asks the host for the records that came later than their message. Pi and OpenCode load this.
import { readFileSync } from 'node:fs';
import { request } from 'node:http';

const HOST = new URL('./circus-host.json', import.meta.url);
// A tool must not feel a host that is busy or gone.
const LIMIT_MS = 300;

/** The text for the agent, or nothing. It never fails. */
export function laterRecords(agent, session, host = HOST) {
  return new Promise(resolve => {
    const nothing = () => resolve(undefined);
    try {
      const { socket: socketPath, route: path } = JSON.parse(readFileSync(host, 'utf8'));
      const headers = { 'content-type': 'application/json' };
      const asked = request({ socketPath, path, method: 'POST', headers, agent: false }, answer => {
        let text = '';
        answer.setEncoding('utf8').on('data', part => (text += part)).on('error', nothing);
        answer.on('end', () => {
          try {
            resolve(answer.statusCode === 200 ? JSON.parse(text).text ?? undefined : undefined);
          } catch {
            nothing();
          }
        });
      });
      asked.on('error', nothing);
      const timer = setTimeout(() => {
        nothing();
        asked.destroy();
      }, LIMIT_MS);
      asked.on('close', () => clearTimeout(timer));
      asked.end(JSON.stringify({ agent, session }));
    } catch {
      nothing();
    }
  });
}
