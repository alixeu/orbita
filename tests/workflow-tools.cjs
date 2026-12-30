// Exercise the same standalone extension Pi loads from a run's temporary directory.
// Run with node --test tests/workflow-tools.cjs and Pi on PATH.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { createRequire } = require('node:module');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { fileURLToPath } = require('node:url');

const cli = fs.realpathSync(process.env.PATH.split(path.delimiter)
  .map(dir => path.join(dir, 'pi')).find(p => fs.existsSync(p)));
const requirePi = createRequire(cli);
const { createJiti } = requirePi('jiti');
const jiti = createJiti(cli, { alias: {
  '@earendil-works/pi-coding-agent': path.resolve(path.dirname(cli), '../index.js'),
  '@earendil-works/pi-ai': fileURLToPath(createJiti(cli).esmResolve('@earendil-works/pi-ai')),
  typebox: requirePi.resolve('typebox'),
} });
const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pi-workflow-'));
const extension = path.join(directory, 'pi-tools.ts');
fs.copyFileSync(path.resolve(__dirname, '../assets/pi-tools.ts'), extension);
test.after(() => fs.rmSync(directory, {recursive:true, force:true}));

const schema = name => ({ name, description: `Use ${name}. Full contract.`,
  parameters: {type:'object', properties:{}, additionalProperties:false} });
const extra = ['orchestrator_capabilities', 'task_status', 'task_cancel',
  'thread_list', 'thread_read', 'thread_send', 'request_decision'];
const all = [...extra, 'delegate_task', 'update_plan'];
const workflow = { agent_workflow:true, task_id:'task', todo_list_enabled:true,
  workflow_tools:extra.map(schema), operations:['delegate_task', 'task_status', 'review_acceptance'].map(schema) };
const chat = { agent_chat:true, workflow_tools:all.map(schema) };

async function session(scope, respond) {
  const install = await jiti.import(extension, {default:true});
  const previous = process.env.ORBITA_CONTEXT;
  const tools = new Map(), commands = new Map(), hooks = {}, calls = [], messages = [];
  const active = ['read'];
  const pi = {
    on(name, fn) {
      const previous = hooks[name];
      hooks[name] = previous ? (...args) => previous(...args) ?? fn(...args) : fn;
    },
    registerCommand(name, command) { commands.set(name, command); },
    sendMessage(message, options) { messages.push({message, options}); },
    registerTool(tool) {
      assert.ok(!tools.has(tool.name), `Duplicate ${tool.name}`);
      tools.set(tool.name, tool);
      assert.notEqual(tool.exposure, 'deferred');
      if (tool.defaultActive !== false) active.push(tool.name);
    },
    getPendingNamespaces: () => [],
    getActiveTools: () => [...active],
    getAllTools: () => [...tools.values()],
    setActiveTools(names) { active.splice(0, active.length, ...names); },
  };
  try {
    process.env.ORBITA_CONTEXT = path.join(directory, 'context.json');
    fs.writeFileSync(process.env.ORBITA_CONTEXT, JSON.stringify({root:process.cwd(), token:'session', ...scope}));
    install(pi);
  } finally {
    if (previous === undefined) delete process.env.ORBITA_CONTEXT;
    else process.env.ORBITA_CONTEXT = previous;
  }
  await hooks.session_start?.();
  assert.deepEqual([...commands.keys()], ['orbita-protocol']);
  const signal = new AbortController().signal;
  const ui = { input(title, placeholder, options) {
    assert.equal(options.signal, signal);
    assert.equal(typeof placeholder, 'string');
    const body = JSON.parse(placeholder);
    calls.push({title, body});
    return respond(body);
  } };
  let serial = 0;
  const run = (name, args = {}, id = 'call-' + ++serial) =>
    tools.get(name).execute(id, args, signal, undefined, {ui});
  assert.ok(active.includes('codemode'));
  return {tools, hooks, active, calls, run, messages, protocol:commands.get('orbita-protocol').handler};
}

test('Pi role callbacks only forward the current event or its retry', async () => {
  const role_event = {id:'e1', phase:'review', kind:'review.requested'};
  const s = await session({...workflow, role_event});
  await s.protocol('stale ignored');
  await s.protocol('e1 current');
  await s.protocol('e1-retry retry');
  assert.deepEqual(s.messages, [role_event, {...role_event,id:'e1-retry',kind:'operation.incomplete'}].map((details,i) => ({
    message:{customType:'pi-loop.event', content:details.kind + (i ? '\nretry' : '\ncurrent'), display:true, details},
    options:{triggerTurn:true},
  })));
  const plain = await session(chat);
  await plain.protocol('e1 ignored');
  assert.deepEqual(plain.messages, []);
});

test('a restored role blocks inactive direct tools even if reactivated by another extension', async () => {
  const s = await session({...chat, role_active_tools:['codemode', 'read']});
  assert.deepEqual(s.active, ['codemode', 'read']);
  s.active.push('delegate_task');
  assert.equal(s.hooks.tool_call({toolName:'delegate_task', toolCallId:'bad'}).block, true);
  assert.equal(s.hooks.tool_call({toolName:'read', toolCallId:'ok'}), undefined);
});

test('ordinary chat registers live collaboration tools alongside Pi tools', async () => {
  const s = await session({...chat, operations:[schema('submit_result')]},
    ({name}) => JSON.stringify({name, version:2}));
  assert.deepEqual([...s.tools.keys()], ['codemode', ...all]);
  assert.deepEqual(s.active, ['read', 'codemode', ...all]);
  for (const [i, name] of all.entries()) {
    const args = name === 'update_plan' ? {plan:[{step:'确认',status:'in_progress'}]}
      : name === 'delegate_task' ? {task:'Check', references:[{thread_id:'th',message_id:'m2'}]} : {};
    const call_id = `pi-call-${i}`;
    const receipt = await s.run(name, args, call_id);
    assert.deepEqual(s.calls[i], {title:'orbita:workflow:session', body:{name, args, call_id}});
    const result = JSON.parse(receipt.content[0].text);
    assert.deepEqual(receipt.details, {workflow:{name, call_id, result}});
    assert.equal(receipt.terminate, undefined);
    assert.equal(s.tools.get(name).description, schema(name).description);
    assert.deepEqual(JSON.parse(JSON.stringify(s.tools.get(name).parameters)), schema(name).parameters);
  }
  assert.equal(s.tools.get('update_plan').executionMode, 'sequential');
});

test('only a named chat assistant appends its role to the current system prompt', async () => {
  const chat_role_prompt = 'critic (Reviewer)\nCheck the evidence.\n';
  const event = {systemPrompt:'Base instructions\n\nUser instructions', systemPromptOptions:{sections:{}}};
  const named = await session({...chat, chat_role_prompt});
  assert.deepEqual(await named.hooks.before_agent_start(event), {
    systemPrompt: `${event.systemPrompt}\n\n${chat_role_prompt}`,
  });
  for (const scope of [chat, {...workflow, chat_role_prompt}]) {
    const s = await session(scope);
    assert.equal(await s.hooks.before_agent_start?.(event), undefined);
  }
});

test('chat delegation forwards only registered team roles to the live host', async () => {
  const tool = schema('delegate_task');
  const args = {task:'Check', role:'critic'};
  const plain = await session(chat);
  assert.equal((await plain.run(tool.name, args)).isError, true);
  tool.parameters.properties = {task:{type:'string'}, role:{type:'string', enum:['critic']}};
  const team = await session({...chat, workflow_tools:[tool]}, () => JSON.stringify({error:'Host rejected'}));
  const receipt = await team.run(tool.name, args, 'named');
  assert.equal(receipt.details.error, 'Host rejected');
  for (const extra of [{role:'other'}, {model:'override'}, {prompt:'override'}]) {
    assert.equal((await team.run(tool.name, {...args, ...extra})).isError, true);
  }
  assert.deepEqual(team.calls, [{title:'orbita:workflow:session', body:{name:tool.name, args, call_id:'named'}}]);
});

test('a restored chat retains direct tools when Code Mode is added back', async () => {
  const s = await session(chat);
  s.active.splice(0, s.active.length, 'read', 'thread_send');
  await s.hooks.session_start();
  assert.deepEqual(s.active, ['read','thread_send','codemode']);
});

test('conflicting scopes fail closed and invalid task plans cannot create receipts', async () => {
  await assert.rejects(session({...workflow, ...chat}), /Conflicting/);
  const s = await session(workflow);
  const active = {step:'Verify',status:'in_progress'};
  for (const plan of [[], [active, active], [{...active,step:'a\nb'}], [{...active,status:'done'}]]) {
    const result = await s.run('update_plan', {plan});
    assert.equal(result.isError, true);
    assert.ok(result.details.error);
    assert.equal(result.details.todos, undefined);
    assert.equal(result.details.token, undefined);
  }
  assert.deepEqual(s.calls, []);
});

test('independent chats can reuse a Pi plan call ID without sharing results or client state', async () => {
  const previous = process.env.ORBITA_CONTEXT;
  const sessions = await Promise.all(['one','two'].map(token => session({...chat, token},
    ({args}) => JSON.stringify({thread_id:token, plan:args.plan, version:1}))));
  assert.equal(process.env.ORBITA_CONTEXT, previous);
  const plans = ['one','two'].map(step => [{step, status:'in_progress'}]);
  const results = await Promise.all(sessions.map((s, index) => s.run('update_plan', {plan:plans[index]}, 'same')));
  for (const [i, token] of ['one','two'].entries()) {
    assert.equal(sessions[i].calls[0].title, `orbita:workflow:${token}`);
    assert.deepEqual(results[i].details.workflow.result, {thread_id:token,plan:plans[i],version:1});
  }
});

const staged = (mode = 'async') => ({status:'staged', recorded:false, mode, should_yield:mode === 'wait',
  task_id:'n_' + 'a'.repeat(32), thread_id:'n_' + 'a'.repeat(32)});

test('workflow tools supersede stale names and preserve authenticated delegation, Todo and business receipts', async () => {
  const s = await session({...workflow, workflow_tools:all.map(schema),
    operations:[...workflow.operations, schema('update_plan')]}, ({name, args}) =>
      JSON.stringify(name === 'delegate_task' ? staged(args.mode) : {status:'running'}));
  for (const name of [...all, 'review_acceptance', 'read_evidence']) assert.ok(s.active.includes(name));
  s.hooks.message_end({message:{role:'assistant', content:[{type:'toolCall', name:'delegate_task'}]}});
  const status = await s.run('task_status', {task_id:'child'});
  assert.equal(status.terminate, undefined);
  assert.equal(status.details.workflow.result.status, 'running');
  const args = {title:'Audit scope', task:'Check', role:'critic', references:[{message_id:17}]};
  const dispatch = await s.run('delegate_task', args, 'dispatch');
  const {task_id, thread_id, mode} = staged();
  assert.equal(dispatch.terminate, undefined);
  const receipt = JSON.parse(dispatch.content[0].text);
  assert.deepEqual({...receipt, message:undefined}, {...staged(), message:undefined});
  assert.match(receipt.message, /only after clean settlement/);
  await assert.rejects(s.run('review_acceptance'), /End the delegation turn/);
  assert.deepEqual(dispatch.details, {token:'session', dispatch:true,
    operation:{name:'delegate_task',args, delegation:{task_id,thread_id,mode}}});
  const plan = await s.run('update_plan', {plan:[{step:' Verify ',status:'in_progress'}]});
  assert.deepEqual(plan.details, {token:'session',todos:[{text:'Verify',status:'in_progress'}]});
  assert.equal(plan.terminate, undefined);
  assert.deepEqual(s.calls, [{title:'orbita:workflow:session',body:{name:'task_status',args:{task_id:'child'},call_id:'call-1'}},
    {title:'orbita:orch:session', body:{name:'delegate_task',args,call_id:'dispatch'}}]);
  const business = await session(workflow);
  assert.equal(business.tools.has('tool_search'), false);
  assert.deepEqual(new Set(business.active), new Set(['read', ...business.tools.keys()]));
  assert.deepEqual(business.calls, []);
  assert.equal((await business.run('review_acceptance')).details.operation.name, 'review_acceptance');
  assert.equal(s.tools.get('delegate_task').executionMode, 'sequential');
});

test('chat yields the batch only after host acceptance and workflow rejects yield', async () => {
  const args = {task:'Check',mode:'yield'};
  const formal = await session(workflow);
  await assert.rejects(formal.run('delegate_task', args));
  assert.deepEqual(formal.calls, []);
  for (const receipt of [{error:'denied'}, {status:'pending'}, {status:'pending',should_yield:true}]) {
    const s = await session(chat, ({args}) => JSON.stringify(args.mode === 'yield' ? receipt : {status:'pending'}));
    const first = await s.run('delegate_task', {task:'First',mode:'async'});
    s.hooks.tool_execution_end({result:first});
    const last = await s.run('delegate_task', args);
    s.hooks.tool_execution_end({result:last});
    assert.equal(first.terminate, receipt.should_yield);
    assert.equal(last.terminate, receipt.should_yield);
  }
});

test('wait yields the whole mixed batch while async lets the caller continue', async () => {
  for (const sibling of ['thread_send','read_submission']) {
    const s = await session({...workflow, operations:[...workflow.operations,schema(sibling)]}, ({name,args}) =>
      JSON.stringify(name === 'delegate_task' ? staged(args.mode) : {status:'running'}));
    const delegate = mode => ({type:'toolCall',name:'delegate_task',arguments:{mode,task:'Check'}});
    const announce = (...modes) => s.hooks.message_end({message:{role:'assistant', content:modes.map(delegate)}});
    const finish = async (toolName, args, toolCallId) => {
      const result = await s.run(toolName, args, toolCallId);
      await s.hooks.tool_execution_end({toolName,toolCallId,result});
      return result;
    };
    announce('async', 'wait');
    const batch = [await finish('task_status', {task_id:'other'}, 'status')];
    for (const mode of ['async','wait']) {
      const call = await finish('delegate_task', delegate(mode).arguments, 'id-' + mode);
      batch.push(call);
      assert.equal(call.details.operation.delegation.mode, mode);
      assert.equal(JSON.parse(call.content[0].text).recorded, false);
    }
    batch.push(await finish('update_plan', {plan:[{step:'Verify',status:'in_progress'}]}, 'plan'));
    batch.push(await finish(sibling, {}, 'sibling'));
    for (const result of batch) assert.equal(result.terminate, true);
    announce('async');
    assert.equal((await finish('delegate_task', delegate('async').arguments, 'next')).terminate, undefined);
    assert.equal((await finish(sibling, {}, 'other')).terminate, undefined);
  }
});

test('host can require a wait when a role is delegated without a mode', async () => {
  const s = await session(workflow, () => JSON.stringify(staged('wait')));
  const args = {role:'critic', title:'Audit', task:'Review changes'};
  const result = await s.run('delegate_task', args);
  assert.equal(result.terminate, true);
  assert.deepEqual(result.details.operation.args, args);
  assert.equal(result.details.operation.delegation.mode, 'wait');
});

test('workflow refuses unconfirmed reservations and invalid task or thread pairings', async () => {
  for (const raw of [undefined, '{}', '{"error":"invalid role"}', '{"ok":true}', JSON.stringify(staged('wait')),
      JSON.stringify({...staged(),recorded:true}), JSON.stringify({...staged(),thread_id:null}),
      JSON.stringify({...staged(),should_yield:true}), JSON.stringify({...staged(),thread_id:'n_'+'b'.repeat(32)}),
      JSON.stringify({...staged(),task_id:'b'.repeat(32)}),
      JSON.stringify({...staged(), task_id:'a'.repeat(32), thread_id:'b'.repeat(32)})]) {
    const s = await session(workflow, () => raw);
    await assert.rejects(s.run('delegate_task', {task:'Check',mode:'async'}));
    if (raw !== JSON.stringify(staged('wait'))) await assert.rejects(s.run('delegate_task', {task:'Check'}));
  }
  const s = await session(workflow);
  await assert.rejects(s.run('delegate_task', {task:'Check',mode:null}));
  for (const id of ['', ' ']) await assert.rejects(s.run('delegate_task', {task:'Check'}, id));
  assert.equal(s.calls.length, 0);
  const nested = {...staged(),task_id:'a'.repeat(32)};
  const valid = await session(workflow, () => JSON.stringify(nested));
  const result = await valid.run('delegate_task', {task:'Implement'});
  assert.deepEqual(result.details.operation.delegation, {mode:'async',task_id:nested.task_id,thread_id:nested.thread_id});
});

test('formal acceptance receives source ranges only from successful workspace reads', async () => {
  const s = await session(workflow);
  const input = {path:path.relative(process.cwd(), __filename), offset:3};
  const read = {toolName:'read', input, content:[{type:'text',text:'a\nb\n'}]};
  assert.deepEqual(s.hooks.tool_result(read).details.source_read,
    {path:input.path, first_line:3, last_line:4, truncated:false});
  for (const change of [{isError:true}, {toolName:'thread_read'}, {input:{path:extension}},
      {details:{truncation:{firstLineExceedsLimit:true,outputLines:1}}}]) {
    assert.equal(s.hooks.tool_result({...read,...change}), undefined);
  }
});

test('only pending decisions yield, answers retain question order and custom text', async () => {
  const questions = [{header:'选型',question:'选哪个？',multiSelect:false,options:[{label:'SQLite'}]},
    {header:'范围',question:'支持哪些？',multiSelect:true,options:[{label:'离线'}]}];
  const answers = [{header:'选型',selected:['SQLite'],other:null},{header:'范围',selected:['离线'],other:'导出'}];
  for (const scope of [workflow, chat]) {
    const s = await session(scope, ({name,call_id}) => JSON.stringify({request_id:'r',
      waiting:name === 'task_status' || call_id === 'ask', answers:call_id === 'ask' ? [] : answers}));
    assert.equal((await s.run('request_decision', {questions}, 'ask')).terminate, true);
    assert.deepEqual(s.calls[0].body.args, {questions});
    const resumed = await s.run('request_decision', {questions}, 'resume');
    assert.equal(resumed.terminate, undefined);
    assert.deepEqual(JSON.parse(resumed.content[0].text).answers, answers);
    assert.equal((await s.run('task_status', {task_id:'child'})).terminate, undefined);
  }
});

test('failed, interrupted and malformed calls never become accepted operations', async () => {
  for (const raw of [undefined, '', 'invalid', 'null', '[]', '{"error":"unknown task"}', '{"ok":false,"message":"stale"}']) {
    const s = await session(chat, () => raw);
    const result = await s.run('thread_send', {to:'peer',message:'hello'});
    assert.equal(result.isError, true);
    assert.ok(result.details.error);
    assert.equal(result.details.operation, undefined);
    assert.equal(result.terminate, undefined);
    assert.deepEqual(JSON.parse(result.content[0].text), result.details.workflow.result);
  }
  const s = await session(workflow);
  assert.equal((await s.run('thread_list', {}, '')).isError, true);
  assert.equal(s.calls.length, 0);
});

test('a missing or invalid workflow flag cannot stage delegation, even with stale schemas', async () => {
  for (const agent_workflow of [undefined, false, 'true']) {
    const s = await session({...workflow, agent_workflow,
      operations:[...workflow.operations, schema('follow_up')]});
    for (const name of ['thread_read','tool_search','delegate_task','follow_up','task_status']) assert.equal(s.tools.has(name), false);
    assert.equal(s.hooks.message_end, undefined);
    assert.ok(s.active.includes('review_acceptance'));
    assert.deepEqual(s.calls, []);
  }
});

test('removed tools cannot be reactivated by supplied schemas', async () => {
  const stale = ['submit_result','correct_submission','web_research','enable_web_search','send_message','manage_task'];
  const tools = stale.map(schema);
  for (const scope of [chat,workflow]) {
    const s = await session({...scope, workflow_tools:[...scope.workflow_tools,...tools],
      operations:[...(scope.operations ?? []),...tools]});
    for (const name of stale) assert.equal(s.tools.has(name), false);
  }
});

test('chat and workflow delegation refuse context transfer before RPC', async () => {
  for (const scope of [chat, workflow]) {
    const s = await session(scope, () => assert.fail('Context must not leave the session'));
    for (const extra of [{pass_context:true}, {pass_context:false}, {context:'private'}]) {
      const call = s.run('delegate_task', {task:'Check', ...extra});
      if (scope === chat) assert.equal((await call).isError, true);
      else await assert.rejects(call, /references/);
    }
    assert.deepEqual(s.calls, []);
  }
});

test('thread messaging and status use only live workflow RPC, including rejected attempts', async () => {
  const names = ['thread_send','task_status'];
  const s = await session({...workflow, operations:[schema('send_message'),schema('task_status')]}, ({args}) =>
    JSON.stringify(args.stale ? {ok:false,code:'stale',attempt_id:'attempt'} : {text:'delivered'}));
  assert.equal(s.tools.has('send_message'), false);
  for (const name of names) {
    const ok = await s.run(name);
    assert.equal(ok.details.workflow.result.text, 'delivered');
    assert.equal(ok.details.operation, undefined);
    const rejected = await s.run(name,{stale:true});
    assert.equal(rejected.isError, true);
    assert.equal(rejected.details.operation, undefined);
    assert.deepEqual(rejected.details.workflow.result,{ok:false,code:'stale',attempt_id:'attempt'});
  }
  assert.equal(s.calls.length, 4);
  assert.ok(s.calls.every(call => call.title === 'orbita:workflow:session'));
});
