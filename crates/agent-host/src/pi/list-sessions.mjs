// Prints the sessions of a folder that Pi stored. The RPC mode of Pi has no command for this, so the
// script asks the session manager in the package of the installed Pi. Arguments: the command of Pi, the folder.
import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { delimiter, dirname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const TITLE_LENGTH = 200;
// The line for a recording in a message, see voice.rs. Its path tells the user nothing.
const RECORDING = /<voice-message path="[^"]*"\/>/g;
const [command,folder] = process.argv.slice(-2);

const isWindows = process.platform === 'win32';

/** On Windows npm writes a script that starts the program, and no link to it. */
function programBehind(place) {
  const script = isWindows && [place,`${place}.cmd`].find(path => path.endsWith('.cmd') && existsSync(path));
  const inner = script && readFileSync(script,'utf8').match(/"%(?:~dp0|dp0%)\\?([^"]+\.[cm]?js)"/)?.[1];
  return inner ? join(dirname(script),inner) : place;
}

function findPackage() {
  const isPath = command.includes('/') || (isWindows && command.includes('\\'));
  const places = isPath ? [resolve(command)] : process.env.PATH.split(delimiter).map(path => join(path,command));
  const program = places.map(programBehind).find(existsSync);
  if (!program) throw new Error(`There is no program ${command}`);
  let path = dirname(realpathSync(program));
  while (!existsSync(join(path,'package.json'))) {
    if (path === dirname(path)) throw new Error(`${program} is not in a package`);
    path = dirname(path);
  }
  return path;
}

const {SessionManager} = await import(pathToFileURL(join(findPackage(),'dist/index.js')));
const sessions = await SessionManager.list(folder);
console.log(JSON.stringify(sessions.map(({id,cwd,name,firstMessage,modified}) => ({
  sessionId:id,cwd:cwd || folder,title:(name || firstMessage || '').replace(RECORDING,'Voice message').slice(0,TITLE_LENGTH),updatedAt:modified
}))));
