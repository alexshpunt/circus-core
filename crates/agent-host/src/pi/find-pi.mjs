// Finds the package of the installed Pi from its command. It stands before the scripts that load Pi.
import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { delimiter, dirname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const isWindows = process.platform === 'win32';

/** On Windows npm writes a script that starts the program, and no link to it. */
function programBehind(place) {
  const script = isWindows && [place,`${place}.cmd`].find(path => path.endsWith('.cmd') && existsSync(path));
  const inner = script && readFileSync(script,'utf8').match(/"%(?:~dp0|dp0%)\\?([^"]+\.[cm]?js)"/)?.[1];
  return inner ? join(dirname(script),inner) : place;
}

/** The module of the package of Pi behind this command. */
function loadPi(command) {
  const isPath = command.includes('/') || (isWindows && command.includes('\\'));
  const places = isPath ? [resolve(command)] : process.env.PATH.split(delimiter).map(path => join(path,command));
  const program = places.map(programBehind).find(existsSync);
  if (!program) throw new Error(`There is no program ${command}`);
  let path = dirname(realpathSync(program));
  while (!existsSync(join(path,'package.json'))) {
    if (path === dirname(path)) throw new Error(`${program} is not in a package`);
    path = dirname(path);
  }
  return import(pathToFileURL(join(path,'dist/index.js')));
}
