// From repository root: node docs/agent-workflow/hook-redesign/pi-probe.mjs
import {resolve} from 'node:path'
import {pathToFileURL} from 'node:url'
import assert from 'node:assert/strict'
const {runToolCall} = await import(pathToFileURL(resolve('tests/offline/node_modules/@earendil-works/pi-agent-core/dist/agent-loop.js')))
for (const mode of ['invalid','block','return','mutate','throw']) {
  const trace=[]
  const tool={name:'echo',parameters:{type:'object',properties:{n:{type:'number'}},required:['n']},async execute(id,args){trace.push(['execute',args.n]);if(mode==='throw')throw Error('test');return {content:[{type:'text',text:String(args.n)}],details:{}}}}
  const result=await runToolCall({type:'toolCall',id:'probe',name:'echo',arguments:mode==='invalid'?{}:{n:1}},{tools:[tool],context:{messages:[],tools:[tool]},assistantMessage:{role:'assistant',content:[]},beforeToolCall({args}){trace.push('before');if(mode==='block')return {block:true,terminate:true};if(mode==='return')return {updatedInput:{n:2}};if(mode==='mutate')args.n='wrong type'},afterToolCall({isError}){trace.push(['after',isError])}})
  console.log(mode,JSON.stringify(trace),result.isError,result.result.terminate)
  assert.deepEqual(trace, mode==='invalid'?[]:mode==='block'?['before']:['before',['execute',mode==='mutate'?'wrong type':1],['after',mode==='throw']])
  assert.equal(result.isError,['invalid','block','throw'].includes(mode))
  if(mode==='block')assert.equal(result.result.terminate,true)
}
