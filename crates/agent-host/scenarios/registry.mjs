// Asks each agent of the ACP registry for its handshake and a new session, without a login and without a model call. The
// result tells which version of ACP it speaks and what the host has to convert. It runs programs of many vendors, so run
// it in a container: node registry.mjs <folder for the downloads> [id...]. It prints one line of JSON for each agent.
import {spawn,execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {once} from 'node:events';
import {chmod,mkdir,readFile,readdir,rm,writeFile} from 'node:fs/promises';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {promisify} from 'node:util';

const REGISTRY = 'https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json';
const INSTALL_LIMIT = 300_000,ANSWER_LIMIT = 60_000; // ms
const AT_ONCE = 4;
const run = promisify(execFile);
const [folder,...wanted] = process.argv.slice(2);
if (!folder) throw new Error('Name a folder for the downloads.');

const limit = (promise, time, what) => {
  let timer;
  const late = new Promise((_, reject) => { timer = setTimeout(() => reject(new Error(`${what}: no answer`)),time); });
  return Promise.race([promise,late]).finally(() => clearTimeout(timer));
};

/** Returns the command of the agent after its download. */
async function install({distribution:{npx,uvx,binary}}, place) {
  if (npx) {
    await run('npm',['install','--prefix',place,'--no-audit','--no-fund',npx.package],{timeout:INSTALL_LIMIT});
    const name = npx.package.replace(/(?<=.)@[^@/]*$/u,'');
    const {bin} = JSON.parse(await readFile(join(place,'node_modules',name,'package.json'),'utf8'));
    const names = typeof bin === 'string' ? [name.split('/').at(-1)] : Object.keys(bin);
    const own = names.find(one => one === name.split('/').at(-1)) ?? names[0];
    return {command:[join(place,'node_modules/.bin',own),...npx.args ?? []],env:npx.env,names};
  }
  if (uvx) return {command:['uvx',uvx.package,...uvx.args ?? []],env:uvx.env};
  const {archive,cmd,args = [],env,sha256} = binary['linux-x86_64'] ?? {};
  if (!archive) throw new Error('no program for Linux on x86_64');
  const file = join(place,'download');
  await run('curl',['-fsSL','-o',file,archive],{timeout:INSTALL_LIMIT});
  if (sha256 && createHash('sha256').update(await readFile(file)).digest('hex') !== sha256) throw new Error('another SHA-256');
  const program = join(place,cmd);
  if (/\.zip$/u.test(archive)) await run('unzip',['-q',file,'-d',place]);
  else if (/\.(tar|tgz|tar\.\w+)$/u.test(archive)) await run('tar',['-xf',file,'-C',place]);
  else await writeFile(program,await readFile(file));
  await chmod(program,0o755);
  return {command:[program,...args],env,names:await readdir(place)};
}

/** Talks to one process. ask() returns the whole answer. */
function start({command:[program,...args],env}, home) {
  const child = spawn(program,args,{cwd:home,detached:true,env:{PATH:process.env.PATH,HOME:home,LANG:'C.UTF-8',...env}});
  const waits = new Map(),errors = [],noise = [];
  let next = 1;
  const ends = once(child,'exit').then(([code,signal]) => { throw new Error(`ended with ${code ?? signal}`); },error => { throw error; });
  ends.catch(() => {});
  child.stdin.on('error',() => {});
  child.stderr.on('data',text => errors.push(String(text)));
  createInterface({input:child.stdout}).on('line',line => {
    let message;
    try { message = JSON.parse(line); } catch { noise.push(line.slice(0,200)); return; }
    if (message.method && message.id !== undefined) {
      child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:message.id,error:{code:-32601,message:'not there'}}) + '\n');
    } else waits.get(message.id)?.(message);
  });
  return {
    noise,errors:() => errors.join('').slice(-400),
    ask(method, params) {
      const id = next++,answer = new Promise(done => waits.set(id,done));
      child.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params}) + '\n');
      return limit(Promise.race([answer,ends]),ANSWER_LIMIT,method);
    },
    stop() { try { process.kill(-child.pid,'SIGKILL'); } catch { /* It ended. */ } }
  };
}

const info = {name:'circus',title:'Circus',version:'1.0.0'};
const V2 = {protocolVersion:2,info,capabilities:{elicitation:{form:{}},session:{}}};
const V1 = {protocolVersion:1,clientInfo:info,clientCapabilities:{fs:{readTextFile:false,writeTextFile:false},terminal:false}};

async function examine(agent, place) {
  const home = join(place,'home');
  await mkdir(home,{recursive:true});
  const installed = await install(agent,place);
  const report = {names:installed.names};
  // An agent can answer a version that it does not know with its own one, with an error or not at all.
  for (const [name,hello] of Object.entries({v2:V2,v1:V1})) {
    const agentProcess = start(installed,home);
    try {
      const {result,error} = await agentProcess.ask('initialize',hello);
      report[name] = error ? {error} : result;
      if (error || report.session) continue;
      const opened = await agentProcess.ask('session/new',{cwd:home,mcpServers:[]}).catch(problem => ({problem:problem.message}));
      const {configOptions,modes,models,...rest} = opened.result ?? {};
      report.session = opened.result ? {
        options:configOptions?.map(({id,configId,category,type}) => [id ?? configId,category,type].join(':')),
        modes:modes?.availableModes?.map(({id}) => id),models:models?.availableModels?.length,others:Object.keys(rest)
      } : opened;
    } catch (problem) {
      report[name] = {problem:problem.message,stderr:agentProcess.errors()};
    } finally {
      if (agentProcess.noise.length) report.noise = agentProcess.noise.slice(0,3);
      agentProcess.stop();
    }
    if (report[name]?.protocolVersion && report.session) break;
  }
  return report;
}

const registry = await (await fetch(REGISTRY)).json();
const queue = registry.agents.filter(({id}) => !wanted.length || wanted.includes(id));
await Promise.all(Array.from({length:AT_ONCE},async () => {
  for (let agent; (agent = queue.shift());) {
    const place = resolve(folder,agent.id);
    await mkdir(place,{recursive:true});
    const report = await examine(agent,place).catch(problem => ({problem:problem.message.slice(0,400)}));
    console.log(JSON.stringify({id:agent.id,version:agent.version,...report}));
    await rm(place,{recursive:true,force:true});
  }
}));
process.exit(0);
