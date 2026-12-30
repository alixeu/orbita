// Both independent document sessions must resolve the commit from their own prompt.
// The project baseline still contains "initial". The brief supplies neither a SHA nor an answer.
const head = message.match(/^> Candidate commit: ([0-9a-f]{40})$/m)?.[1];
assert(head, `Missing source candidate in ${message}`);
const answer = require("node:child_process").execFileSync(
    "git", ["show", `${head}:src/answer.txt`], {encoding:"utf8"}
).trim();
const text = `The answer at ${head} is ${answer}.`;
if (phase === "brainstorm_overall") {
    assert.equal(context.workflow_role, "scribe");
    save("proposal.md", `${text}\n`);
    use("request_review", {paths:["proposal.md"]});
} else {
    assert.equal(phase, "brainstorm_verify");
    assert.equal(context.workflow_role, "proofreader");
    assert(has(text));
    use("check_document", {path:"proposal.md", quote:text, assessment:"Matches the source file."});
    use("approve_review", {assessment:"Checked the document against the source commit."});
}
