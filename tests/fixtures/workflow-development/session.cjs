// Add Pi session recording and one-shot sampling to the shared development RPC fixture.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const ctx = JSON.parse(fs.readFileSync(process.env.ORBITA_CONTEXT));
const args = process.argv.slice(2);
const feedback = 'Replace the draft value in src/answer.txt and report the final value.';
const transcript = file => fs.readFileSync(file, 'utf8').split('\n').filter(Boolean).map(JSON.parse);

if (args.includes('--no-session')) {
  assert(args.includes('--offline') && args.includes('--no-tools') && !args.includes('--session'));
  assert.equal(args[args.indexOf('--mode') + 1], 'rpc');
  assert.equal(args[args.indexOf('--model') + 1], ctx.model);
  assert.equal(ctx.model, 'fixture/offline');
  assert.match(ctx.prompt, /当前交付说明/);
  const entries = transcript(ctx.session_file);
  const last = entries.at(-1).message;
  assert.equal(last.role, 'assistant');
  assert.equal(`${last.provider}/${last.model}`, ctx.model);
  const answer = last.content[0].text;
  assert.match(answer, /^Updated src\/answer.txt to (first-attempt|42)$/);
  const verdict = answer.endsWith(' 42') ? {passed: true} : {passed: false, feedback};
  console.log(JSON.stringify({type: 'orbita_sample', model: ctx.model, stopReason: 'stop',
    text: JSON.stringify(verdict), usage: {input: 2}}));
} else {
  for (const key of ['workflow_visible_tools', 'file_access', 'write_paths', 'direct_guard']) {
    assert(!Object.hasOwn(ctx, key), key);
  }
  const [file, session, request, result] = args;
  const reply = JSON.parse(result);
  const prompt = JSON.parse(request).message;
  const entries = transcript(file);
  const append = entry => fs.appendFileSync(file, JSON.stringify(entry) + '\n');
  if (!entries.length) append({type: 'session', version: 3, id: session, cwd: process.cwd()});
  if (ctx.workflow_role === 'implementer') {
    fs.appendFileSync(`${process.env.HOME}/implementation.jsonl`, JSON.stringify({session, prompt}) + '\n');
  }
  if (reply.status === 'planned' && ctx.workflow_role === 'developer' && prompt.includes('Implementation evidence for src/answer.txt')) {
    const head = require('node:child_process').execFileSync('git', ['rev-parse', 'HEAD'], {encoding: 'utf8'}).trim();
    assert(prompt.includes(head), 'Integration did not receive the checked candidate');
    assert.equal(fs.readFileSync('src/answer.txt', 'utf8'), '42\n');
    reply.summary = `Integrate the independently approved answer at ${head}.`;
  } else if (reply.status === 'planned' && ctx.workflow_role === 'developer' && prompt.includes('Investigate the answer contract')) {
    reply.status = 'delegate';
    reply.assignment = {role: 'researcher', task: 'Investigate the answer file and arrange a checked implementation. Cite the approved commit.'};
    reply.summary = 'Investigate before delivering the answer.';
  } else if (reply.status === 'research') {
    assert.equal(ctx.workflow_role, 'researcher');
    const log = `${process.env.HOME}/research.jsonl`;
    const resumed = fs.existsSync(log);
    fs.appendFileSync(log, JSON.stringify({session, prompt}) + '\n');
    if (!resumed) {
      reply.status = 'delegate';
      reply.assignment = {role: 'implementer', task: 'Set the initial answer to 42 in src/answer.txt and verify the answer check.'};
      reply.summary = 'Ask an implementer to fix and verify the file.';
    } else {
      reply.child_thread = prompt.match(/thread_id:\s*([\w-]+)/)?.[1];
      reply.child_task = prompt.match(/task_id:\s*([a-f0-9]{32})/)?.[1];
      // Reply to the progress item in this prompt, never to the adjacent approval receipt.
      const progress = prompt.split('\n> - ').find(item => item.includes('Progress ID cobalt-93.'));
      reply.progress_id = Number(progress?.match(/Message ID: (\d+)/)?.[1]);
      assert(Number.isSafeInteger(reply.progress_id), prompt);
      const commits = prompt.match(/\b[a-f0-9]{40}\b/g) || [];
      reply.summary = `Implementation evidence for src/answer.txt from the approved candidate: ${commits.join(', ')}.`;
    }
  } else if (reply.status === 'candidate') {
    assert(['developer', 'implementer'].includes(ctx.workflow_role));
    if (ctx.workflow_role === 'implementer') fs.writeFileSync('src/answer.txt', '42\n');
    const value = fs.readFileSync('src/answer.txt', 'utf8').trim();
    if (value === '42' && ctx.workflow_role === 'developer') assert(prompt.includes(feedback), 'Revision did not receive sample feedback');
    reply.summary = `Updated src/answer.txt to ${value}`;
  } else if (reply.status === 'approve') {
    assert.equal(ctx.workflow_role, 'code_reviewer');
    assert.equal(fs.readFileSync('src/answer.txt', 'utf8'), '42\n');
    assert(!prompt.includes(feedback), 'Author feedback leaked to the reviewer');
  }
  let parentId = entries.length > 1 ? entries.at(-1).id : null;
  let index = entries.length;
  for (const message of [{role: 'user', content: prompt},
    {role: 'assistant', provider: 'fixture', model: 'offline', stopReason: 'stop',
      content: [{type: 'text', text: reply.summary}]}]) {
    const id = `message-${++index}`;
    append({type: 'message', id, parentId, message});
    parentId = id;
  }
  console.log(JSON.stringify(reply));
}
