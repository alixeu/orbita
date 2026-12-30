// Offline execution of the actual extension using the pinned Pi SDK.
// Run with node tests/workspace-tools.mjs tests/offline/node_modules/.bin/pi.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';

const cli = fs.realpathSync(process.argv[2]);
const pi = await import(pathToFileURL(path.resolve(path.dirname(cli), '../index.js')));
const extension = fileURLToPath(new URL('../assets/pi-tools.ts', import.meta.url));
const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'workspace-tools-')));
const root = path.join(home, 'task');
const staging = path.join(root, '.loopllm', 'candidate-staging');
const original = process.cwd();
const builtins = ['read','write','edit','bash','grep','find','ls'];
const context = path.join(home,'context.json');
process.env.ORBITA_CONTEXT = context;

async function workspace(cwd, inputs = [], input, staging_revision) {
  process.chdir(cwd);
  fs.writeFileSync(context, JSON.stringify({root, staging_revision, task_id:'fixture', inputs, agent_workflow:!input, agent_chat:!!input, token:'fixture',
    workflow_tools:input ? [{name:'delegate_task',description:'Delegate.',parameters:{
      type:'object',properties:{task:{type:'string'},title:{type:'string'}},required:['task']
    }}] : [],
    candidate_checkout:{cwd}, disable_evidence_tools:true, operations:[], evidence:[]}));
  const settingsManager = pi.SettingsManager.inMemory();
  const resourceLoader = new pi.DefaultResourceLoader({cwd, agentDir:home, settingsManager,
    additionalExtensionPaths:[extension], noExtensions:true, noContextFiles:true, noThemes:true, noSkills:true, noPromptTemplates:true});
  await resourceLoader.reload();
  const {extensions, errors} = resourceLoader.getExtensions();
  assert.deepEqual(errors, []);
  const utilities = input ? ['codemode','delegate_task'] : ['codemode','list_files',...(inputs.length ? ['read_input'] : [])];
  assert.deepEqual([...extensions[0].tools.keys()].sort(), [...utilities,...(cwd !== root ? ['read'] : [])].sort());
  const tools = [...builtins,...utilities];
  const {session} = await pi.createAgentSession({cwd, agentDir:home, resourceLoader, settingsManager,
    sessionManager:pi.SessionManager.inMemory(cwd), tools});
  await session.bindExtensions(input ? {uiContext:{input}} : {});
  assert.deepEqual(session.getActiveToolNames().sort(), tools.sort());
  let next = 0;
  const run = (name, args, signal) => {
    const id = 'call-' + ++next;
    session.agent.state.messages = [{role:'assistant',content:[{type:'toolCall',name,id,arguments:args}]}];
    return session.agent.state.tools.find(t => t.name === name).execute(id,args,signal);
  };
  return {run, dispose:() => session.dispose()};
}

try {
  fs.mkdirSync(staging, {recursive:true});
  fs.mkdirSync(path.join(root, 'rules'));
  fs.writeFileSync(path.join(root, 'rules/retry.txt'), 'retry later');
  fs.writeFileSync(path.join(root, 'reference.md'), 'frozen reference');
  const approved = path.join(home,'input.md');
  fs.writeFileSync(approved,'frozen');
  const inputs = [{path:'input.md',file:approved,sha256:createHash('sha256').update('frozen').digest('hex')}];
  const args = {task:'Inspect the workspace',title:'Workspace review'};
  const chat = await workspace(root, [], async (route, body) => {
    assert.equal(route,'orbita:workflow:fixture');
    assert.deepEqual(JSON.parse(body),{name:'delegate_task',args,call_id:'call-1'});
    return JSON.stringify({status:'pending',title:args.title});
  });
  try {
    const result = await chat.run('delegate_task',args);
    assert.equal(result.details.workflow.result.title,args.title,JSON.stringify(result));
    const cancelled = await chat.run('delegate_task',args,AbortSignal.abort());
    assert.equal(cancelled.isError,true);
    assert.match(cancelled.details.error,/interrupted/);
  } finally { chat.dispose(); }
  const direct = await workspace(root);
  try {
    const file = path.join(home,'outside.md');
    await direct.run('write',{path:file,content:'native'});
    await direct.run('edit',{path:'../outside.md',edits:[{oldText:'native',newText:'edited'}]});
    fs.symlinkSync(file,'alias');
    assert.equal((await direct.run('read',{path:'alias'})).content[0].text,'edited');
    assert.equal((await direct.run('bash',{command:'printf hello'})).content[0].text,'hello');
  } finally { direct.dispose(); }

  const revised = staging + '-r3';
  fs.mkdirSync(revised);
  fs.writeFileSync(path.join(staging, 'reference.md'), 'retired');
  const nextDraft = await workspace(revised, inputs, undefined, '3');
  try {
    assert.equal((await nextDraft.run('read',{path:'reference.md'})).content[0].text,'frozen reference');
    await nextDraft.run('write',{path:'reference.md',content:'current'});
    assert.equal(fs.readFileSync(path.join(revised,'reference.md'),'utf8'),'current');
    assert.equal(fs.readFileSync(path.join(staging,'reference.md'),'utf8'),'retired');
  } finally { nextDraft.dispose(); }
  fs.unlinkSync(path.join(staging, 'reference.md'));
  const draft = await workspace(staging,inputs);
  try {
    const {run} = draft;
    const read = async (file,args={}) => (await run('read',{path:file,...args})).content[0].text;
    const nested = await run('codemode',{code:`return [await tools.list_files({path:'rules'}),
      await tools.read({path:'rules/retry.txt'}), await tools.read_input({path:'input.md'})]`});
    assert.match(nested.content.map(item => item.text).join(''),/retry\.txt.*retry later.*frozen/s);
    fs.writeFileSync(approved,'modified');
    await assert.rejects(run('read_input',{path:'input.md'}),/digest mismatch/);
    assert.equal(await read('reference.md'),'frozen reference');
    await run('write',{path:'reference.md',content:'first\nsecond\nlast'});
    const result = await run('edit',{path:'reference.md',edits:[{oldText:'second',newText:'draft'}]});
    assert.match(result.details.patch,/\+draft/);
    assert.match(await read('reference.md',{offset:2,limit:1}),/^draft\n.*offset=3/s);
    assert.equal(await read(path.join(root,'reference.md')),'frozen reference');
    assert.equal(await read('../../reference.md'),'frozen reference');
    fs.writeFileSync(path.join(root,"it's.txt"),'exact baseline');
    fs.writeFileSync('it’s.txt','alternate draft');
    assert.equal(await read("it's.txt"),'exact baseline');
    fs.writeFileSync('large.txt','');
    fs.truncateSync('large.txt',8_000_001);
    const listing=(await run('list_files',{measure:true})).content[0].text;
    assert.match(listing,/^reference\.md\t3 lines\t16 characters\t16 bytes$/m);
    assert.match(listing,/^large\.txt\tunmeasured$/m);
    assert.match(listing,/^rules\/$/m);
    assert.equal(fs.readFileSync(path.join(root,'reference.md'),'utf8'),'frozen reference');
  } finally { draft.dispose(); }
  console.log(`PASS Pi ${pi.VERSION} native tools, draft overlay, frozen inputs and measurements`);
} finally {
  process.chdir(original);
  fs.rmSync(home,{recursive:true,force:true});
}
