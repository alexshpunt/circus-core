// The model that writes the line about a block of work: it tells what it got.
import {text} from 'node:stream/consumers';

const [model, effort, prompt] = process.argv.slice(2);
const input = await text(process.stdin);
if (model === 'broken') throw new Error('No such model');
const steps = input.match(/^- /gm).length;
console.log(`\n${model} ${effort} ${prompt.length > 0}: ${steps} steps, ${input.includes('Go')}\nMore`);
