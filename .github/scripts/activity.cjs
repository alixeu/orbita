const { execFileSync } = require('node:child_process');
const { appendFileSync } = require('node:fs');

function gh(args, input) {
  return JSON.parse(execFileSync('gh', ['api', ...args], {
    input, encoding: 'utf8', maxBuffer: 4 * 1024 * 1024,
  }));
}

function graphql(query, variables) {
  const reply = gh(['graphql', '--input', '-'], JSON.stringify({ query, variables }));
  if (reply.errors || !reply.data) throw new Error('GraphQL did not confirm the request');
  return reply.data;
}

function lastWeek(now) {
  const monday = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate()));
  monday.setUTCDate(monday.getUTCDate() - (monday.getUTCDay() + 6) % 7);
  const date = days => new Date(monday.getTime() + days * 86400000).toISOString().slice(0, 10);
  return { first: date(-7), last: date(-1) };
}

function report(repo, week, api) {
  const window = week.first + '..' + week.last;
  function count(query) {
    const data = api(['search/issues', '--method', 'GET', '-f', 'q=repo:' + repo + ' ' + query, '-f', 'per_page=1']);
    if (data.incomplete_results !== false || !Number.isSafeInteger(data.total_count))
      throw new Error('Incomplete GitHub Search result');
    return data.total_count;
  }
  const issues = count('is:issue created:' + window);
  const pulls = count('is:pr merged:' + window);
  const runs = api(['repos/' + repo + '/actions/workflows/orbita.yml/runs', '--method', 'GET',
    '-f', 'created=' + window, '-f', 'per_page=1']);
  if (!Number.isSafeInteger(runs.total_count)) throw new Error('Missing CI run count');
  return [
    '### orbita 仓库周报 · ' + week.first + ' 至 ' + week.last + ' UTC',
    '', '- 新建 Issue：' + issues, '- 合并 PR：' + pulls, '- 创建的 orbita CI 运行：' + runs.total_count,
    '', '[合并记录](https://github.com/' + repo + '/pulls?q=' + encodeURIComponent('is:pr merged:' + window) + ')',
    '', '<!-- orbita:weekly:' + repo + ':' + week.first + ' -->',
  ].join('\n');
}

function publish(repo, number, body, query) {
  if (!Number.isSafeInteger(number) || number < 1) throw new Error('Expected a Discussion number');
  const marker = body.split('\n').at(-1);
  if (!marker.startsWith('<!-- orbita:weekly:' + repo + ':')) throw new Error('Invalid weekly report');
  const [owner, name] = repo.split('/');
  let cursor = null;
  let discussion;
  do {
    const data = query('query($owner:String!,$name:String!,$number:Int!,$cursor:String){repository(owner:$owner,name:$name){discussion(number:$number){id comments(first:100,after:$cursor){nodes{id body viewerDidAuthor} pageInfo{hasNextPage endCursor}}}}}', { owner, name, number, cursor });
    discussion = data.repository.discussion;
    if (!discussion) throw new Error('Discussion unavailable');
    const match = discussion.comments.nodes.find(c => c.viewerDidAuthor && c.body.split('\n').at(-1) === marker);
    if (match) {
      if (match.body === body) return match.id;
      const { updateDiscussionComment } = query('mutation($id:ID!,$body:String!){updateDiscussionComment(input:{commentId:$id,body:$body}){comment{id body viewerDidAuthor}}}', { id: match.id, body });
      const result = updateDiscussionComment.comment;
      if (result.id !== match.id || !result.viewerDidAuthor || result.body !== body) throw new Error('Unexpected updated comment');
      return result.id;
    }
    const page = discussion.comments.pageInfo;
    if (!page.hasNextPage) break;
    if (!page.endCursor || page.endCursor === cursor) throw new Error('Invalid comments cursor');
    cursor = page.endCursor;
  } while (true);
  const { addDiscussionComment } = query('mutation($id:ID!,$body:String!){addDiscussionComment(input:{discussionId:$id,body:$body}){comment{id body viewerDidAuthor discussion{id}}}}', { id: discussion.id, body });
  const result = addDiscussionComment.comment;
  if (!result.id || !result.viewerDidAuthor || result.discussion.id !== discussion.id || result.body !== body)
    throw new Error('Unexpected new comment');
  return result.id;
}

if (require.main === module) {
  const env = process.env;
  if (process.argv[2] === 'report') {
    const run = gh(['repos/' + env.GITHUB_REPOSITORY + '/actions/runs/' + env.GITHUB_RUN_ID]);
    const body = report(env.GITHUB_REPOSITORY, lastWeek(new Date(run.created_at)), gh);
    appendFileSync(env.GITHUB_STEP_SUMMARY, body + '\n');
    appendFileSync(env.GITHUB_OUTPUT, 'body<<ORBITA_END\n' + body + '\nORBITA_END\n');
  } else if (process.argv[2] === 'publish') {
    console.log('Discussion comment', publish(env.GITHUB_REPOSITORY, Number(env.ORBITA_REPORT_DISCUSSION), env.REPORT_BODY, graphql));
  } else {
    throw new Error('Expected report or publish');
  }
}
module.exports = { lastWeek, report, publish };
