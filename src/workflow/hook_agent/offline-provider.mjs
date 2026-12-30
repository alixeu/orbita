// Preload for the pinned Pi CLI. No socket or provider credentials are needed.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import { Socket } from 'node:net';

// Pi installs its own fetch on startup. Keep the provider in memory and fail closed.
Socket.prototype.connect = () => { throw Error('Offline test attempted a connection'); };
Object.defineProperty(globalThis, 'fetch', {get: () => respond, set() {}});
let round = 0;
async function respond(url, options) {
  assert.equal(String(url), 'https://fixture.invalid/v1/chat/completions');
  const { messages, tools, model } = JSON.parse(options.body);
  const chat = JSON.parse(readFileSync(process.env.ORBITA_CONTEXT)).agent_chat;
  if (!chat) {
    assert.doesNotMatch(options.body, /HOOK_CONTEXT_CANARY/);
    assert.match(options.body, /Check the referenced evidence independently/);
  }
  if (!chat && options.body.includes('Which recovery step is missing?')) {
    assert.match(JSON.stringify(messages.slice(0, -1)), /frozen-trigger/);
    assert.doesNotMatch(options.body, /hidden history|secret evidence|hidden body/);
    round = 1;
  }
  const names = tools.map(t => t.function.name);
  for (const name of ['read','write','edit','bash','grep','find','ls','codemode','orchestrator_capabilities',
    'task_status','task_cancel','thread_list','thread_read','thread_send','request_decision',
    ...(chat ? ['update_plan','delegate_task'] : [])]) {
    assert.ok(names.includes(name), JSON.stringify(names));
  }
  assert.ok(!names.includes('tool_search'));
  const resumed = JSON.stringify(messages.findLast(m => m.role === 'user').content).includes('resume');
  const step = chat ? (resumed ? 'resume' : 'chat') : 'hook';
  const path = chat ? 'chat-write' : 'hook-write';
  const action = chat
    ? `return tools.update_plan({plan:[{step:"${step}",status:"completed"}]})`
    : 'return tools.thread_read({thread_id:"author-session",view:"messages",limit:1})';
  const code = `await tools.write({path:"${path}",content:"${step}"});
    await tools.read({path:"${path}"});
    ${action}`;
  const calls = [['codemode', {code}]];
  let delta, finish;
  if (!chat && options.body.includes('Which recovery step is missing?')) {
    delta = { content: 'Replay the journal' };
    finish = 'stop';
  } else if (round < calls.length) {
    const [name, args] = calls[round];
    delta = { tool_calls: [{ index: 0, id: chat ? `call_${step}` : `call_${round}`, type: 'function',
      function: { name, arguments: JSON.stringify(args) } }] };
    finish = 'tool_calls';
  } else {
    assert.equal(messages.at(-1).role, 'tool');
    assert.match(JSON.stringify(messages.at(-1)), chat ? /completed/ : /secret evidence/);
    delta = { content: chat ? 'done' : '{"passed":true}' };
    finish = 'stop';
  }
  round++;
  const event = (delta, finish_reason) => `data: ${JSON.stringify({ id: `chatcmpl-${round}`,
    object: 'chat.completion.chunk', model, created: 1700000000,
    choices: [{index: 0, delta, finish_reason}] })}\n\n`;
  return new Response(event({role:'assistant', ...delta}, null) + event({}, finish) + 'data: [DONE]\n\n',
    { headers: { 'Content-Type': 'text/event-stream' } });
}
