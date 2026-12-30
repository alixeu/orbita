#!/usr/bin/env node
// Offline Pi peer for the hook_agent tests. A second RPC round trip must read
// evidence from the author's recorded session before the verdict is emitted.
import assert from 'node:assert/strict';
import { readFileSync, appendFileSync, existsSync } from 'node:fs';
import { createInterface } from 'node:readline';

const arg = name => process.argv[process.argv.indexOf(name) + 1];
const file = arg('--session');
const [header, snapshot] = readFileSync(file, 'utf8').trim().split('\n').map(line => JSON.parse(line));
assert.equal(header.type, 'session');
if (!snapshot) assert.equal(header.parentSession, undefined);
assert.notEqual(header.id, 'author-session');
assert.equal(arg('--model'), 'fixture/critic');
const context = JSON.parse(readFileSync(process.env.ORBITA_CONTEXT, 'utf8'));
assert.ok(context.token && context.workflow_tools.some(tool => tool.name === 'thread_read'));
appendFileSync('loadout', JSON.stringify({args:process.argv.slice(2), context}));
const send = frame => console.log(JSON.stringify(frame));
const start = (id, data) => send({ type: 'response', id, success: true, data });
const call = {name: 'thread_read', call_id: 'read-author', args: { thread_id: 'author-session', view: 'messages', limit: 1 }};
// The start precedes Pi's schema coercion and removal of optional nulls.
const original = { ...call.args, limit: '1', offset: null };
frames: for await (const frame of createInterface({input: process.stdin})) {
  const request = JSON.parse(frame);
  switch (request.type) {
    case 'get_state':
      start(request.id, {sessionFile:file,sessionId:header.id,model:{provider:'fixture',id:'critic'}});
      break;
    case 'get_commands':
      start(request.id, {commands:[{source:'extension',name:'orbita-protocol'}]});
      break;
    case 'prompt':
      assert.match(request.message, /independent counterexamples/);
      assert.match(request.message, /Review crash recovery/);
      assert.match(request.message, /author-session/);
      assert.doesNotMatch(request.message, /hidden|secret evidence|unrelated/);
      appendFileSync('invocations', header.id+'\n');
      start(request.id, {disposition:'started'});
      if (snapshot) {
        assert.equal(JSON.parse(readFileSync(header.parentSession, 'utf8')).id, 'author-session');
        assert.match(snapshot.message.content[0].text, /after_workflow/);
        assert.match(request.message, /What should change next/);
        send({type:'message_end',message:{role:'assistant',stopReason:'stop',content:[{type:'text',text:'Inspect recovery'}]}});
        send({type:'agent_settled',aborted:false});
        break frames;
      }
      if (existsSync('fail-read')) {
        send({type:'tool_execution_start',toolCallId:'missing',toolName:'read',args:{path:'missing.txt'}});
        send({type:'extension_ui_request',method:'input',id:'read-gate',title:'orbita:hook_budget:'+context.token,
          placeholder: JSON.stringify({name:'read',call_id:'missing'})});
        break;
      }
      if (existsSync('gate')) {
        const mode = readFileSync('gate','utf8');
        const args = mode === 'missing' ? undefined : {path:'hook-write',content:'private'};
        send({type:'tool_execution_start',toolCallId:'w',toolName:'write',args});
        const name = mode === 'mismatch' ? 'read' : 'write';
        send({type:'extension_ui_request',method:'input',id:'permit',title:'orbita:hook_budget:'+context.token,
          placeholder: JSON.stringify({name,call_id:'w'})});
        break;
      }
      if (existsSync('over-budget')) {
        send({type:'tool_execution_start',toolCallId:'script',toolName:'codemode',args:{}});
        send({type:'tool_execution_start',toolCallId:'w',toolName:'write',parentToolCallId:'script',args:{}});
        send({type:'tool_execution_end',toolCallId:'w',toolName:'write',parentToolCallId:'script',isError:false});
        send({type:'tool_execution_end',toolCallId:'script',toolName:'codemode',isError:false});
      }
      send({type:'tool_execution_start',toolCallId:call.call_id,toolName:call.name,args:original});
      send({type:'extension_ui_request',method:'input',id:'ui-1',title:'orbita:workflow:'+context.token,placeholder:JSON.stringify(call)});
      break;
    case 'extension_ui_response': {
      if (request.id === 'read-gate') {
        assert.equal(request.value, 'allowed');
        send({type:'tool_execution_end',toolCallId:'missing',toolName:'read',isError:true,result:{content:[]}});
        send({type:'tool_execution_start',toolCallId:call.call_id,toolName:call.name,args:original});
        send({type:'extension_ui_request',method:'input',id:'host-gate',title:'orbita:hook_budget:'+context.token,
          placeholder: JSON.stringify({name:call.name,call_id:call.call_id})});
        break;
      }
      if (request.id === 'host-gate') {
        assert.equal(request.value, 'allowed');
        send({type:'extension_ui_request',method:'input',id:'ui-1',title:'orbita:workflow:'+context.token,placeholder:JSON.stringify(call)});
        break;
      }
      if (request.id === 'permit') {
        assert.equal(request.value, 'allowed');
        appendFileSync('permitted',header.id);
        await new Promise(resolve => setTimeout(resolve,30000));
        break;
      }
      assert.equal(request.id, 'ui-1');
      const output = JSON.parse(request.value);
      assert.equal(output.source?.session_id, 'author-session', request.value);
      assert.equal(output.messages.length, 1);
      assert.equal(output.messages[0].text, 'secret evidence');
      send({type:'tool_execution_end',toolCallId:call.call_id,toolName:call.name,isError:false});
      const text = readFileSync('verdict','utf8');
      send({type:'message_end',message:{role:'assistant',stopReason:'stop',content:[{type:'text',text}],usage:{input:5,output:3,cacheRead:1,cacheWrite:0,totalTokens:9}}});
      if (existsSync('stall')) await new Promise(resolve => setTimeout(resolve, 30000));
      if (existsSync('interrupt')) process.exit(1);
      send({type:'agent_settled',aborted:false});
      break frames;
    }
    default: throw Error('Unexpected request '+request.type);
  }
}
