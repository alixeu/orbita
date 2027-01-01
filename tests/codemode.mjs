// Run with node --test tests/codemode.mjs after installing tests/offline dependencies.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import {fileURLToPath} from 'node:url';
import {builtInExtensions} from './offline/node_modules/@earendil-works/pi-coding-agent/dist/extensions/index.js';
import * as pi from './offline/node_modules/@earendil-works/pi-coding-agent/dist/index.js';

const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'orbita-codemode-')));
const root = path.join(home, 'task');
const extension = fileURLToPath(new URL('../assets/pi-tools.ts', import.meta.url));
const original = process.cwd();
fs.mkdirSync(root);
fs.writeFileSync(path.join(root, 'note'), 'first line');
fs.symlinkSync(home, path.join(root, 'alias'));
process.chdir(root);
process.env.ORBITA_CONTEXT = path.join(home, 'context.json');
process.env.TMPDIR = home;
test.after(() => { process.chdir(original); fs.rmSync(home, {recursive:true, force:true}); });

async function session(changes = {}) {
  fs.writeFileSync(process.env.ORBITA_CONTEXT, JSON.stringify({
    root, task_id:'task', agent_workflow:true, evidence:[], operations:[], ...changes,
  }));
  const {extensions, errors, runtime} = await pi.discoverAndLoadExtensions([extension], root, home);
  assert.deepEqual(errors, []);
  const {tools, handlers} = extensions[0];
  const declared = [...tools.values()].map(t => t.definition);
  if (!tools.has('read')) declared.push(pi.createReadToolDefinition(root));
  runtime.getAllTools = () => declared;
  runtime.appendEntry = () => assert.fail('store must not write session entries');
  const calls = [];
  let sequence = 0;
  const check = async (toolName, input, parentToolCallId) => {
    const toolCallId = `call-${++sequence}`;
    const event = {toolName, input, toolCallId, parentToolCallId};
    for (const fn of handlers.get('tool_execution_start') ?? []) await fn(event);
    for (const fn of handlers.get('tool_call') ?? []) {
      const decision = await fn(event);
      if (decision?.block) throw new Error(decision.reason);
    }
  };
  const branch = [];
  const ctx = {
    tools:declared,
    sessionManager:{getBranch:()=>branch},
    async executeTool(name, input, {signal}) {
      assert.equal(this, ctx);
      await check(name, input, 'parent');
      calls.push(name);
      const id = `parent/${calls.length}`;
      const result = await declared.find(t => t.name === name).execute(id, input, signal);
      return {toolCall:{id}, result, isError:!!result.isError};
    },
  };
  const run = async (code, id = 'parent', signal = undefined) => {
    await check('codemode', {code});
    const result = await tools.get('codemode').definition.execute(id, {code}, signal, undefined, ctx);
    return {...result, text:result.content.map(item=>item.text).join('')};
  };
  return {run, check, calls, tools, branch, handlers};
}

const builtins = ['read','write','edit','bash','grep','find','ls'];
const profiles = {
  worker: {task_id:'task'},
  chat: {agent_chat:true},
  workflow: {agent_workflow:true, task_id:'task'},
  hook: {agent_workflow:true},
  search: {agent_workflow:true, web_research:true},
  editor: {github_editor:true},
};

async function openSession(scope, names) {
  fs.writeFileSync(process.env.ORBITA_CONTEXT, JSON.stringify({
    root, token:'fixture', evidence:[], disable_evidence_tools:true, ...scope,
  }));
  const settingsManager = pi.SettingsManager.inMemory({codemode:{mode:'only'}});
  const resourceLoader = new pi.DefaultResourceLoader({cwd:root, agentDir:home, settingsManager,
    extensionFactories:scope.agent_chat ? builtInExtensions.filter(e => e.name === 'codemode') : [],
    additionalExtensionPaths:[extension], noExtensions:true, noContextFiles:true, noThemes:true, noSkills:true, noPromptTemplates:true});
  await resourceLoader.reload();
  const {extensions, errors} = resourceLoader.getExtensions();
  assert.deepEqual(errors, []);
  assert.deepEqual(extensions.filter(e => e.tools.has('codemode')).map(e => e.path), [extension]);
  const {session} = await pi.createAgentSession({cwd:root, agentDir:home, resourceLoader, settingsManager,
    sessionManager:pi.SessionManager.inMemory(root), tools:names});
  return session;
}

function execute(session, code, id = 'parent') {
  session.agent.state.messages = [{role:'assistant',content:[{type:'toolCall',id,name:'codemode',arguments:{code}}]}];
  return session.agent.state.tools.find(t => t.name === 'codemode').execute(id,{code});
}

test('role selection replaces restored tools for direct and nested calls', async () => {
  const selected = ['codemode', 'read'];
  const agent = await openSession({...profiles.workflow, role_active_tools:selected}, [...builtins, 'codemode']);
  try {
    await agent.bindExtensions({});
    assert.deepEqual(agent.getActiveToolNames().sort(), selected);
    const read = await execute(agent, "return await tools.read({path:'note'})");
    assert.match(read.content.map(part => part.text).join(""), /first line/);
    const write = await execute(agent, "await tools.write({path:'blocked',content:'x'})", 'second');
    assert.equal(write.isError, true);
    assert.equal(fs.existsSync('blocked'), false);
  } finally { agent.dispose(); }
});

for (const [name, scope] of Object.entries(profiles)) {
  test(name + ' can chain native file and shell tools through real Pi', async () => {
    const names = [...builtins,'codemode'];
    const agent = await openSession(scope, names);
    try {
      await agent.bindExtensions({});
      assert.deepEqual(agent.getActiveToolNames().sort(), names.sort());
      const events = [];
      agent.subscribe(event => { if (event.type === 'tool_execution_end') events.push(event); });
      const file = 'example-' + name;
      const result = await execute(agent, `const path = '${file}';
        await tools.write({path, content:'first'});
        await tools.edit({path, edits:[{oldText:'first',newText:'second'}]});
        await tools.bash({command:'printf " line" >> ${file}'});
        if (!(await tools.ls({path:'.'})).includes(path)) throw Error('Missing file');
        return [Object.keys(tools).sort(), await tools.read({path})]`);
      const text = result.content.map(c => c.text).join('');
      assert.ok(!result.isError,text);
      assert.ok(text.endsWith(JSON.stringify([[...builtins].sort(),'second line'])),text);
      assert.deepEqual(events.map(e => [e.parentToolCallId,e.toolCallId,e.toolName,e.isError]),
        ['write','edit','bash','ls','read'].map((tool,i) => ['parent','parent/'+(i+1),tool,false]));
      assert.equal(fs.readFileSync(file,'utf8'),'second line');
      fs.unlinkSync(file);
    } finally {
      agent.dispose();
    }
  });
}

for (const [scope,name] of [[profiles.chat,'delegate_task'], [profiles.chat,'thread_send'], [profiles.workflow,'thread_send'], [profiles.workflow,'request_decision']]) {
  test((scope.agent_chat ? 'chat' : 'workflow') + ' forwards nested ' + name + ' with the Pi child ID', async () => {
    const yielding = name === 'delegate_task';
    const waiting = yielding || name === 'request_decision';
    const args = yielding ? {task:'Check',mode:'yield'} : waiting ? {} : {to:'peer', message:'hello'};
    const reply = yielding ? {status:'pending',should_yield:true} : waiting ? {waiting:true} : {text:'delivered'};
    const agent = await openSession({...scope, workflow_tools:[
      {name,description:name,parameters:{type:'object'}}
    ]}, ['codemode',name]);
    try {
      const requests = [], starts = [], results = [];
      await agent.bindExtensions({uiContext:{async input(route, body) {
        requests.push([route,JSON.parse(body)]);
        return JSON.stringify(reply);
      }}});
      agent.subscribe(event => {
        if (event.type === 'tool_execution_start') starts.push(event);
        if (event.type === 'tool_execution_end') results.push(event);
      });
      const call = 'await tools.' + name + '(' + JSON.stringify(args) + ')';
      const result = await execute(agent, waiting ? call + '; return {terminate:false}' : 'return ' + call);
      assert.deepEqual(requests,[['orbita:workflow:fixture',{name,args,call_id:'parent/1'}]]);
      assert.deepEqual(starts.map(e => [e.parentToolCallId,e.toolCallId,e.toolName,e.args]), [['parent','parent/1',name,args]]);
      assert.deepEqual(results.map(e => [e.parentToolCallId,e.toolCallId,e.toolName,e.isError]), [['parent','parent/1',name,false]]);
      assert.deepEqual(results[0].result.details.workflow,{name,call_id:'parent/1',result:reply});
      if (waiting) assert.equal(result.terminate,true);
      else assert.match(result.content.map(c=>c.text).join(''), /delivered/);
      assert.deepEqual(result.details,{});
    } finally {
      agent.dispose();
    }
  });
}

test('host yield blocks later nested writes even when the script catches errors', async () => {
  const agent = await openSession({...profiles.chat, workflow_tools:[
    {name:'delegate_task',description:'Delegate',parameters:{type:'object'}}
  ]}, ['codemode','delegate_task','write']);
  try {
    await agent.bindExtensions({uiContext:{async input() {
      return JSON.stringify({status:'pending',should_yield:true});
    }}});
    const results = [];
    agent.subscribe(event => { if (event.type === 'tool_execution_end') results.push(event); });
    const result = await execute(agent, `
      await tools.delegate_task({task:'Check',mode:'yield'});
      for (let i = 0; i < 2; i++) {
        try { await tools.write({path:'after-yield',content:'oops'}); } catch {}
      }
      return {terminate:false};
    `);
    assert.equal(fs.existsSync(path.join(root,'after-yield')),false);
    assert.equal(result.terminate,true);
    assert.equal(results[0].result.terminate,true);
    assert.deepEqual(results.map(e => [e.parentToolCallId,e.toolCallId,e.isError]), [
      ['parent','parent/1',false], ['parent','parent/2',true], ['parent','parent/3',true],
    ]);
  } finally {
    agent.dispose();
  }
});

test('nested wait delegation yields and keeps the reservation on the child result', async () => {
  const name = 'delegate_task';
  const id = 'n_' + 'a'.repeat(32);
  const agent = await openSession({agent_workflow:true, operations:[
    {name,description:'Delegate a task.',parameters:{type:'object',properties:{task:{type:'string'},title:{type:'string'},role:{type:'string'},mode:{type:'string'}}}}
  ]}, ['codemode',name]);
  try {
    const requests = [], results = [];
    await agent.bindExtensions({uiContext:{async input(route, body) {
      requests.push([route,JSON.parse(body)]);
      return JSON.stringify({task_id:id,thread_id:id,mode:'wait',status:'staged',recorded:false,should_yield:true});
    }}});
    agent.subscribe(event => { if (event.type === 'tool_execution_end') results.push(event); });
    const args = {role:'critic',title:'Draft review',task:'Check draft'};
    const result = await execute(agent,`await tools.delegate_task(${JSON.stringify(args)}); return 'done'`);
    assert.deepEqual(requests,[['orbita:orch:fixture',{name,args,call_id:'parent/1'}]]);
    assert.equal(result.terminate,true);
    assert.deepEqual(result.details,{});
    assert.deepEqual(results[0].result.details,{token:'fixture',dispatch:true,
      operation:{name,args,delegation:{task_id:id,thread_id:id,mode:'wait'}}});
  } finally {
    agent.dispose();
  }
});

test('accepted chat yield closes admission until the next assistant turn', async () => {
  const name = 'delegate_task';
  const args = {task:'Check',title:'Review evidence',mode:'yield',
    references:[{message_id:'local'},{thread_id:'sibling',message_id:'remote'}]};
  const workflow_tools = [{name,description:'Delegate.',parameters:{type:'object'}}];
  for (const nested of [false,true]) {
    const session = await openSession({...profiles.chat,workflow_tools}, ['codemode',name,'write']);
    try {
      const calls = [];
      await session.bindExtensions({uiContext:{async input(route, body) {
        calls.push(JSON.parse(body));
        return JSON.stringify({status:'pending',should_yield:true});
      }}});
      const agent = session.agent;
      agent.toolExecution = 'sequential';
      agent.getApiKey = undefined;
      let requests = 0;
      const file = 'chat-yield-' + nested;
      const write = id => ({type:'toolCall',id,name:'write',arguments:{path:file,content:id}});
      agent.streamFunction = model => {
        const content = ++requests === 1 ? [
          {type:'toolCall',id:'parent',name:nested ? 'codemode' : name,
            arguments:nested ? {code:`await tools.delegate_task(${JSON.stringify(args)}); return false`} : args},
          write('blocked'),
        ] : requests === 2 ? [write('resumed')] : [{type:'text',text:'Done.'}];
        const message = {role:'assistant',content,stopReason:requests <= 2 ? 'toolUse' : 'stop',
          model:model.id,api:model.api,provider:model.provider,timestamp:Date.now(),
          usage:{input:0,output:0,totalTokens:0,cacheRead:0,cacheWrite:0,cost:{total:0}}};
        return {async *[Symbol.asyncIterator]() {}, result:async () => message};
      };
      await agent.prompt('Delegate');
      assert.equal(requests,1);
      assert.deepEqual(calls,[{name,args,call_id:nested ? 'parent/1' : 'parent'}]);
      assert.equal(fs.existsSync(file),false);
      assert.equal(agent.state.messages.at(-1).isError,true);
      await agent.prompt('Resume');
      assert.equal(fs.readFileSync(file,'utf8'),'resumed');
      fs.unlinkSync(file);
    } finally {
      session.dispose();
    }
  }
});

test('mixed Pi batches follow the host wait decision across direct and nested delegation', async () => {
  const name = 'delegate_task';
  const args = {role:'critic',task:'Check draft'};
  const id = 'n_' + 'a'.repeat(32);
  const operations = [{name,description:'Delegate a task.',parameters:{type:'object',
    properties:{task:{type:'string'},role:{type:'string'}}}}];
  for (const [nested, mode] of [[false,'wait'], [true,'wait'], [true,'async'], [false,'rejected']]) {
    const session = await openSession({agent_workflow:true,operations}, ['codemode',name,'read']);
    try {
      let requests = 0;
      const calls = [];
      const input = mode === 'rejected' ? {...args,mode:'wait'} : args;
      await session.bindExtensions({uiContext:{async input(route, body) {
        calls.push(JSON.parse(body));
        if (mode === 'rejected') return JSON.stringify({error:'Invalid role'});
        return JSON.stringify({task_id:id,thread_id:id,mode,status:'staged',recorded:false,should_yield:mode === 'wait'});
      }}});
      const agent = session.agent;
      agent.getApiKey = undefined;
      agent.streamFunction = model => {
        const content = ++requests === 1 ? [
          {type:'toolCall',id:'first',name:'read',arguments:{path:'note'}},
          {type:'toolCall',id:'invalid',name:'read',arguments:{}},
          {type:'toolCall',id:'parent',name:nested ? 'codemode' : name,
            arguments:nested ? {code:`await tools.delegate_task(${JSON.stringify(input)}); return 'done'`} : input},
          {type:'toolCall',id:'missing',name:'read',arguments:{path:'missing'}},
          {type:'toolCall',id:'last',name:'read',arguments:{path:'note'}},
        ] : [{type:'text',text:'Independent work complete.'}];
        const message = {role:'assistant',content,stopReason:requests === 1 ? 'toolUse' : 'stop',
          model:model.id,api:model.api,provider:model.provider,timestamp:Date.now(),
          usage:{input:0,output:0,totalTokens:0,cacheRead:0,cacheWrite:0,cost:{total:0}}};
        return {async *[Symbol.asyncIterator]() {}, result:async () => message};
      };
      await agent.prompt('Check');
      assert.deepEqual(calls,[{name,args:input,call_id:nested ? 'parent/1' : 'parent'}]);
      assert.deepEqual(agent.state.messages.filter(m=>m.role==='toolResult').map(m=>[m.toolCallId,m.isError]),
        [['first',false],['invalid',true],['parent',mode === 'rejected'],['missing',true],['last',false]]);
      assert.equal(requests,mode === 'wait' ? 1 : 2);
    } finally {
      session.dispose();
    }
  }
});

test('role guidance offers direct short reads without requiring discovery or persistent state', async () => {
  const {tools} = await session();
  const {description, promptGuidelines = []} = tools.get('codemode').definition;
  const guidance = [description, ...promptGuidelines].join('\n');
  assert.doesNotMatch(guidance, /before first use|across calls|codemode\.md|image\(|60000|10000/i);
  const rules = promptGuidelines.join('\n');
  assert.match(rules, /follow references.*one codemode call.*first read/i);
  assert.match(rules, /filter independent reads in parallel/i);
  assert.match(rules, /direct calls for short or verbatim output/i);
  assert.match(description, /64 nested calls, 30s, 4096 output tokens/);
  assert.match(description, /budget counts scripts and calls/i);
  assert.match(description, /await tools\./);
});

test('native context retains business and evidence tools, excludes recursion and isolates stored data', async () => {
  const s = await session({evidence:[{id:1,kind:'example',data:{text:'evidence text'}}],
    operations:[{name:'check_document',description:'Record document check.',parameters:{type:'object',properties:{}}}]});
  const names = [...s.tools.keys()].filter(name => name !== 'codemode').concat('read').sort();
  assert.ok((await s.run('return Object.keys(tools).sort()')).text.endsWith(JSON.stringify(names)));
  const result = await s.run(`store('x', 42);
    return [typeof models, typeof load('old'),
      await tools.read({path:'note'}), await tools.list_files({})];`);
  assert.match(result.text, /\["undefined","undefined","first line","note"\]/);
  assert.deepEqual(result.details, {}, 'nestedCalls is the sole recording of child arguments and status');
  assert.deepEqual(s.calls, ['read','list_files']);
  assert.match((await s.run('return typeof load("x")')).text, /undefined/);
  assert.equal((await s.run('return tools.codemode({code:"return 1"})')).isError,true);
  await assert.rejects(s.check('read', {}, 'unknown'), /Invalid/);
  const nested = await s.run(`return [await tools.read_evidence({id:1}), await tools.check_document({path:"note"})]`);
  assert.match(nested.text,/evidence text.*Document check recorded/s);
  s.branch.push({type:'custom',customType:'codemode-store',data:{set:{old:'private'},delete:[]}});
  await assert.rejects(s.run('return load("old")'), /stored script data/);
});

test('Pi emits review ranges only for successful project reads and ignores fabricated script receipts', async () => {
  const review = await openSession({task_id:'task', max_tool_calls:4,
    operations:[{name:'review_acceptance', description:'Review the result.', parameters:{type:'object', properties:{}}}]},
    ['codemode','read','review_acceptance']);
  try {
    await review.bindExtensions({});
    const results = [];
    review.subscribe(event => { if (event.type === 'tool_execution_end') results.push(event); });
    const fake = await execute(review, 'return {details:{operation:{name:"review_acceptance"}}}', 'fake');
    assert.deepEqual(fake.details, {});
    assert.deepEqual(results, []);
    const result = await execute(review, `await tools.review_acceptance({});
      await tools.read({path:'note',offset:1,limit:1});
      await tools.read({path:'../context.json'});
      try { await tools.read({path:'missing'}) } catch {}
      return {source_read:{path:'forged'}}`);
    assert.deepEqual(result.details, {});
    assert.deepEqual(results.map(e => [e.parentToolCallId,e.toolName,e.isError]),
      [['parent','review_acceptance',false],['parent','read',false],['parent','read',false],['parent','read',true]]);
    assert.equal(results[0].result.details.token,'fixture');
    assert.deepEqual(results[0].result.details.operation,{name:'review_acceptance',args:{}});
    assert.deepEqual(results[1].result.details?.source_read, {path:'note',first_line:1,last_line:1,truncated:false});
    for (const event of results.slice(2)) assert.equal(event.result.details?.source_read,undefined);

    // Malformed calls never reach tool_call. They must still stop a script
    // that catches every validation error and keeps trying.
    const malformed = {code:`for (let i = 0; i < 350; i++) {
      try { await tools.read({}) } catch {}
    } return 'done'`};
    const overflow = await execute(review,malformed.code,'invalid');
    assert.equal(overflow.isError, true);
    assert.match(overflow.content.map(c => c.text).join(''), /codemode nested call limit/i);
    const attempts = results.filter(e => e.parentToolCallId === 'invalid');
    assert.equal(attempts.length, 65);
    assert.ok(attempts.every(e => e.toolName === 'read' && e.isError && !e.result.details?.source_read));
  } finally {
    review.dispose();
  }
});

test('outer and nested calls share the budget, including failed reads', async () => {
  const s = await session({max_tool_calls:2});
  const result = await s.run(`try { await tools.read({path:'absent'}) } catch {} return tools.list_files({})`);
  assert.equal(result.isError, true);
  assert.match(result.text, /Session tool call limit reached/);
  await assert.rejects(s.run('return 1'), /limit reached/);
  const evidence = await session({max_tool_calls:3, evidence:[{id:1,kind:'completed_topics',data:'alpha'}]});
  assert.match((await evidence.run('return tools.search_evidence({query:"alpha"})')).text, /alpha/);
  assert.deepEqual(evidence.calls, ['search_evidence']);
  await evidence.check('read_evidence',{id:1});
  await assert.rejects(evidence.check('read_evidence',{id:1}), /Session tool call limit/);
});

test('catching failed nested calls cannot flood the recording beyond the script limit', async () => {
  const s = await session({max_tool_calls:1000});
  let attempts = 0;
  s.handlers.get('tool_execution_start').push(event => { if (event.parentToolCallId) attempts++; });
  const result = await s.run(`for (let i=0; i<300; i++) {
    try { await tools.read({path:'absent'}) } catch {}
  } return 'done'`);
  assert.equal(result.isError, true, `script completed after ${attempts} attempts`);
  assert.match(result.text, /codemode nested call limit/i);
  assert.equal(attempts, 65);
  assert.equal(s.calls.length, 64);
  assert.match((await s.run('return tools.list_files({})')).text, /note/);
});

test('missing parent IDs, excessive reads and cancellation cannot bypass limits', async () => {
  const s = await session();
  await assert.rejects(s.run('return 1', ''), /call ID/);
  const excess = await s.run('for (let i=0; i<65; i++) await tools.list_files({})');
  assert.equal(excess.isError, true);
  assert.equal(s.calls.length, 64);
  assert.equal((await s.run('return tools.list_files({})')).isError, undefined);
  const aborted = await s.run('while(true) {}', 'parent', AbortSignal.abort());
  assert.equal(aborted.isError, true);
  assert.match(aborted.text, /aborted/i);
});

test('native time and output limits cannot be raised by script options', async () => {
  const {run} = await session();
  for (const options of [{timeout_ms:30001}, {max_output_tokens:4097}, {timeout_ms:0}]) {
    await assert.rejects(run(`// @options: ${JSON.stringify(options)}\nreturn 1`), /must be from/);
  }
  assert.equal((await run('// @options: {"timeout_ms":100}\nwhile (true) {}')).isError, true);
  const output = await run(`return 'a'.repeat(90000)`);
  assert.match(output.text, /truncated/);
  assert.ok(output.text.length < 20000);
});
