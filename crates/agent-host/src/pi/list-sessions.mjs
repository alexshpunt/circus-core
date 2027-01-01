// Prints the sessions of a folder that Pi stored. The RPC mode of Pi has no command for this, so the
// script asks the session manager in the package of the installed Pi. Arguments: the command of Pi, the folder.
const TITLE_LENGTH = 200;
// The line for a recording in a message, see voice.rs. Its path tells the user nothing.
const RECORDING = /<voice-message path="[^"]*"\/>/g;
const [command,folder] = process.argv.slice(-2);

const {SessionManager} = await loadPi(command);
const sessions = await SessionManager.list(folder);
console.log(JSON.stringify(sessions.map(({id,cwd,name,firstMessage,modified}) => ({
  sessionId:id,cwd:cwd || folder,title:(name || firstMessage || '').replace(RECORDING,'Voice message').slice(0,TITLE_LENGTH),updatedAt:modified
}))));
