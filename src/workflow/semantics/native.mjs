// Run from the repository root after preparing the pinned offline Pi installation.
import { createTool } from '../../../tests/offline/node_modules/@earendil-works/pi-coding-agent/dist/core/tools/index.js';
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';

const names = ['read', 'write', 'edit', 'bash', 'grep', 'find', 'ls'];
const schemas = names.map(name => ({ name, parameters: createTool(name, '.').parameters }));
const snapshot = JSON.stringify(schemas, (key, value) => key === 'description' ? undefined : value, 2);
if (process.argv.includes('--print')) console.log(snapshot);
else assert.deepEqual(JSON.parse(snapshot), JSON.parse(readFileSync(new URL('native.json', import.meta.url))));
