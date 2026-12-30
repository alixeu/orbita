#!/usr/bin/env node
// Exercise the real extension against a local, in-memory Pi API. No SDK,
// credentials, server or network connection is needed for this test.
import assert from 'node:assert/strict';
import { appendFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { pathToFileURL } from 'node:url';

const argv = process.argv.slice(2);
const option = name => argv[argv.indexOf(name) + 1];
const request = JSON.parse(readFileSync(process.env.ORBITA_CONTEXT));
assert.equal(readFileSync(0, 'utf8'), '');
assert.equal(option('--mode'), 'rpc');
assert.equal(option('--model'), request.model);
assert(!argv.includes('--session') && !argv.includes(request.prompt));
assert(!argv.includes('--no-builtin-tools'));
for (const flag of ['--no-session', '--no-tools', '--no-extensions', '--no-mcp', '--no-context-files', '--no-skills', '--no-prompt-templates', '--offline']) {
  assert(argv.includes(flag));
}
const extension = option('--extension');
const root = dirname(extension);
const sdk = join(root, 'node_modules/@earendil-works/pi-coding-agent');
mkdirSync(sdk, {recursive: true});
writeFileSync(join(root, 'package.json'), '{"type":"module"}');
writeFileSync(join(sdk, 'index.js'), `
  exports.buildSessionContext = entries => ({messages: entries.map(e => e.message)});
  exports.convertToLlm = messages => messages;
`);
const {default: install} = await import(pathToFileURL(extension));
let start;
install({ on(name, handler) { assert.equal(name, 'session_start'); start = handler; } });
const ctx = {
  model: {provider: 'fixture', id: 'test'},
  modelRegistry: {
    streamSimple(model, context, options) {
      appendFileSync('calls', JSON.stringify({model, context, options, root, snapshot: request.session_file}) + '\n');
      const response = JSON.parse(readFileSync('reply'));
      return { result: async () => response };
    },
  },
};
if (request.model === 'fixture/astra') {
  ctx.model.id = 'astra';
  ctx.modelRegistry = {};
}
await start({}, ctx);
await start({}, ctx);
