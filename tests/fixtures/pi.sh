#!/bin/sh
set -eu
if [ "${1-}" = --version ]; then
    echo 1.6.1
    exit
fi
token=$(sed -n 's/.*"token":"\([^"]*\)".*/\1/p' "$ORBITA_CONTEXT")
session_file=
model=
effort=medium
prev=
for arg do
    case "$prev" in
        --session) session_file=$arg; touch "$arg" ;;
        --model) model=$arg ;;
        --thinking) effort=$arg ;;
    esac
    prev=$arg
done

# One-shot workflow samples use the frozen transcript, outside the RPC conversation.
if [ -z "$session_file" ] && grep -q '"session_file"' "$ORBITA_CONTEXT"; then
    exec node -e '
        const fs = require("node:fs");
        const ctx = JSON.parse(fs.readFileSync(process.env.ORBITA_CONTEXT));
        const records = fs.readFileSync(ctx.session_file, "utf8").trim().split("\n").map(JSON.parse);
        const assert = require("node:assert/strict");
        const last = records.at(-1).message;
        assert.equal(records[0].type, "session");
        assert.equal(last.role, "assistant");
        assert.equal(ctx.model, last.provider + "/" + last.model);
        assert.equal(ctx.model, process.argv[1]);
        console.log(JSON.stringify({type:"orbita_sample",model:ctx.model,stopReason:"stop",
          text:JSON.stringify({passed:true,feedback:""}),usage:{input:2,output:1,totalTokens:3}}));
    ' "$model"
fi

# The host reserves the IDs. Both development and research must echo its receipt.
workflow_rpc='
function workflowCall(token, name, args, id) {
  const assert = require("node:assert/strict");
  const fs = require("node:fs");
  const route = name === "delegate_task" ? "orch" : "workflow";
  console.log(JSON.stringify({type:"extension_ui_request",method:"input",id,
    title:"orbita:"+route+":"+token,placeholder:JSON.stringify({name,args,call_id:id})}));
  const line = Buffer.alloc(65536);
  let size = 0;
  while(line[size-1] !== 10) {
    const count = fs.readSync(0,line,size,line.length-size);
    assert(count > 0, "Missing workflow tool response");
    size += count;
  }
  const response = JSON.parse(line.toString("utf8",0,size));
  assert.equal(response.type,"extension_ui_response");
  assert.equal(response.id,id);
  const result = JSON.parse(response.value);
  assert(!result.error, response.value);
  if (name !== "delegate_task") return result;
  assert.equal(result.status,"staged");
  assert.equal(result.recorded,false);
  assert(["async","wait"].includes(result.mode));
  if (args.mode !== undefined) assert.equal(result.mode,args.mode);
  assert.equal(result.should_yield,result.mode === "wait");
  const {task_id,thread_id,mode} = result;
  return {task_id,thread_id,mode};
}
'

# Model stable session identities across resumptions and independent reviewers.
session_id="fixture-$(printf '%s' "$session_file" | cksum | awk '{print $1}')"
if grep -q '"name":"approve_review"' "$ORBITA_CONTEXT"; then
    session_id="$session_id-$$"
fi

write_answer_regression() {
    printf '%s\n' 'value=$(cat src/answer.txt)' 'if [ "$value" != 42 ]; then' '    echo "ORBITA_ASSERTION answer_value fail $value"' '    echo EXPECTED_WRONG_ANSWER' '    exit 1' 'fi' 'echo "ORBITA_ASSERTION answer_value pass $value"' > src/check-answer.sh
}

while IFS= read -r frame; do
    case "$frame" in
        *'"id":"get_available_thinking_levels"'*)
            echo '{"type":"response","id":"get_available_thinking_levels","success":true,"data":{"levels":["low","medium","high","max"]}}' ;;
        *'"id":"get_state"'*)
            if [ "$model" != fixture/offline ]; then effort=medium; fi
            echo '{"type":"response","id":"get_state","success":true,"data":{"model":{"provider":"fixture","id":"offline"},"thinkingLevel":"'"$effort"'","sessionFile":"'"$session_file"'","sessionId":"'"$session_id"'"}}' ;;
        *'"id":"get_commands"'*)
            echo '{"type":"response","id":"get_commands","success":true,"data":{"commands":[{"name":"orbita-protocol","source":"extension"}]}}' ;;
        *'"id":"prompt"'*)
            request=$frame
            session_bytes=0
            if [ -n "$session_file" ]; then session_bytes=$(wc -c < "$session_file"); fi
            # Match the same role rules and conversational input that Pi receives.
            rules=$(awk '1' "$(dirname "$ORBITA_CONTEXT")/system.txt")
            case "$rules" in
                'Loop role: '*) rules="Loop action: $(sed -n 's/.*\"role_event\":{[^}]*\"phase\":\"\([^\"]*\)\".*/\1/p' "$ORBITA_CONTEXT") $rules" ;;
            esac
            frame="$rules $request"
            case "$model:$frame" in
                *'Wait for background shutdown'*) exec /bin/sleep 60 ;;
                *'Telegram side question.'*)
                    output=3
                    case "$frame" in *'慢旁问'*) sleep 1 ;; esac
                    evidence_id=$(printf '%s\n' "$request" | sed -n 's/.*Citable events\\n> - ID: \([0-9][0-9]*\).*/\1/p')
                    result='{"status":"answer","summary":"已保存的研究材料与当前版本支持这个答复。","evidence_ids":['"$evidence_id"']}' ;;
                *'Telegram guidance.'*)
                    output=3
                    case "$frame" in
                        *'跨任务验收'*)
                            case "$frame" in
                                *'Routing note'*) result='{"status":"apply","summary":"会在冻结的规格范围内补充验收。"}' ;;
                                *) result='{"status":"escalate","summary":"涉及已规划的其他子任务。"}' ;;
                            esac ;;
                        *'核对双进程下的共享配额'*) result='{"status":"apply","summary":"两个进程共享同一配额桶，建议单独核验耗尽行为。"}' ;;
                        *) result='{"status":"apply","summary":"会在冻结的规格范围内补充验收。"}' ;;
                    esac ;;
                *'Loop action: brainstorm_'*|*'Loop action: research_'*)
                    node -e "$workflow_rpc"'/*BRAINSTORM_FIXTURE*/' "$request" "$effort"
                    continue ;;
                *'Loop action: scout'*)
                    output=6
                    case "$frame" in
                        *'ENVIRONMENT_MARKER'*) result='{"status":"skip","summary":"Environment failure"}' ;;
                        *) result='{"status":"found","evidence":"regression：src/answer.txt 的值错误","title":"Repair the answer","objective":"Return 42","constraints":"Preserve the interface","acceptance_criteria":"Answer check passes","paths":["src/answer.txt"]}' ;;
                    esac ;;
                *'Loop action: branch_name'*)
                    output=2
                    result='{"status":"named","branch_slug":"answer-workflow"}' ;;
                *'Loop action: plan'*)
                    output=4
                    case "$frame" in
                        *'Strategy feedback fixture'*)
                            if grep -q '"name":"add_acceptance"' "$ORBITA_CONTEXT"; then
                                result='{"status":"planned","summary":"Write the answer","criteria":["Return 42","Include the companion"]}'
                            else
                                test "$(cat src/answer.txt)" = 42
                                case "$frame" in
                                    *'Strategy change request'*'Output was not mirrored'*) result='{"status":"planned","summary":"Regenerate both outputs"}' ;;
                                    *'Strategy change request'*'Answer already verified'*) result='{"status":"planned","summary":"Mirror the verified answer"}' ;;
                                    *) exit 2 ;;
                                esac
                            fi ;;
                        *'Write the companion from the accepted answer'*)
                            test "$(cat src/answer.txt)" = 42
                            result='{"status":"planned","summary":"Export the answer","paths":["src/companion.txt"]}' ;;
                        *'补一下旧接口兼容的验收'*)
                            result='{"status":"planned","summary":"已纳入旧接口兼容验收。","paths":["src/answer.txt"]}' ;;
                        *'改进答案工作流'*)
                            if grep -q '"name":"delegate_task"' "$ORBITA_CONTEXT"; then
                                result='{"status":"split","summary":"Set the answer, then export it","branch_slug":"answer-workflow","subtasks":["Set the answer\nSet the initial answer to 42","Export the answer\nWrite the companion from the accepted answer"]}'
                            else
                                result='{"status":"planned","summary":"Fix the answer file","paths":["src/answer.txt"]}'
                            fi ;;
                        *'Hold separate checkout B'*) result='{"status":"planned","summary":"Update companion only","paths":["src/companion.txt"]}' ;;
                        *'Test-first regression fixture'*|*'Post-hoc regression fixture'*)
                            result='{"status":"planned","summary":"Keep the test separate from implementation.","paths":["src/answer.txt","src/check-answer.sh"]}' ;;
                        *'Update a long answer fixture'*)
                            result='{"status":"planned","summary":"Update both outputs.","paths":["src/answer.txt","src/companion.txt"]}' ;;
                        *'Need the companion file'*)
                            test "$(cat src/answer.txt)" = 42
                            result='{"status":"planned","summary":"Include the companion file","paths":["src/answer.txt","src/companion.txt"]}' ;;
                        *) result='{"status":"planned","summary":"Fix the answer file","paths":["src/answer.txt"]}' ;;
                    esac ;;
                *'Loop action: implement'*)
                    output=8
                    # A resumed implementation receives only the delta to its planning turn.
                    history=
                    if [ -s "$session_file" ]; then history=$(awk '1' "$session_file"); fi
                    case "$frame $history" in
                        *'Strategy feedback fixture'*)
                            if [ "$(cat src/answer.txt)" = initial ]; then
                                echo 42 > src/answer.txt
                                result='{"status":"candidate","summary":"Wrote the answer"}'
                            else
                                case "$request" in
                                    *'Mirror the verified answer'*)
                                        cp src/answer.txt src/companion.txt
                                        result='{"status":"candidate","summary":"Mirrored the answer"}' ;;
                                    *'Regenerate both outputs'*)
                                        result='{"status":"replan","reason":"Answer already verified","summary":"Keep the existing answer."}' ;;
                                    *'Acceptance changes since the previous review'*)
                                        result='{"status":"replan","reason":"Output was not mirrored","summary":"Reconsider the assumed single output."}' ;;
                                    *) exit 2 ;;
                                esac
                            fi ;;
                        *'Hold separate checkout'*) exec /bin/sleep 60 ;;
                        *'Use matching repair history'*)
                            case "$frame" in *'private-log-data'*) exit 2 ;; esac
                            case "$frame" in *'Preserve answer contract'*'Historical repair hints'*'answer_value'*) ;; *) exit 2 ;; esac
                            echo second > src/answer.txt
                            result='{"status":"candidate","summary":"Checked matching guidance and prior evidence."}' ;;
                        *'Test-first regression fixture'*'Write regression tests only in this round.'*)
                            test "$(cat src/answer.txt)" = initial
                            write_answer_regression
                            result='{"status":"candidate","summary":"Added a test for the old value."}' ;;
                        *'Post-hoc regression fixture'*)
                            write_answer_regression
                            echo 42 > src/answer.txt
                            result='{"status":"candidate","summary":"Fixed the value and added a regression test."}' ;;
                        *'Test-first regression fixture'*)
                            test -f src/check-answer.sh
                            echo 42 > src/answer.txt
                            result='{"status":"candidate","summary":"Fixed the value and preserved the regression test."}' ;;
                        *'Alternating assertion fixture'*)
                            case "$(cat src/answer.txt)" in
                                initial) value=first ;;
                                first) value=second ;;
                                second) value=third ;;
                                third) value=fourth ;;
                                fourth)
                                    case "$frame" in *'Recent failed checks and commits'*'answer / odd'*'answer / even'*) ;; *) exit 2 ;; esac
                                    value=42 ;;
                                *) exit 2 ;;
                            esac
                            printf '%s\n' "$value" > src/answer.txt
                            result='{"status":"candidate","summary":"Changed the answer path."}' ;;
                        *'Repeated assertion fixture'*)
                            case "$(cat src/answer.txt)" in
                                initial) value=first ;;
                                first) value=second ;;
                                second) value=third ;;
                                third)
                                    case "$frame" in *'Recent failed checks and commits'*'answer / answer_value'*) ;; *) exit 2 ;; esac
                                    value=42 ;;
                                *) exit 2 ;;
                            esac
                            printf '%s\n' "$value" > src/answer.txt
                            result='{"status":"candidate","summary":"Changed the answer path."}' ;;
                        *'Update a long answer fixture'*)
                            echo 42 > src/answer.txt
                            awk 'BEGIN { for (i=0; i<18; i++) printf "Observed companion line %02d with answer 42\n", i }' > src/companion.txt
                            result='{"status":"candidate","summary":"Updated both outputs."}' ;;
                        *'并行研究夹具'*'Implement the scope approved'*)
                            echo 42 > src/answer.txt
                            result='{"status":"candidate","summary":"Set the answer for the accepted design"}' ;;
                        *'Set the initial answer to 42'*)
                            echo 42 > src/answer.txt
                            result='{"status":"candidate","summary":"Set the answer"}' ;;
                        *'Write the companion from the accepted answer'*)
                            cp src/answer.txt src/companion.txt
                            result='{"status":"candidate","summary":"Exported the answer"}' ;;
                        *'Request a path outside project policy'*)
                            result='{"status":"replan","summary":"Need an unauthorized file","paths":["outside.txt"]}' ;;
                        *'Update the answer and its companion'*)
                            echo 42 > src/answer.txt
                            echo companion > src/companion.txt
                            result='{"status":"candidate","summary":"Updated both files"}' ;;
                        *)
                            if [ "$(cat src/answer.txt)" = first-attempt ]; then echo 42; else echo first-attempt; fi > answer.tmp
                            mv answer.tmp src/answer.txt
                            result='{"status":"candidate","summary":"Updated the answer"}' ;;
                    esac ;;
                *'Loop action: review'*)
                    # Review must use the checkout, diff and check receipts without the author's narrative.
                    case "$frame" in
                        *'Historical repair hints'*|*'Implementer summary'*|*'Historical event index'*|*'Recent failed checks and commits'*)
                            echo 'Review received implementation history' >&2; exit 2 ;;
                    esac
                    grep -q '"evidence_db":null' "$ORBITA_CONTEXT" || exit 2
                    grep -q '"kind":"check_receipt"' "$ORBITA_CONTEXT" || exit 2
                    output=2
                    case "$frame" in
                        *'Supplemental development fixture'*|*'Scope decision development fixture'*)
                            test "$(cat src/answer.txt)" = 42
                            result='{"status":"approve","summary":"Checked the answer against the delivered file.","scenario":"supplement"}'
                            case "$frame" in
                                *'Scope decision development fixture'*) result='{"status":"reject","summary":"The fallback needs a user decision.","scenario":"scope"}' ;;
                                *'Trace each original'*) result='{"status":"reject","summary":"Reproduce an empty input.","scenario":"request"}' ;;
                            esac ;;
                        *'Strategy feedback fixture'*)
                            case "$frame" in *'Acceptance changes since the previous review'*|*'acceptance_delta'*|*'Output was not mirrored'*|*'Answer already verified'*) exit 2 ;; esac
                            if [ -f src/companion.txt ]; then
                                test "$(cat src/companion.txt)" = 42
                                source_read=yes
                                result='{"status":"approve","summary":"Both outputs checked.","acceptance":[{"id":1,"state":"verified","summary":"Answer verified","evidence":{"check":"answer"}},{"id":2,"state":"verified","summary":"Companion verified","evidence":{"path":"src/companion.txt","line":1}}]}'
                            else
                                result='{"status":"reject","summary":"Missing companion","acceptance":[{"id":1,"state":"verified","summary":"Answer verified","evidence":{"check":"answer"}},{"id":2,"state":"failed","summary":"Companion missing"}]}'
                            fi ;;
                        *'Update a long answer fixture'*'Review scope'*'Index: 2'*)
                            interrupted="$(dirname "$ORBITA_CONTEXT")/../review-interrupted-once"
                            if [ ! -e "$interrupted" ]; then touch "$interrupted"; exit 2; fi
                            result='{"status":"approve","summary":"Second part checked."}' ;;
                        *'并行研究夹具'*)
                            source_read=yes
                            result='{"status":"reject","summary":"第二条缺少证据：候选没有交付输出文件。"}' ;;
                        *'Use review_acceptance'*|*'实现后读取 src/answer.txt，内容为 first-attempt。'*)
                            source_read=yes
                            result='{"status":"approve","summary":"已核对修改后的内容。","acceptance":[{"id":1,"state":"verified","summary":"候选文本符合要求。","evidence":{"path":"src/answer.txt","line":1}}],"findings":[]}' ;;
                        *'采用整数约定'*) result='{"status":"approve","summary":"已按当前决定核对整数结果。"}' ;;
                        *'Confirm answer type'*) result='{"status":"blocked","summary":"请选择返回类型。","options":{"A":"沿用整数","B":"改用文本"}}' ;;
                        *) result='{"status":"approve","summary":"The check covers the corrected answer"}' ;;
                    esac ;;
                *) exit 1 ;;
            esac
            case "$result:$frame" in
                '{"status":"planned",'*)
                    criteria='[1]'
                    case "$frame" in *'并行研究夹具'*'Implement the scope approved'*) criteria='[1,2]' ;; esac
                    slug=''
                    if grep -q '"name":"name_branch"' "$ORBITA_CONTEXT"; then slug=',"branch_slug":"answer-workflow"'; fi
                    steps='[{"criteria":'"$criteria"',"expected":"Matches the requested observable result"}]'
                    regression=''
                    case "$frame" in
                        *'Test-first regression fixture'*) regression=',"regression":{"check":"answer","test_paths":["src/check-answer.sh"],"test_first":true}' ;;
                        *'Post-hoc regression fixture'*) regression=',"regression":{"check":"answer","test_paths":["src/check-answer.sh"],"test_first":false}' ;;
                        *'并行研究夹具'*'Implement the scope approved'*) steps='[{"criteria":[1],"check":"answer","assertion":"answer_value","expected":"42"},{"criteria":[2],"check":"answer","assertion":"output_exists","expected":"A published output exists"}]' ;;
                    esac
                    result="${result%\}}"',"deliverable":"Requested answer behavior","verification":'"$steps$slug$regression"'}' ;;
            esac
            echo '{"type":"response","id":"prompt","success":true,"data":{"disposition":"started"}}'
            echo '{"type":"agent_start"}'
            if grep -q '"name":"review_acceptance"' "$ORBITA_CONTEXT"; then source_read=yes; fi
            if [ "${source_read:-}" = yes ]; then
                echo '{"type":"tool_execution_start","toolName":"codemode","toolCallId":"script"}'
                echo '{"type":"tool_execution_start","toolName":"read","toolCallId":"script/1","parentToolCallId":"script","args":{"path":"src/answer.txt"}}'
                echo '{"type":"tool_execution_end","toolName":"read","toolCallId":"script/1","parentToolCallId":"script","isError":false,"result":{"details":{"source_read":{"path":"src/answer.txt","first_line":1,"last_line":1,"truncated":false}}}}'
                echo '{"type":"tool_execution_end","toolName":"codemode","toolCallId":"script","isError":false}'
            fi
            if [ "${source_read:-}" = yes ] && [ -f src/companion.txt ]; then
                echo '{"type":"tool_execution_start","toolName":"read","toolCallId":"direct","args":{"path":"src/companion.txt"}}'
                echo '{"type":"tool_execution_end","toolName":"read","toolCallId":"direct","isError":false,"result":{"details":{"source_read":{"path":"src/companion.txt","first_line":1,"last_line":1,"truncated":false}}}}'
            fi
            node -e "$workflow_rpc"'
const r=JSON.parse(process.argv[1]), output=Number(process.argv[2]), token=process.argv[3]
const schemas=JSON.parse(require("fs").readFileSync(process.env.ORBITA_CONTEXT,"utf8")).operations||[]
const ops=new Set(schemas.map(t=>t.name))
const emit=x=>console.log(JSON.stringify(x))
let counter=0
const batch=[]
function call(name,args={}) {
  if(!ops.has(name) && name!=="request_decision") return
  const toolCallId="op-"+(++counter)
  emit({type:"tool_execution_start",toolCallId,toolName:name,args})
  const operation={name,args}
  if(name==="delegate_task") {
    operation.delegation=workflowCall(token,name,args,toolCallId)
    batch.push({type:"toolCall",name,id:toolCallId,arguments:args})
  }
  if(name==="request_decision") workflowCall(token,name,args,toolCallId)
  emit({type:"tool_execution_end",toolCallId,toolName:name,isError:false,result:{details:{token,dispatch:name==="delegate_task",operation}}})
}
switch(r.status) {
case "found": call("report_defect",{task:r.objective,title:r.title,paths:r.paths}); break
case "planned": for(const text of r.criteria||[]) call("add_acceptance",{text}); call("plan_files",{paths:r.paths}); break
case "split": r.subtasks.forEach(task=>call("delegate_task",{task,role:"implementer"})); break
case "replan": if(r.reason) call("request_replan",{reason:r.reason}); else call("request_paths",{paths:r.paths}); break
case "progress": call("save_progress"); break
case "approve": case "reject":
  const schema=schemas.find(t=>t.name==="review_acceptance")?.parameters
  const detailed=schema?.required?.includes("counterexample")
  const delivery={counterexample:"The initial value fails the answer assertion.",delivery:"src/answer.txt:1"}
  for(const {evidence,...a} of r.acceptance||[]) call("review_acceptance",{...a,...evidence,...(detailed?delivery:{})})
  const prior=schemas.find(t=>t.name==="resolve_finding")?.parameters.properties.receipt_id.enum||[]
  const request=r.scenario==="request" && !prior.length && ops.has("request_review_evidence")
  const scope=r.scenario==="scope"
  if(detailed && !r.acceptance) for(const id of schema.properties.id.enum) {
    const state=id===1 && (request||scope) ? (scope?"tradeoff_pending":"unverified") : "verified"
    call("review_acceptance",{id,state,summary:state==="verified"?"Read the changed answer.":r.summary,path:"src/answer.txt",line:1,...delivery})
  }
  if(request) for(let i=0;i<2;i++) call("request_review_evidence",{goal_id:1,question:"Reproduce empty input"})
  for(const receipt_id of prior) {
    if(r.scenario) call("resolve_finding",{receipt_id,outcome:scope?"needs_user":"reject",evidence:"Checked the 42 fallback in the delivered answer.",path:"src/answer.txt",line:1})
    else call("resolve_finding",{receipt_id,outcome:"fixed",evidence:"Re-read the companion output.",path:"src/companion.txt",line:1})
  }
  call((r.scenario ? !scope && !request : r.status==="approve")?"approve_review":"request_changes"); break
case "blocked": call("request_decision",{questions:[{header:"返回类型",question:r.summary,options:Object.values(r.options).map(label=>({label}))}]}); break
case "answer": for(const id of r.evidence_ids) call("cite_event",{id}); break
case "apply": call("apply_guidance"); break
case "escalate": call("ask_manager"); break
}
// A replanned parent retains its branch and no longer exposes name_branch.
if(r.branch_slug) {
  call("name_branch",{slug:r.branch_slug})
}
if(r.regression) call("plan_regression",r.regression)
if(batch.length) emit({type:"turn_end",message:{role:"assistant",stopReason:"toolUse",content:batch}})
const file=process.argv[4], fs=require("node:fs")
const reply={role:"assistant",provider:"fixture",model:"offline",stopReason:"stop",
  content:[{type:"text",text:r.summary||r.evidence||r.premise||r.branch_slug}],
  usage:{input:10,output,cacheRead:2,cacheWrite:1,totalTokens:13+output}}
// Integration fixtures may already have recorded the turn before emitting it.
if(file && fs.statSync(file).size === Number(process.argv[6])) {
  const records=fs.readFileSync(file,"utf8").split("\n").filter(Boolean).map(JSON.parse)
  const append=record=>fs.appendFileSync(file,JSON.stringify(record)+"\n")
  if(!records.length) append({type:"session",version:3,id:process.argv[5],cwd:process.cwd()})
  let parentId=records.length > 1 ? records.at(-1).id : null
  let index=records.length
  for(const message of [{role:"user",content:JSON.parse(process.argv[7]).message},reply]) {
    const id="message-"+(++index)
    append({type:"message",id,parentId,message})
    parentId=id
  }
}
emit({type:"message_end",message:reply})
' "$result" "$output" "$token" "$session_file" "$session_id" "$session_bytes" "$request"
            if [ "$output" -eq 2 ]; then
                echo '{"type":"compaction_end","reason":"threshold","aborted":false,"result":{"tokensBefore":4000,"usage":{"input":5,"output":2,"cacheRead":0,"cacheWrite":0,"totalTokens":7}}}'
            fi
            echo '{"type":"agent_settled","aborted":false}'
            exit ;;
    esac
done
