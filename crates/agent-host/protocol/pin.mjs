// Copies one release of the ACP v2 schema into this repository: node crates/agent-host/protocol/pin.mjs <release tag>
// One file per type keeps an update readable as a diff and every file under the line limit.
import { createHash } from 'node:crypto';
import { mkdir, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { deepStrictEqual } from 'node:assert';
import path from 'node:path';

const RELEASES = 'https://github.com/agentclientprotocol/agent-client-protocol/releases/download';
const TARGET = path.join(import.meta.dirname, 'acp-v2');
const LINE_LIMIT = 1000;
// The unstable schema contains the stable one and marks its additions as UNSTABLE.
const ASSETS = { schema: 'schema.unstable.json', methods: 'meta.unstable.json', stableMethods: 'meta.json' };

const toText = (value) => JSON.stringify(value, null, 2) + '\n';
const variantFile = (index) => String(index).padStart(2, '0') + '.json';

async function download(tag, name) {
  const url = `${RELEASES}/${tag}/${name}`;
  const response = await fetch(url);
  if (!response.ok) throw new Error(`Download of ${url} failed: HTTP ${response.status}`);

  const text = await response.text();
  return { name, url, sha256: createHash('sha256').update(text).digest('hex'), value: JSON.parse(text) };
}

async function writeType(folder, name, type) {
  const text = toText(type);
  if (text.split('\n').length <= LINE_LIMIT) return writeFile(path.join(folder, name + '.json'), text);

  // A long union becomes a folder: the type without its variants, and one file per variant.
  const union = type.anyOf ? 'anyOf' : 'oneOf';
  if (!type[union]) throw new Error(`${name} is longer than ${LINE_LIMIT} lines and is not a union`);
  const { [union]: variants, ...rest } = type;

  await mkdir(path.join(folder, name));
  await writeFile(path.join(folder, name, 'type.json'), toText({ ...rest, union }));
  await Promise.all(variants.map((variant, index) =>
    writeFile(path.join(folder, name, variantFile(index)), toText(variant))));
}

async function readType(folder, entry) {
  const readJson = async (...parts) => JSON.parse(await readFile(path.join(folder, ...parts), 'utf8'));
  if (!entry.isDirectory()) return [path.basename(entry.name, '.json'), await readJson(entry.name)];

  const { union, ...rest } = await readJson(entry.name, 'type.json');
  const files = (await readdir(path.join(folder, entry.name))).filter((file) => file !== 'type.json').sort();
  const variants = await Promise.all(files.map((file) => readJson(entry.name, file)));
  return [entry.name, { ...rest, [union]: variants }];
}

/** Puts the pinned files together again into the one schema that validators expect. */
export async function readPinnedSchema() {
  const folder = path.join(TARGET, 'types');
  const entries = await readdir(folder, { withFileTypes: true });
  const types = Object.fromEntries(await Promise.all(entries.map((entry) => readType(folder, entry))));
  const rootSchema = JSON.parse(await readFile(path.join(TARGET, 'root.json'), 'utf8'));
  const methodTypes = JSON.parse(await readFile(path.join(TARGET, 'method-types.json'), 'utf8'));
  return { ...rootSchema, 'x-methods': methodTypes, $defs: types };
}

async function pin(tag) {
  const [schema, methods, stableMethods] = await Promise.all(Object.values(ASSETS).map((name) => download(tag, name)));
  const { $defs: types, 'x-methods': methodTypes, ...rootSchema } = schema.value;

  await rm(TARGET, { recursive: true, force: true });
  await mkdir(path.join(TARGET, 'types'), { recursive: true });
  await writeFile(path.join(TARGET, 'root.json'), toText(rootSchema));
  await writeFile(path.join(TARGET, 'method-types.json'), toText(methodTypes));
  await writeFile(path.join(TARGET, 'methods.json'), toText(methods.value));
  await writeFile(path.join(TARGET, 'methods.stable.json'), toText(stableMethods.value));
  await Promise.all(Object.entries(types).map(([name, type]) => writeType(path.join(TARGET, 'types'), name, type)));

  deepStrictEqual(await readPinnedSchema(), schema.value);
  const assets = [schema, methods, stableMethods].map(({ name, url, sha256 }) => ({ name, url, sha256 }));
  await writeFile(path.join(TARGET, 'release.json'), toText({ tag, assets }));
  console.log(`Pinned ${tag}: ${Object.keys(types).length} types`);
}

if (process.argv[1] === import.meta.filename) {
  const tag = process.argv[2];
  if (!tag) throw new Error('Name a release tag, such as schema-v2.0.0-beta.9');
  await pin(tag);
}
