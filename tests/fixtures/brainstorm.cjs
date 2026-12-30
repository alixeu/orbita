// Embedded inside a single-quoted node -e argument in pi.sh. Keep quotes double.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const directory = path.dirname(process.env.ORBITA_CONTEXT);
const context = JSON.parse(fs.readFileSync(process.env.ORBITA_CONTEXT, "utf8"));
const rules = fs.readFileSync(path.join(directory, "system.txt"), "utf8");
const phase = context.role_event?.phase ?? rules.match(/^Loop action: (brainstorm_\w+)/m)[1];
const {message} = JSON.parse(process.argv[1]);
const has = text => message.includes(text);
const tools = new Set(context.operations.map(tool => tool.name));
const send = event => console.log(JSON.stringify(event));
const scratch = name => path.join(directory, "..", name);

let calls = 0;
const batch = [];
function use(toolName, args = {}) {
    assert(tools.has(toolName), `Missing tool ${toolName} for ${phase}`);
    const details = {token: context.token, operation: {name: toolName, args}};
    const toolCallId = `call-${++calls}`;
    if (toolName === "delegate_task") {
        send({type: "tool_execution_start", toolName, toolCallId, args});
        details.operation.delegation = workflowCall(context.token, toolName, args, toolCallId);
        details.dispatch = true;
        batch.push({type: "toolCall", id: toolCallId, name: toolName, arguments: args});
    }
    send({type: "tool_execution_end", toolName, toolCallId, isError: false, result: {details}});
}
function decide(question, options) {
    const toolCallId = `decision-${++calls}`;
    const toolName = "request_decision";
    const args = {
        questions: [{header:"标识格式", question, options:options.map(label => ({label}))}]
    };
    send({type:"tool_execution_start", toolName, toolCallId, args});
    const result = workflowCall(context.token, toolName, args, toolCallId);
    send({type:"tool_execution_end", toolName, toolCallId, isError:false,
        result:{details:{workflow:{name:toolName, call_id:toolCallId, result}}}});
}
function save(target, text) {
    assert.deepEqual(Object.keys(context.candidate_checkout), ["cwd"]);
    assert.equal(fs.realpathSync(context.candidate_checkout.cwd), process.cwd());
    assert(!tools.has("save_document"));
    fs.mkdirSync(path.dirname(target), {recursive:true});
    fs.writeFileSync(target, text);
}
function draft(title, summary) {
    save("brief.md", "# 目标\n\n确定对外契约及其边界。\n");
    save("options.md", "# 做法\n\n对比整数解析和保留原始文本。\n");
    save("proposal.md", `${title}\n\n先确认输入语义，再规定失败行为。\n\n## 验证与待确认事项\n\n重放含前导零和非法值的输入。\n`);
    use("request_review", {});
    return summary;
}
const criteria = "同一基线，分别核实设计和运行证据。";
function delegate(task) {
    use("delegate_task", {task, role: "researcher"});
}
function frame() {
    if (has("重新评估其他使用场景")) {
        delegate("核验数字排序");
    } else {
        delegate("核验前导零");
        delegate("核验数字排序");
        delegate("核验批次兼容");
    }
    return criteria;
}
const protectedProposal = [
    "Interrupted run: version 1 remains available for recovery.",
    "Unapproved edit: the draft stays in staging.",
    "Path collision: existing project documents retain their previous bytes."
];
const isProtected = () => has("Draft only. Do not change existing project documents.");
function overall() {
    assert.equal(context.todo_list_enabled, true);
    const toolCallId = `plan-${++calls}`;
    send({type:"tool_execution_start",toolName:"update_plan",toolCallId});
    send({type:"tool_execution_end",toolName:"update_plan",toolCallId,isError:false,
        result:{details:{token:context.token,todos:[{text:"Check the requested outcome and constraints.",status:"in_progress"}]}}});
    if (has("Six version fixture")) {
        const version = Math.max(1, ...Array.from(message.matchAll(/Write version (\d+)/g), match => Number(match[1])));
        if (version === 7) {
            // Snapshot the actual next-author view before save() changes the file.
            fs.writeFileSync(path.join(process.env.HOME, "before-v7.json"), JSON.stringify({
                cwd: process.cwd(), message, body: fs.existsSync("proposal.md") ? fs.readFileSync("proposal.md", "utf8") : null
            }));
        }
        save("proposal.md", `# Version ${version}\n\nRecovery rule for revision ${version}.`);
        if (isProtected()) {
            save("examples.md", protectedProposal.join("\n"));
            use("request_review", {paths: ["proposal.md", "examples.md"]});
        } else {
            use("request_review", {paths: ["proposal.md"]});
        }
        return `Review version ${version}.`;
    }
    if (has("直接给草案的简单题")) {
        const text = has("补充条件") ? `# 补充条件\n\n${"导入时保留原文。".repeat(500)}\n\n校验结束。` : "# 直接交稿";
        save("proposal.md", text);
        use("request_review", {});
        return text;
    }
    if (has("自由产物夹具")) {
        const rows = Array.from({length: 126}, (_, i) => `${i + 1},有覆盖,有覆盖`);
        save("重写 方案.md", `# 改写后的设计\r\n\r\n${"0".repeat(6000)}  \r\n`);
        save("评估/逐题/复评.csv", `编号,精简前,精简后\n${rows.join("\n")}\n`);
        use("request_review", {paths: ["重写 方案.md", "评估/逐题/复评.csv"]});
        return "交付改写后的设计与逐题对照。";
    }
    if (has("Five design files")) {
        const docs = [
            ["docs/design/README.md", "# Design README\n\nCharter overview and the active document set.\n"],
            ["docs/design/charter.md", "# Charter\n\nAuthorization boundaries for the maintained system.\n"],
            ["docs/design/safety.md", "# Safety\n\nStop conditions and recovery limits.\n"],
            ["docs/design/ledger.md", "# Ledger\n\nDecision records and evidence links.\n"],
            ["docs/design/operations.md", "# Operations\n\nOn-call steps and backup checks.\n"]
        ];
        for (const [target, body] of docs) save(target, body);
        use("request_review", {paths: docs.map(([target]) => target)});
        return "Deliver the five design documents in the candidate area.";
    }
    if (has("按行恢复汇报夹具")) {
        save("恢复.md", "# 批次恢复\n\n保留行标识。\n\n## 重试策略\n\n只重试明确失败的行。成功的跳过。\n\n### 回执丢失\n\n结果未知时先对账。\n\n## 怎么验收？\n\n模拟断网，成功行仅写入一次。");
        return "只重试明确失败的行，结果未知时先对账。";
    }
    if (has("研究汇总上限夹具")) {
        for (const n of "一二三四五") delegate(`核对依据${n}`);
    } else if (has("事实核验夹具")) {
        delegate("查找证据和适用条件");
    } else {
        return frame();
    }
    return criteria;
}

function checkIndexedEvidence() {
    assert(has("Evidence index"));
    const ending = "证".repeat(1000);
    assert(!has(ending));
    assert(JSON.stringify(context.evidence).includes(ending));
}
function analyze() {
    assert(!has("Research results\n"));
    if (has("研究汇总上限夹具")) {
        if (has("确认前序结果齐备")) {
            checkIndexedEvidence();
            return "已检查依赖材料。";
        }
        return "证".repeat(2700);
    }
    if (has("查找证据和适用条件")) return "事实依据：资料支持方案 A，适用条件待核实。";
    if (has("> 核验前导零")) {
        if (has("首次即拒绝")) {
            send({type: "message_end", message: {role: "assistant", stopReason: "error",
                errorMessage: "Invalid prompt: your prompt was flagged as potentially violating our usage policy.",
                content: [{type: "text", text: "拒绝时的残片"}]}});
            return;
        }
        if (has("长正文夹具")) return `# 核验记录\n\n${"保留前导零。".repeat(800)}\n\n001 原样保留`;
        return "前导零有意义";
    }
    const failed = scratch("analysis-failed-once");
    const dependent = scratch("dependent-analysis-started");
    if (has("> 核验数字排序")) {
        if (has("模拟一次分析失败") && !fs.existsSync(failed)) {
            const signal = new Int32Array(new SharedArrayBuffer(4));
            for (let i = 0; i < 100 && !fs.existsSync(dependent); i++) Atomics.wait(signal, 0, 0, 50);
            assert(fs.existsSync(dependent), "The dependent assignment must start while sorting is still running");
            fs.writeFileSync(failed, "");
            process.exit(2);
        }
        return "数字排序更直观";
    }
    assert(has("> 核验批次兼容"));
    if (has("模拟一次分析失败")) {
        assert(!fs.existsSync(failed));
        fs.writeFileSync(dependent, "");
    }
    return "导入契约需兼容";
}
function supervise() {
    if (tools.has("accept_contribution")) use("accept_contribution", {adopted: "证据可供下游使用。"});
    return "证据可供下游使用。";
}
function combine() {
    if (has("事实核验夹具")) {
        assert(has("事实依据：资料支持方案 A"));
        return draft("# 资料支持方案 A", "依据资料推荐 A。");
    }
    if (has("研究汇总上限夹具")) {
        return draft("# 长贡献已汇总", "所有子题及依赖均已核实。");
    }
    if (has("分档补查") && !has("Follow-up results\n")) {
        use("follow_up", {target: "analyst-0",
            question: "跨批次的前导零是否一致？"});
        return "存在跨批次风险。";
    }
    if (phase === "brainstorm_synthesize" && !has("并行研究夹具")) {
        assert(has("数字排序更直观"));
        const revised = has("重新评估其他使用场景");
        if (revised) assert(has("Previous draft"));
        if (has(revised ? "第二版还要求整数" : "用户需要整数") && !has("并行研究夹具")) {
            return draft("# 设计：采用整数约定。", "按人确认的整数约定整理。");
        }
        decide("需要哪种结果？", ["整数", "文本"]);
        return "整数或文本将改变输出接口的验收条件，需要用户确认。";
    }
    if (has("并行研究夹具")) {
        let title = "# 初始方案";
        if (has("退回一次") && has("Candidate documents under review") && has("复评称保留，正文缺少恢复条件。")) title = "# 修订后已写明恢复条件";
        if (has("已将双进程共享配额补查纳入子报告") || has("核对双进程下的共享配额")) title = "# 方案 v2，含双进程共享配额验收";
        use("add_acceptance", {text: "修改后答案为 42，运行 answer 检查。"});
        use("add_acceptance", {text: "输出文件存在，核对已生成的文件。"});
        if (has("Review feedback") && has("持续缺项")) title = "# 已修订但仍缺少恢复条件";
        const summary = draft(title, "已综合并行查证。");
        return summary;
    }
    assert(has("已核标识依据") && has("已核排序依据"));
    if (has("保留标识")) return draft("# 推荐方案", "两份报告已合并。");
    decide("哪种标识优先？", ["保留标识", "整数"]);
    return "需确定排序语义。";
}
function verify() {
    assert(has("Candidate documents under review"));
    const check = (path, quote, assessment) => {
        assert(has(path) && has(quote));
        use("check_document", {path, quote, assessment});
    };
    if ((has("退回一次") || has("持续缺项")) && !has("修订后已写明恢复条件")) {
        check("proposal.md", "先确认输入语义", "复评称保留，正文缺少恢复条件。");
        use("request_changes", {reason: "复评与正文不符。"});
        return "复评与正文不符。";
    }
    if (has("slice/authorized-readback.md")) {
        check("slice/authorized-readback.md", "允许组内值班员", "范围与验收一致。");
    } else if (has("evidence/撤权验证.md")) {
        check("evidence/撤权验证.md", "已读取试验记录", "实验结果有来源。");
    } else if (has("design/知识库总览.md")) {
        check("design/知识库总览.md", "目录负责身份", "蓝图条目有前置验证。");
    } else if (has("自由产物夹具")) {
        check("重写 方案.md", "改写后的设计", "核对改写稿。");
        check("评估/逐题/复评.csv", "126,有覆盖,有覆盖", "核对原编号与复评。");
    } else if (has("Six version fixture")) {
        check("proposal.md", "Recovery rule for revision", "Checked this revision.");
        if (isProtected()) {
            check("examples.md", protectedProposal[2], "A name collision keeps project bytes intact.");
            use("approve_review", {assessment: "Verified recovery and draft boundaries.", coverage: protectedProposal.map((evidence, i) => ({
                goal_id: i ? `g1.${i+1}` : "g1", status: "met", evidence, delivery: "examples.md",
                counterexample: evidence.split(":")[0]
            }))});
            return "Checked each example.";
        }
    } else if (has("Five design files")) {
        check("docs/design/README.md", "Charter overview", "Checked the design README.");
        check("docs/design/charter.md", "Authorization boundaries", "Checked the charter.");
        check("docs/design/safety.md", "Stop conditions", "Checked safety.");
        check("docs/design/ledger.md", "Decision records", "Checked the ledger.");
        check("docs/design/operations.md", "On-call steps", "Checked operations.");
        use("approve_review", {assessment: "All five design files verified.", coverage: [{goal_id:"g1",status:"met",
            delivery:"docs/design/README.md", counterexample:"One of the five files is absent.",
            evidence:"Design README"}]});
        return "Five paths and their contents were checked.";
    } else if (has("直接给草案的简单题")) {
        check("proposal.md", has("补充条件") ? "补充条件" : "直接交稿", "核对单文件草案。");
    } else {
        check("brief.md", "确定对外契约", "界定范围。");
        check("options.md", "对比整数解析", "两种做法。");
        check("proposal.md", "先确认输入语义", "明确失败行为。");
    }
    use("approve_review", {assessment: "逐份核过正文及其依据。"});
    return "逐份核过正文及其依据。";
}
function respond() {
    switch (phase) {
        case "brainstorm_overall": return overall();
        case "research_analyze": return analyze();
        case "research_supervise": return supervise();
        case "brainstorm_synthesize": return combine();
        case "brainstorm_verify": return verify();
        default: throw new Error(`Unexpected phase ${phase}`);
    }
}

const eventId = message.match(/^\/orbita-protocol (\S+)/)?.[1];
send({type: "response", id: "prompt", success: true, data: {disposition: eventId ? "handled" : "started"}});
if (eventId) send({type:"message_end",message:{role:"custom",customType:"pi-loop.event",details:{id:eventId}}});
send({type: "agent_start"});
const text = respond();
if (text !== undefined) {
    if (batch.length) send({type: "turn_end", message: {role: "assistant", stopReason: "toolUse", content: batch}});
    send({type: "message_end", message: {role: "assistant", provider: "fixture", model: "offline", stopReason: "stop",
        content: [{type: "text", text}], usage: {input: 10, output: 3, cacheRead: 2, cacheWrite: 1, totalTokens: 16}}});
}
send({type: "agent_settled", aborted: false});
