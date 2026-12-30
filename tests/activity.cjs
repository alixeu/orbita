const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { lastWeek, report, publish } = require('../.github/scripts/activity.cjs');

test('one report for the last complete UTC week including the year boundary', () => {
  const week = lastWeek(new Date('2027-01-04T00:00:01Z'));
  assert.deepEqual(week, { first: '2026-12-28', last: '2027-01-03' });
  const calls = [];
  const body = report('example/robots', week, args => {
    calls.push(args.join(' '));
    return { incomplete_results: false, total_count: calls.length };
  });
  assert.match(body, /新建 Issue：1/);
  assert.match(body, /合并 PR：2/);
  assert.match(body, /运行：3/);
  assert.ok(calls.every(c => c.includes('2026-12-28..2027-01-03')));
  assert.throws(() => report('example/robots', week, () => ({ incomplete_results: true })));
});

test('reconcile a lost creation reply; update the bot-owned comment across pages', () => {
  const repo = 'example/robots', marker = '<!-- orbita:weekly:example/robots:2026-12-28 -->';
  const comments = [];
  let creates = 0, updates = 0;
  function api(query, vars) {
    if (query.startsWith('query')) {
      const nodes = vars.cursor ? comments : [{ id: 'other', body: marker, viewerDidAuthor: false }];
      return { repository: { discussion: { id: 'D', comments: { nodes,
        pageInfo: { hasNextPage: !vars.cursor, endCursor: vars.cursor ? null : 'next' } } } } };
    }
    if (query.includes('addDiscussionComment')) {
      creates++;
      comments.push({ id: 'reply', viewerDidAuthor: true, discussion: { id: 'D' }, body: vars.body });
      throw new Error('response lost');
    }
    assert.equal(vars.id, 'reply');
    updates++;
    comments[0].body = vars.body;
    return { updateDiscussionComment: { comment: comments[0] } };
  }
  const body = 'first\n' + marker;
  assert.throws(() => publish(repo, 5, body, api), /response lost/);
  assert.equal(publish(repo, 5, body, api), 'reply');
  assert.equal(publish(repo, 5, 'new\n' + marker, api), 'reply');
  assert.equal(creates, 1);
  assert.equal(updates, 1);
});

test('the weekly jobs pass the exact report to the Discussion and can retry it', t => {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'weekly-report-'));
  t.after(() => fs.rmSync(cwd, { recursive: true, force: true }));
  const file = name => path.join(cwd, name);
  const env = {
    PATH: cwd + path.delimiter + path.dirname(process.execPath),
    GITHUB_REPOSITORY: 'example/robots', GITHUB_RUN_ID: '17',
    GITHUB_STEP_SUMMARY: file('summary'), GITHUB_OUTPUT: file('output'),
    ORBITA_REPORT_DISCUSSION: '5',
  };
  // Only gh is replaced. Both jobs use the production entry point and GitHub file format.
  fs.writeFileSync(file('gh'), `#!/usr/bin/env node
const fs = require('node:fs');
const assert = require('node:assert/strict');
const [, , api, route] = process.argv;
assert.equal(api, 'api');
let result;
if (route === 'repos/example/robots/actions/runs/17') result = {created_at:'2027-01-04T00:00:01Z'};
else if (route === 'search/issues') result = {total_count:3, incomplete_results:false};
else if (route === 'repos/example/robots/actions/workflows/orbita.yml/runs') result = {total_count:4};
else {
  assert.equal(route, 'graphql');
  const {query, variables} = JSON.parse(fs.readFileSync(0));
  if (query.startsWith('query')) {
    assert.deepEqual(variables, {owner:'example', name:'robots', number:5, cursor:null});
    const nodes = fs.existsSync('reply') ? [JSON.parse(fs.readFileSync('reply'))] : [];
    result = {data:{repository:{discussion:{id:'D', comments:{nodes, pageInfo:{hasNextPage:false}}}}}};
  } else {
    assert.match(query, /addDiscussionComment/);
    const comment = {id:'R', discussion:{id:variables.id}, viewerDidAuthor:true, body:variables.body};
    fs.writeFileSync('reply', JSON.stringify(comment), {flag:'wx'});
    result = {data:{addDiscussionComment:{comment}}};
  }
}
console.log(JSON.stringify(result));
`, { mode: 0o700 });
  const run = action => execFileSync(process.execPath, [require.resolve('../.github/scripts/activity.cjs'), action],
    {cwd, env, encoding:'utf8'});
  run('report');
  const summary = fs.readFileSync(file('summary'), 'utf8');
  assert.equal(fs.readFileSync(file('output'), 'utf8'), `body<<ORBITA_END\n${summary}ORBITA_END\n`);
  assert.match(summary, /2026-12-28 至 2027-01-03 UTC/);
  env.REPORT_BODY = summary.slice(0, -1);
  assert.equal(run('publish'), 'Discussion comment R\n');
  assert.equal(run('publish'), 'Discussion comment R\n');
  assert.equal(JSON.parse(fs.readFileSync(file('reply'))).body, env.REPORT_BODY);
});
