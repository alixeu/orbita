// Run with `node --test tests/web-research.cjs` using the same installed Pi as the worker.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { fileURLToPath } = require('node:url');
const { createRequire } = require('node:module');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const pi = process.env.PATH.split(path.delimiter).map(dir => path.join(dir, 'pi')).find(p => fs.existsSync(p));
const cli = fs.realpathSync(pi);
const requireFromPi = createRequire(cli);
const { createJiti } = requireFromPi('jiti');
// pi-ai exposes only an ESM import. Resolve it from the same installation as Pi.
const alias = {
  '@earendil-works/pi-ai': fileURLToPath(createJiti(cli).esmResolve('@earendil-works/pi-ai')),
  '@earendil-works/pi-coding-agent': path.resolve(path.dirname(cli), '../index.js'),
  typebox: requireFromPi.resolve('typebox'),
};
const file = path.resolve(__dirname, '../assets/pi-tools.ts');

const native = {agent_workflow:true, web_research:true};

test('development acceptance can accompany a split without relaxing draft isolation', async () => {
  const setup = (...names) => worker({
    agent_workflow:true, task_id:'task',
    operations:names.map(name => ({name, description:name, parameters:{type:'object'}}))
  }, (route, raw) => {
    assert.equal(route, 'orbita:orch:session');
    const {name, args, call_id} = JSON.parse(raw);
    assert.equal(name, 'delegate_task');
    assert.equal(call_id, 'test-2');
    const id = 'a'.repeat(32);
    return JSON.stringify({status:'staged', task_id:id, thread_id:id, recorded:false,
      mode:args.mode, should_yield:args.mode === 'wait'});
  });
  for (const mode of ['async', 'wait']) {
    const plan = await setup('add_acceptance', 'delegate_task');
    await plan.add_acceptance({text:'Keep order'});
    const args = {task:'Parse rows', mode};
    plan.hooks.message_end({message:{role:'assistant', content:[
      {type:'toolCall',name:'delegate_task',arguments:args}, {type:'toolCall',name:'add_acceptance'}
    ]}});
    const dispatch = await plan.delegate_task(args);
    assert.equal(dispatch.details.operation.delegation.mode, mode);
    const acceptance = await plan.add_acceptance({text:'Keep IDs'});
    assert.equal(acceptance.details.operation.name, 'add_acceptance');
    for (const result of [dispatch, acceptance]) assert.equal(result.terminate, mode === 'wait' ? true : undefined);
  }
  const draft = await setup('add_acceptance','delegate_task','inspect_candidate');
  await draft.add_acceptance({text:'Keep order'});
  await assert.rejects(draft.delegate_task({task:'Parse rows'}), /Delegate before/);
});

test('list_files measures text without probing invalid read offsets', async () => {
  const tools = await worker({task_id:'task', agent_workflow:true});
  const dir = fs.mkdtempSync(path.join(process.cwd(), 'measure-test-'));
  try {
    fs.writeFileSync(path.join(dir,'sample.md'),'A🌱\n字');
    fs.symlinkSync('sample.md',path.join(dir,'alias.md'));
    const list = async measure => (await tools.list_files({path:path.basename(dir),measure})).content[0].text;
    assert.equal(await list(false),'sample.md');
    assert.match(await list(true), /sample.md\t2 lines\t4 characters\t9 bytes/);
  } finally { fs.rmSync(dir,{recursive:true,force:true}); }
});

test('rejected research can be corrected before any reservation is published', async () => {
  const id = 'n_' + 'a'.repeat(32);
  const tools = await worker({agent_workflow:true, task_id:'task',
    operations:[{name:'delegate_task',description:'Dispatch',parameters:{type:'object'}}]}, (route, raw) => {
    assert.equal(route, 'orbita:orch:session');
    const {args} = JSON.parse(raw);
    return JSON.stringify(!args.task.trim()
      ? {error:'Expected a question.', recorded:false}
      : {status:'staged', recorded:false, should_yield:true, mode:'wait', task_id:id, thread_id:id});
  });
  await assert.rejects(tools.delegate_task({task:' '}), /Expected a question/);
  const receipt = await tools.delegate_task({task:'New gap', mode:'wait'});
  assert.equal(receipt.terminate, true);
  assert.equal(receipt.details.operation.args.task, 'New gap');
  assert.equal(JSON.parse(receipt.content[0].text).recorded, false);
});

test('GitHub editor stages sections and threaded replies sequentially before submission', async () => {
  const requests = [];
  const names = ['prepare_discussion', 'prepare_comment', 'submit_publication'];
  const tools = await worker({github_editor:true, max_tool_calls:10,
    operations:names.map(name=>({name,description:name,parameters:{type:'object'}}))}, async (prompt, raw) => {
    assert.equal(prompt, 'orbita:editor:session');
    const request = JSON.parse(raw);
    requests.push(request);
    return JSON.stringify({text:'ok', terminate:request.name === 'submit_publication'});
  });
  for (const name of names) assert.equal(tools.definitions[name].executionMode, 'sequential');
  await tools.prepare_discussion({title:'Decision',body:'Options'});
  await tools.prepare_discussion({append:true,body:'[review]({{comment:review}})'});
  await tools.prepare_comment({key:'review',body:'Objection'});
  await tools.prepare_comment({key:'fix',reply_to:'review',body:'Correction'});
  assert.equal((await tools.submit_publication({target:'discussion',version:1,source_digest:'abc'})).terminate,true);
  assert.equal(requests[1].args.append,true);
  assert.equal(requests[3].args.reply_to,requests[2].args.key);
});

test('Pi lists the first sentence while retaining the full tool contract', async () => {
  const description = 'Inspect a file. Use paths relative to the worktree.\nNever submit.';
  const tools = await worker({max_tool_calls:10,
    operations: [{ name: 'inspect_candidate', description, parameters: { type: 'object' } }],
  });
  const op = tools.definitions.inspect_candidate;
  assert.equal(op.promptSnippet, 'Inspect a file.');
  assert.equal(op.description, description);
});

async function worker(scope = {}, input) {
  const loader = createJiti(file, { moduleCache: false, alias });
  const extension = (await loader.import(file)).default;
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pi-web-test-'));
  const previous = process.env.ORBITA_CONTEXT;
  const context = path.join(directory, 'context.json');
  try {
    fs.writeFileSync(context, JSON.stringify({root:process.cwd(), token:'session', evidence:[],
      web_request_limit:0, ...scope}));
    process.env.ORBITA_CONTEXT = context;
    const tools = { hooks: {}, definitions: {}, active: [] };
    let serial = 0;
    const invoke = async (toolName, args) => {
      const event = {toolName, toolCallId:'test-' + ++serial, args};
      let result;
      let isError = false;
      tools.hooks.tool_execution_start?.(event);
      try {
        const decision = tools.hooks.tool_call?.({...event, input:args});
        if (decision?.block) throw new Error(decision.reason);
        result = await tools.definitions[toolName].execute(event.toolCallId, args, undefined, undefined, {
          mode:'rpc', model:{api:'openai-responses'}, ui:{input},
        });
        isError = result.isError === true;
        return result;
      } catch (error) {
        // Pi finalizes thrown and blocked calls with an error result before emitting the end event.
        result = {content:[{type:'text',text:error.message}], details:{}};
        isError = true;
        throw error;
      } finally {
        tools.hooks.tool_execution_end?.({...event, result, isError});
      }
    };
    extension({
      registerCommand() {},
      getPendingNamespaces: () => [],
      getActiveTools: () => [...tools.active],
      setActiveTools(names) { tools.active = [...names]; },
      getAllTools: () => [
        ...Object.values(tools.definitions),
        { name:'read', sourceInfo:{path:'builtin:read'}, get parameters() { throw new Error('tool schema copied'); } },
        { name:'delegate_task', sourceInfo:{path:'/tmp/private/pi-tools.ts'} },
        { name:'inactive', sourceInfo:{path:'/tmp/private/inactive.ts'} },
      ],
      getCommands: () => [
        {source:'skill',name:'research'}, {source:'prompt',name:'review'},
        {source:'extension',name:'actions',sourceInfo:{path:'/tmp/private/pi-tools.ts'}},
      ],
      appendEntry(type,data) { tools.snapshot = {type,data}; },
      on(name, handler) {
        const previous = tools.hooks[name];
        tools.hooks[name] = previous ? (...args) => previous(...args) ?? handler(...args) : handler;
      },
      registerTool(tool) {
        tools.definitions[tool.name] = tool;
        if (tool.defaultActive !== false) tools.active.push(tool.name);
        tools[tool.name] = args => invoke(tool.name, args);
      },
    });
    await tools.hooks.session_start?.();
    assert.ok(tools.active.includes('codemode'));
    return tools;
  } finally {
    if (previous === undefined) delete process.env.ORBITA_CONTEXT;
    else process.env.ORBITA_CONTEXT = previous;
    fs.rmSync(directory, { recursive: true });
  }
}

test('startup records only changed resource names on the current branch', async () => {
  const tools = await worker();
  tools.active.push('read', 'delegate_task');
  tools.hooks.agent_start({}, {getSystemPrompt: () => 'instructions'});
  const {type,data} = tools.snapshot;
  assert.equal(type,'pi-loop.context');
  assert.deepEqual(Object.keys(data), ['resources']);
  assert.deepEqual(data.resources,{skills:['research'],prompts:['review'],extensions:['pi-tools.ts']});
  assert.ok(!JSON.stringify(data).includes('/tmp/private'));
  const branch = [{type:'custom', customType:type, data:{...data, tools:[{name:'old'}]}}];
  const start = () => tools.hooks.agent_start({}, {sessionManager:{getBranch: () => branch}});
  delete tools.snapshot;
  start();
  assert.equal(tools.snapshot, undefined);
  branch.push({type:'custom', customType:type, data:{resources:{skills:[]}}});
  start();
  assert.deepEqual(tools.snapshot, {type,data});
  branch.push({type:'custom', customType:type, data});
  delete tools.snapshot;
  start();
  assert.equal(tools.snapshot, undefined);
});

test('a session shares its dispatch budget across tools and registers no custom file proxy', async () => {
  const evidence = [{id:1, kind:'completed_topics', data:'alpha'}];
  const tools = await worker({evidence, max_tool_calls:2});
  for (const removed of ['list_files', 'read', 'write', 'edit', 'delete_file', 'search_code', 'finish_step', 'read_file', 'change_file']) {
    assert.equal(tools[removed], undefined, removed);
  }
  const batch = await Promise.allSettled([
    tools.search_evidence({ query: 'alpha' }),
    tools.read_evidence({ id: 999 }),
    tools.search_evidence({ query: 'alpha' }),
  ]);
  assert.equal(batch[0].status, 'fulfilled');
  assert.match(batch[1].reason.message, /was not supplied/);
  assert.match(batch[2].reason.message, /Session tool call limit/);
  const fresh = await worker({evidence, max_tool_calls:1});
  await fresh.search_evidence({ query: 'alpha' });
  await assert.rejects(fresh.search_evidence({ query: 'alpha' }), /Session tool call limit/);
  const unlimited = await worker({evidence, max_tool_calls:0});
  await Promise.all([unlimited.search_evidence({ query: 'alpha' }), unlimited.search_evidence({ query: 'alpha' })]);
});

test('invalid calls consume a reservation and cannot reuse it after execution ends', async () => {
  const tools = await worker({max_tool_calls:1});
  const event = {toolCallId:'malformed', toolName:'read_evidence', args:{}};
  tools.hooks.tool_execution_start(event);
  // Pi skips tool_call when argument validation fails.
  tools.hooks.tool_execution_end(event);
  assert.match(tools.hooks.tool_call({...event, input:{id:1}}).reason, /Session tool call limit/);
  await assert.rejects(tools.search_evidence({query:'alpha'}), /Session tool call limit/);
});

test('old search options cannot grant a search tool or enable provider requests', async () => {
  for (const web_research_mode of ['delegate', 'direct']) {
    const tools = await worker({agent_workflow:true, web_research_mode,
      web_role_schema:{type:'string'}}, () => assert.fail('Unexpected research callback'));
    for (const name of ['web_read','web_research','enable_web_search','web_search']) {
      assert.equal(tools[name], undefined);
    }
    assert.equal(tools.hooks.before_provider_request, undefined);
    assert.equal(tools.hooks.provider_stream_event, undefined);
  }
});

test('native search requires explicit workflow routing and preserves local tools', async () => {
  for (const scope of [{web_research:true}, {...native, agent_workflow:'true'},
      {...native, web_research:'true'}, {agent_chat:true, web_research:true}]) {
    assert.equal((await worker(scope)).hooks.before_provider_request, undefined);
  }
  const op = {name:'delegate_task', description:'Dispatch', parameters:{type:'object'}};
  const tools = await worker({...native, operations:[op], workflow_tools:[op]});
  assert.ok(tools.active.includes('codemode'));
  assert.equal(tools.definitions.web_search, undefined);
  assert.equal(tools.definitions.delegate_task, undefined);
  assert.equal(typeof tools.hooks.before_provider_request, 'function');
  assert.equal(typeof tools.hooks.provider_stream_event, 'function');
});

test('evidence attachments are searchable and can be read page by page within the action', async () => {
  const attachment = { id: 7, kind: 'completed_topics', data: { title: 'Research', notes: '证'.repeat(25_000) } };
  const tools = await worker({evidence:[attachment, { id: 9, kind: 'other', data: 'Research' }]});
  const hits = await tools.search_evidence({ query: 'RESEARCH', kind: 'completed_topics' });
  assert.match(hits.content[0].text, /ID　7/);
  assert.doesNotMatch(hits.content[0].text, /ID　9/);
  const first = await tools.read_evidence({ id: 7 });
  const last = await tools.read_evidence({ id: 7, offset: first.details.next_offset });
  const full = first.content[1].text + last.content[1].text;
  assert.ok(full.includes(attachment.data.notes));
  assert.ok(!full.includes('{"id"'));
  assert.equal(last.details.next_offset, null);
  await assert.rejects(tools.read_evidence({ id: 8 }), /was not supplied for this task/);
});

test('s04_search_supplement_tail', async () => {
  const summary = 'x'.repeat(1539) + 'tail-marker!';
  const notes = 'y'.repeat(20);
  const tools = await worker({evidence:[{ id: 11, kind: 'untrusted_supplements',
    data: {result: {result: {summary: summary.slice(0, 120), full_summary: summary, notes}}} }]});
  const hits = await tools.search_evidence({query: 'tail-marker!', kind: 'untrusted_supplements'});
  assert.match(hits.content[0].text, /ID　11/);
  const read = await tools.read_evidence({id: 11});
  assert.ok(read.content[1].text.includes(summary));
  assert.ok(read.content[1].text.includes(notes));
});

test('discussion evidence is accessible without forced page-by-page gating', async () => {
  const evidence = [{id:7,kind:'untrusted_candidate_documents',data:{text:'a'.repeat(24000)}},
    {id:8,kind:'completed_topics',data:'discussion'}];
  const tools = await worker({evidence});
  const reply = await tools.read_evidence({id:8});
  assert.match(reply.content[1].text, /discussion/);
  const hits = await tools.search_evidence({query:'discussion'});
  assert.match(hits.content[0].text, /ID　8/);
});

async function searchStream(scope = native, api = 'openai-responses') {
  const {hooks} = await worker(scope);
  const receipts = [];
  const ctx = {model:{api}, ui:{input:(title,data) => {
    assert.equal(title, 'orbita:citations:session');
    receipts.push(JSON.parse(data));
  }}};
  const begin = (payload = {}) => hooks.before_provider_request({payload},ctx);
  const event = data => hooks.provider_stream_event({data},ctx);
  const done = item => event({type:'response.output_item.done',item});
  const cite = key => done({type:'message',content:[{annotations:[{type:'url_citation',url:'https://example.org/' + key}]}]});
  return {receipts, begin, event, done, cite};
}

test('only native completed searches contribute citations, never snippets or assistant prose', async () => {
  const {receipts, begin, event, done} = await searchStream();
  for (const status of ['failed','completed']) {
    assert.deepEqual((await begin({model:'fixture'})).tools,[{type:'web_search'}]);
    await done({type:'web_search_call',status,action:{sources:[{url:'https://unread.example.org'}]}});
    const citation = {type:'url_citation',url:'https://example.org',title:'Example'};
    await done({type:'message',content:[{text:'https://invented.example.org',annotations:[citation,citation]}]});
    await event({type:'response.completed'});
  }
  assert.match(receipts[0].error,/did not finish/);
  assert.deepEqual(receipts[0].sources,[]);
  assert.equal(receipts[0].searched,false);
  assert.deepEqual(receipts[1],{searched:true,search_count:1,sources:[{url:'https://example.org',title:'Example'}]});
});

test('one response can cite several completed searches together', async () => {
  const {receipts, begin, event, done, cite} = await searchStream();
  for (const count of [5,9,11]) {
    await begin();
    await event({type:'response.created'});
    await cite('before-search');
    for (let i = 0; i < count; i++) await done({type:'web_search_call',status:'completed'});
    for (const key of ['first','second','first']) await cite(key);
    await event({type:'response.completed'});
  }
  assert.deepEqual(receipts.map(r=>r.search_count),[5,9,11]);
  for (const receipt of receipts) {
    assert.equal(receipt.searched,true);
    assert.equal(receipt.error,undefined);
    assert.deepEqual(receipt.sources.map(s=>s.url),['https://example.org/first','https://example.org/second']);
  }
});

test('success followed by a source-free response never reuses a prior native citation', async () => {
  const {receipts, begin, event, done, cite} = await searchStream();
  for (const status of ['completed','failed','completed']) {
    await begin();
    await event({type:'response.created'});
    await done({type:'web_search_call',status});
    if (receipts.length < 2) await cite('general');
    await event({type:'response.completed'});
  }
  assert.equal(receipts.length,3);
  assert.equal(receipts[0].sources[0].url,'https://example.org/general');
  assert.equal(receipts[1].searched,false);
  assert.deepEqual(receipts[1].sources,[]);
  assert.deepEqual(receipts[2],{searched:true,search_count:1,sources:[]});
});

test('a failed or incomplete native search cannot inherit an earlier citation or authenticate a later one', async () => {
  const {receipts, begin, event, done, cite} = await searchStream();
  await begin();
  await done({type:'web_search_call',status:'completed'});
  await cite('general');
  await done({type:'web_search_call',status:'failed'});
  await cite('exception');
  await event({type:'response.completed'});
  assert.equal(receipts.length,1);
  assert.deepEqual(receipts[0].sources,[{url:'https://example.org/general',title:''}]);
  assert.equal(receipts[0].search_count,2);
  assert.equal(receipts[0].failed_search_count,1);
  assert.match(receipts[0].error,/did not finish/);
  for (const type of ['response.completed','response.failed','response.incomplete','error']) {
    await begin();
    await done({type:'web_search_call',status:type==='response.completed'?'failed':'completed'});
    await cite('unconfirmed');
    await event({type,error:{message:'private details'}});
    await event({type:'response.completed'});
  }
  assert.equal(receipts.length,5);
  for (const receipt of receipts.slice(1)) {
    assert.equal(receipt.searched,false);
    assert.deepEqual(receipt.sources,[]);
    assert.ok(receipt.error);
    assert.doesNotMatch(receipt.error,/private/);
  }
});

test('native search preserves other provider tools and enforces the request budget', async () => {
  const {receipts, begin, event} = await searchStream({...native, web_request_limit:1}, 'openai-codex-responses');
  const payload = {tools:[{type:'function',name:'codemode'}]};
  assert.deepEqual((await begin(payload)).tools,[...payload.tools,{type:'web_search'}]);
  const complete = () => event({type:'response.completed'});
  await complete();
  assert.deepEqual(receipts,[{searched:false,search_count:0,sources:[]}]);
  assert.equal(await begin(payload),undefined);
  await complete();
  assert.equal(receipts.length,1);
});

test('unsupported model reports the capability gap without a search fallback', async () => {
  const {receipts, begin} = await searchStream(native,'openai-completions');
  assert.equal(await begin(),undefined);
  assert.match(receipts[0].error,/does not support native web search/);
});

test('a pending review can be retried and records exactly one decision, never an implied approval', async () => {
  const operations = ['inspect_candidate','request_changes','approve_review'].map(name => ({name,description:name,parameters:{}}));
  for (const name of ['approve_review','request_changes']) {
    let response = {pending:['read_evidence id=7 offset=0']};
    const tools = await worker({operations}, () => JSON.stringify(response));
    const pending = await tools.approve_review({});
    assert.match(pending.content[0].text,/Review decision not recorded/);
    assert.equal(pending.details.accepted,false);
    assert.equal(pending.details.business_status,'pending');
    assert.deepEqual(pending.details.pending,response.pending);
    assert.equal(pending.details.operation,undefined);
    assert.equal(pending.details.token,undefined);
    response = {pending:[],error:'检查失败'};
    await assert.rejects(tools[name]({}),/检查失败/);
    const head = 'a'.repeat(64);
    response = {pending:[],business_status:'recorded',receipt_id:head,message:'Recorded after validation.'};
    const result = await tools[name]({});
    assert.match(result.content[0].text,/Recorded after validation/);
    assert.equal(result.details.accepted,true);
    assert.equal(result.details.receipt_id,head);
    assert.deepEqual(result.details.operation,{name,args:{}});
    response.idempotent = true;
    const retry = await tools[name]({});
    assert.equal(retry.details.idempotent,true);
    assert.equal(retry.details.receipt_id,head);
    response = {pending:[],business_status:'conflict',receipt_id:head,message:'Resolve conflict.'};
    const other = name === 'approve_review' ? 'request_changes' : 'approve_review';
    const conflict = await tools[other]({reason:'Missing recovery.'});
    assert.equal(conflict.details.accepted,false);
    assert.equal(conflict.details.attempted_args.reason,'Missing recovery.');
    assert.equal(conflict.details.operation,undefined);
    response = {pending:[],business_status:'revised',receipt_id:'b'.repeat(64),preceding_receipt_id:head};
    const revised = await tools[other]({reason:'Both findings.',revises:head});
    assert.equal(revised.details.preceding_receipt_id,head);
    assert.deepEqual(revised.details.operation,{name:other,args:{reason:'Both findings.'}});
  }
});

test('accept_contribution preserves the adopted findings and conditions in one field', async () => {
  const operations = [{name:'accept_contribution',description:'Accept the contribution',parameters:{type:'object'}}];
  const tools = await worker({operations, max_tool_calls:30});
  const args = {adopted: 'Applies to sample A only.\nSample B failed the same check.'};
  const result = await tools.accept_contribution(args);
  assert.deepEqual(result.details.operation, {name:'accept_contribution',args});
});

test('follow_up and draft receipts are mutually exclusive in either order', async () => {
  const operations = ['follow_up','inspect_candidate','add_acceptance','request_review']
    .map(name => ({name,description:name,parameters:{}}));
  const open = () => worker({agent_workflow:true, task_id:'task', operations, max_tool_calls:30}, async () => '{}');
  const follow = {question:'补查',target:'analyst-0'};
  const acceptance = {text:'Verify exit code 0.'};
  const probe = await open();
  assert.ok((await probe.follow_up(follow)).details.operation);
  assert.equal((await probe.follow_up(follow)).details?.operation, undefined);
  assert.equal((await probe.add_acceptance(acceptance)).details?.operation, undefined);
  assert.equal((await probe.request_review({})).details?.operation, undefined);
  const author = await open();
  assert.ok((await author.add_acceptance(acceptance)).details.operation);
  assert.equal((await author.follow_up(follow)).details?.operation, undefined);
});

test('repeated inspections retain issues and support full detail on demand', async () => {
  const operations = [{name:'inspect_candidate',description:'inspect',parameters:{}}];
  const report = {totals:{han:50}, tables:['x'.repeat(9000)],broken_inbound_count:17,
    acceptance_gates:[{passed:false}],parameter_error:'unit',broken_links:['bad']};
  const tools = await worker({operations, max_tool_calls:20}, async () => JSON.stringify(report));
  const inspect = async args => JSON.parse((await tools.inspect_candidate(args)).content[0].text);
  assert.deepEqual(await inspect({}), report);
  report.totals.han = 55;
  const next = await inspect({});
  assert.equal(next.tables,undefined);
  for (const key of ['totals','broken_inbound_count','acceptance_gates','parameter_error','broken_links'])
    assert.deepEqual(next[key],report[key]);
  assert.deepEqual(await inspect({include_report:true}),report);
  assert.deepEqual(await inspect({link_kind:'inbound'}),report);
});

test('check_document deduplicates identical receipts and records distinct assessments', async () => {
  const operations = [{name:'check_document',description:'check',parameters:{type:'object'}}];
  const tools = await worker({operations, max_tool_calls:20}, async () => '{}');
  const entry = {path:'a.md',quote:'正文\r\n依据',assessment:'核对依据'};
  assert.deepEqual((await tools.check_document(entry)).details.operation.args,entry);
  const repeat = await tools.check_document(entry);
  assert.equal(repeat.details?.operation,undefined);
  assert.match(repeat.content[0].text,/skipped duplicate receipt/);
  const distinct = await tools.check_document({...entry,assessment:'另一项风险'});
  assert.equal(distinct.details.operation.args.assessment,'另一项风险');
});

test('inspect_candidate and request_review forward explicit paths to the host without custom write receipts', async () => {
  const calls = [];
  const tools = await worker({
    operations: [
      { name: 'inspect_candidate', description: 'inspect', parameters: { type: 'object' } },
      { name: 'request_review', description: 'review', parameters: { type: 'object' } },
    ],
  }, (route, raw) => {
    assert.equal(route, 'orbita:candidate:session');
    calls.push(JSON.parse(raw));
    return JSON.stringify({ totals: { files: 1 } });
  });
  await tools.inspect_candidate({ paths: ['docs/a.md'] });
  const review = await tools.request_review({ paths: ['docs/a.md'], proposal_summary: 'done' });
  assert.deepEqual(review.details.operation, { name: 'request_review', args: { paths: ['docs/a.md'], proposal_summary: 'done' } });
  assert.deepEqual(calls.map(c => c.name), ['inspect_candidate', 'request_review']);
  assert.deepEqual(calls[0].args.paths, ['docs/a.md']);
  assert.deepEqual(calls[1].args.paths, ['docs/a.md']);
});
