/**
 * Check the examples the reader sees rather than maintaining a second copy.
 * No packages, network, shell, Python runtime or installed bridge profile.
 * Pass a trusted, locally built executable or --static.
 */
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const arg = process.argv[2];
assert(process.argv.length === 3 && arg, 'Usage: node docs/check-examples.cjs --static | PATH_TO_BUILT_BRIDGE');
const root = path.dirname(__dirname);
const read = file => fs.readFileSync(file, 'utf8').replace(/\r\n/g, '\n');

function examples(file) {
  const page = path.join(__dirname, file);
  const markdown = read(page);
  for (const [, href] of markdown.matchAll(/\]\(([^)]+)\)/g)) {
    if (/^https?:\/\//.test(href)) continue;
    const [target, fragment] = href.split('#');
    const local = target ? path.resolve(path.dirname(page), target) : page;
    assert(local.startsWith(root + path.sep) && fs.existsSync(local), file + ': invalid link ' + href);
    if (!fragment) continue;
    const source = read(local);
    if (/^L\d+$/.test(fragment)) {
      assert(source.split('\n')[Number(fragment.slice(1)) - 1]?.trim(), 'Missing source line: ' + href);
    } else {
      assert(source.includes('id="' + fragment + '"'), 'Missing anchor: ' + href);
    }
  }
  return [...markdown.matchAll(/^\x60{3}json\n([\s\S]*?)\n\x60{3}$/gm)].map(([, block]) => JSON.parse(block));
}

examples('../README.md');
examples('../CHANGELOG.md');
examples('edit-lab.md');
examples('windows-validation.md');
examples('work-sessions.md');
const readme = read(path.join(root, 'README.md'));
const inlineNames = new Set([...readme.matchAll(/\x60([a-z][a-z0-9_]+)\x60/g)].map(([, name]) => name));
const [client, trace, ...reads] = examples('first-review.md');
const prompts = [trace, ...examples('ai-workflows.md')];
const history = examples('checkpoints.md');
const clientArgs = client.mcpServers.openNotionBridge.args;
assert.deepEqual(clientArgs.slice(0, 2), ['--stdio', '--config']);
assert.equal(clientArgs.length, 3);
assert(path.win32.isAbsolute(clientArgs[2]));
assert.equal(path.win32.basename(clientArgs[2]), 'bridge-rust.json');
assert.equal(client.mcpServers.openNotionBridge.type, 'stdio');
assert(path.win32.isAbsolute(client.mcpServers.openNotionBridge.command));
assert.deepEqual(reads.map(t => t.name), [
  'get_status', 'list_directory', 'get_outline', 'find_references', 'read_file', 'read_file',
  'search_code', 'search_code', 'read_document', 'read_document'
]);
assert.deepEqual(client.mcpServers.openNotionBridge.tools, [...new Set(reads.map(t => t.name))]);
assert.deepEqual(prompts.map(p => p.name), [
  'trace_symbol', 'project_brief', 'review_changes', 'review_document', 'resume_checkpoint'
]);
assert.deepEqual(history.map(t => t.name), [
  'resume_work', 'resume_work', 'save_checkpoint', 'record_check', 'record_check'
]);
for (const p of prompts) {
  assert(inlineNames.has(p.name), 'README omits: ' + p.name);
  assert(Object.values(p.arguments).every(a => typeof a === 'string'));
}
const files = ['board.py', 'tasks.py', 'test_board.py'];
for (const file of files) assert(fs.statSync(path.join(__dirname, 'demo', file)).isFile());
console.log('PASS: local links, example JSON, prompt and tool names.');
if (arg === '--static') process.exit(0);

// Only the allowlisted read calls run. Checkpoint examples are schema-checked, never sent.
const executable = fs.realpathSync(arg);
assert(fs.statSync(executable).isFile(), 'Expected a binary, not a directory');
const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-docs-'));
try {
  const workspace = path.join(temp, 'demo');
  const config = path.join(temp, 'test-profile.json');
  fs.mkdirSync(workspace);
  for (const f of files) fs.copyFileSync(path.join(__dirname, 'demo', f), path.join(workspace, f));
  fs.writeFileSync(config, JSON.stringify({
    mode: 'safe', workspaces: { demo: workspace }, readonly_workspaces: ['demo'],
    default_workspace: 'demo', tunnel_mode: 'none', allow_shell: false,
    kompas_live: false, recipes: {}
  }));
  const requests = [];
  const add = (method, params) => requests.push({ jsonrpc: '2.0', id: requests.length + 1, method, params });
  add('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'docs-check', version: '1' } });
  requests.push({ jsonrpc: '2.0', method: 'notifications/initialized' });
  add('tools/list', {});
  add('prompts/list', {});
  const actualExamples = prompts.map(p => {
    // Replace sample names with our single temporary alias. Never use a user's project.
    const args = Object.entries(p.arguments).map(([k, v]) => [k, v.replace(/^@app(?=\/|$)/, '@demo')]);
    return { name: p.name, arguments: Object.fromEntries(args) };
  });
  for (const example of actualExamples) add('prompts/get', example);
  for (const r of reads) add('tools/call', { name: r.name, arguments: r.arguments });
  const result = spawnSync(executable, ['--stdio', '--config', config], {
    cwd: temp, shell: false, timeout: 15000, windowsHide: true, encoding: 'utf8',
    input: requests.map(r => JSON.stringify(r)).join('\n') + '\n'
  });
  if (result.error) throw result.error;
  assert.equal(result.status, 0, 'Bridge failed to complete stdio fixture: ' + result.stderr.slice(0, 300));
  const responses = result.stdout.trim().split(/\r?\n/).map(line => JSON.parse(line));
  const wanted = requests.filter(r => r.id !== undefined);
  assert.deepEqual(responses.map(r => r.id), wanted.map(r => r.id));
  const [init, catalog, advertised, ...rest] = responses.map((res, i) => {
    assert(!res.error, wanted[i].method + ': ' + JSON.stringify(res.error));
    assert(!res.result.isError, wanted[i].method + ': ' + JSON.stringify(res.result.content));
    return res.result;
  });
  assert(init.capabilities.prompts, 'Expected a build with MCP prompts');
  const schema = new Map(catalog.tools.map(tool => [tool.name, tool.inputSchema]));
  for (const name of schema.keys()) assert(inlineNames.has(name), 'README omits: ' + name);
  for (const r of [...reads, ...history]) {
    const s = schema.get(r.name);
    assert(s, 'Missing tool: ' + r.name);
    for (const key of s.required || []) assert(Object.hasOwn(r.arguments, key), r.name + ': missing ' + key);
    for (const [key, value] of Object.entries(r.arguments)) {
      const type = Array.isArray(value) ? 'array' : Number.isInteger(value) ? 'integer' : typeof value;
      const rule = s.properties[key];
      assert.equal(rule?.type, type, r.name + ': ' + key);
      if (rule.enum) assert(rule.enum.includes(value), r.name + ': ' + key);
      if (rule.minimum !== undefined) assert(value >= rule.minimum, r.name + ': ' + key);
      if (rule.maximum !== undefined) assert(value <= rule.maximum, r.name + ': ' + key);
      if (rule.items?.type) assert(value.every(v => typeof v === rule.items.type), r.name + ': ' + key);
    }
  }
  for (const p of actualExamples) {
    assert(advertised.prompts.some(x => x.name === p.name), 'Missing prompt: ' + p.name);
    const preview = rest.shift().messages;
    assert.equal(preview.length, 1);
    assert.equal(preview[0].role, 'user');
    // Verify that the exact examples in the guide survive rendering, including Russian text.
    const data = JSON.parse(preview[0].content.text.trimEnd().split('\n').at(-1));
    const initial = data.initial_requests;
    const a = p.arguments;
    assert.equal(data.focus, a.focus);
    if (p.name === 'trace_symbol') {
      for (const key of Object.keys(a)) assert.equal(initial.find_references[key], a[key]);
    } else if (p.name === 'project_brief') {
      assert.equal(initial.list_directory.path, a.path);
    } else if (p.name === 'review_changes') {
      assert.equal(initial.git_diff.path, a.path);
      assert.equal(initial.git_diff.staged, a.scope === 'staged');
    } else if (p.name === 'review_document') {
      assert.equal(initial.read_document.path, a.path);
      assert.equal(initial.read_document.pages, a.pages);
    } else if (p.name === 'resume_checkpoint') {
      assert.equal(initial.resume_work.project, a.project);
      assert.equal(initial.resume_work.query, a.query);
      assert.equal(initial.resume_work.compact, true);
    }
  }
  const [status, listing, outline, refs, board, tests, page1, page2, part1, part2] =
    rest.map(r => JSON.parse(r.content[0].text));
  assert.equal(status.mode, 'safe');
  assert.deepEqual(status.read_only, ['demo']);
  assert.deepEqual(listing.items.map(file => file.path).sort(), files.map(file => '@demo/' + file));
  assert(outline.some(s => s.name === 'pending_labels' && s.line === 4));
  assert.equal(refs.partial_scan, false);
  assert.equal(refs.results_truncated, false);
  assert.deepEqual(refs.matches.map(m => [m.kind, m.path, m.line]), [
    ['import', '@demo/board.py', 3], ['call', '@demo/board.py', 8]
  ]);
  assert.match(board.text, /3: from tasks import pending_labels as visible/);
  assert.match(board.text, /8: .*visible\(cards, limit\)/);
  assert.match(tests.text, /14: .*test_zero_limit_shows_empty_view/);
  assert.match(tests.text, /15: .*No open tasks/);
  assert.equal(page1.next_offset, 1);
  assert.deepEqual(reads[7].arguments, { ...reads[6].arguments, offset: page1.next_offset });
  assert.deepEqual(page1.partial_reasons, ['max_results']);
  assert.equal(page2.next_offset, null);
  assert.equal(page2.partial, false);
  assert.deepEqual([...page1.items, ...page2.items].map(m => [m.path, m.line, m.column, m.context]), [
    ['@demo/board.py', 3, 19, []], ['@demo/tasks.py', 4, 5, []]
  ]);
  assert.equal(part1.version, part2.version);
  assert.equal(part1.returned_chars, 64);
  assert.equal(part1.next_offset_chars, part1.returned_chars);
  assert.equal(part1.truncated, true);
  assert.equal(part2.offset_chars, part1.next_offset_chars);
  assert.equal(part2.truncated, false);
  assert.equal(part2.next_offset_chars, null);
  assert.equal(part1.returned_chars + part2.returned_chars, part1.total_chars);
  assert.equal(part1.text + part2.text, fs.readFileSync(path.join(workspace, 'board.py'), 'utf8'));
  for (const f of files) {
    const original = fs.readFileSync(path.join(__dirname, 'demo', f));
    assert(fs.readFileSync(path.join(workspace, f)).equals(original), 'Changed fixture: ' + f);
  }
  console.log('PASS: five prompt previews, documented signatures and read-only stdio walkthrough.');
} finally {
  fs.rmSync(temp, { recursive: true, force: true });
}

