#!/usr/bin/env node
// Loopback-only provider for the optional installed Pi CLI regression test.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';

const requests = [];
const server = createServer(async (request, response) => {
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  requests.push(JSON.parse(Buffer.concat(chunks)));
  response.writeHead(200, {'Content-Type': 'text/event-stream'});
  const frame = {id: 'local', model: 'test', object: 'chat.completion.chunk', created: 123};
  for (const chunk of [
    {choices: [{index: 0, delta: {role: 'assistant', content: 'checked'}, finish_reason: null}]},
    {choices: [{index: 0, delta: {}, finish_reason: 'stop'}], usage: {prompt_tokens: 2, completion_tokens: 1, total_tokens: 3}},
  ]) response.write(`data: ${JSON.stringify({...frame, ...chunk})}\n\n`);
  response.end('data: [DONE]\n\n');
});
server.listen(0, '127.0.0.1');
await once(server, 'listening');
const {PATH, TMPDIR, ORBITA_CONTEXT} = process.env;
const profile = join(TMPDIR, 'profile');
mkdirSync(profile);
writeFileSync(join(profile, 'models.json'), JSON.stringify({providers: {fixture: {
  baseUrl: `http://127.0.0.1:${server.address().port}/v1`,
  api: 'openai-completions', apiKey: 'fixture', models: [{id: 'test', name: 'Fixture'}],
}}}));
const pi = spawn('pi', process.argv.slice(2), {
  env: {PATH, TMPDIR, ORBITA_CONTEXT, HOME: TMPDIR, PI_CODING_AGENT_DIR: profile},
  stdio: ['ignore', 'inherit', 'inherit'],
});
const [code] = await once(pi, 'close');
server.close();
assert.equal(code, 0);
assert.equal(requests.length, 1);
const [request] = requests;
assert.equal(request.model, 'test');
assert(!request.tools?.length);
assert.deepEqual(request.messages.map(m => m.content), ['instructions', 'goal', null, 'plan v2', 'new answer', 'verify']);
