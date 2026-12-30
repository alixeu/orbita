// The host owns all task IDs, workflow tool replies and delegation receipts.
const fs = require('node:fs');
const assert = require('node:assert/strict');
const ctx = JSON.parse(fs.readFileSync(process.env.ORBITA_CONTEXT));
const reply = JSON.parse(process.argv[2]);
const send = event => console.log(JSON.stringify(event));
const log = (name, data) => fs.appendFileSync(`${process.env.HOME}/${name}.jsonl`, JSON.stringify(data) + '\n');
let sequence = 0;

function invoke(name, args) {
  const delegate = name === 'delegate_task';
  assert((delegate ? ctx.operations : ctx.workflow_tools).some(op => op.name === name));
  const id = `${name}-${++sequence}`;
  const call = {type: 'toolCall', name, id, arguments: args};
  const message = {role: 'assistant', stopReason: 'toolUse', content: [call],
    provider: 'fixture', model: 'offline', usage: {input: 10, output: 5, totalTokens: 15}};
  send({type: 'turn_start'});
  send({type: 'message_end', message});
  send({type: 'tool_execution_start', toolName: name, toolCallId: id, args});
  const route = delegate ? 'orch' : 'workflow';
  send({type: 'extension_ui_request', id, method: 'input', title: `orbita:${route}:${ctx.token}`,
    placeholder: JSON.stringify({name, args, call_id: id})});
  const line = Buffer.alloc(65536);
  let offset = 0;
  while (line[offset - 1] !== 10) {
    const count = fs.readSync(0, line, offset, line.length - offset);
    assert(count > 0, 'Missing tool receipt');
    offset += count;
  }
  const response = JSON.parse(line.toString('utf8', 0, offset));
  assert.equal(response.id, id);
  const result = JSON.parse(response.value);
  let details;
  if (delegate) {
    assert.equal(result.status, 'staged', response.value);
    assert.equal(result.should_yield, true);
    assert.equal(result.recorded, false);
    const {task_id, thread_id, mode} = result;
    const operation = {name, args, delegation: {task_id, thread_id, mode}};
    log('delegations', operation);
    details = {token: ctx.token, dispatch: true, operation};
  } else {
    log('thread-tools', {role: ctx.workflow_role, name, args, result});
    assert(!result.error, response.value);
    details = {workflow: {name, call_id: id, result}};
  }
  send({type: 'tool_execution_end', toolName: name, toolCallId: id, isError: false, result: {details}});
  send({type: 'turn_end', message});
  return result;
}

if (reply.status === 'delegate') {
  invoke('delegate_task', {...reply.assignment, mode: 'wait'});
} else if (ctx.workflow_role === 'implementer' && reply.status === 'candidate') {
  const parent = invoke('thread_read', {thread_id: 'parent', view: 'messages'});
  invoke('thread_read', {thread_id: parent.thread_id, view: 'messages'});
  invoke('thread_send', {to: 'parent', message: 'The answer file is ready for independent verification. Progress ID cobalt-93.'});
} else if (ctx.workflow_role === 'researcher' && reply.status === 'research') {
  for (const thread_id of [reply.child_thread, reply.child_task]) {
    assert(thread_id, 'Missing implementation locator in the resumed research prompt');
    invoke('thread_read', {thread_id, view: 'result'});
  }
  const {message_id} = invoke('thread_send', {
    to: reply.child_thread, reply_to: reply.progress_id, message: 'Thanks, I verified the approved commit.',
  });
  invoke('thread_read', {thread_id: reply.child_thread, view: 'messages', message_id});
  const confirmation = invoke('thread_send', {
    to: reply.child_task, message: 'The approved answer is included in my report.',
  });
  for (const thread_id of [reply.child_task, reply.child_thread]) {
    invoke('thread_read', {thread_id, view: 'messages', message_id: confirmation.message_id});
  }
}
