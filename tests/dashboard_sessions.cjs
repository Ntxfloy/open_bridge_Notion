// Real browser test of a local bridge built from this checkout.
// BRIDGE_TEST_BIN=./target/debug/OpenNotionBridge-Rust node --test tests/dashboard_sessions.cjs
// Requires Playwright + Chromium. No tunnel, user profile, or external service.
'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs/promises');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');

const bin = process.env.BRIDGE_TEST_BIN && path.resolve(process.env.BRIDGE_TEST_BIN);
const demoFiles = ['board.py', 'tasks.py', 'test_board.py'];
const sessionPath = '/api/sessions';
const updatePath = '/api/sessions/update';
const evidencePath = '/api/sessions/evidence';
const browserReads = new Set([
  '/', '/favicon.ico', '/api/status', '/api/prompts', '/api/tools', '/api/processes',
  '/api/changes', '/api/activity', sessionPath,
]);
const boardTask = {
  project: '@demo', title: 'Нулевой лимит', agent: 'Астра', role: 'Аналитик',
  goal: 'Найти вызов pending_labels через псевдоним и тест на limit=0. Ничего не менять.',
};
const manualTask = {
  project: '@manual', title: 'Нумерация памятки', agent: 'Астра', role: 'Редактор',
  goal: 'Сверить номера разделов и отметить, есть ли исходник для проверки.',
};
const demoNote = 'board.py:3 импортирует pending_labels как visible, board.py:8 вызывает его. Тест найден, но не запускался.';
const manualNote = 'Исходник не передан, нумерация не проверена.';

async function reservePorts() {
  const sockets = [net.createServer(), net.createServer()];
  try {
    await Promise.all(sockets.map(socket => once(socket.listen(0, '127.0.0.1'), 'listening')));
    return sockets.map(socket => socket.address().port);
  } finally {
    await Promise.all(sockets.map(socket => new Promise(resolve => socket.close(resolve))));
  }
}

async function stop(child) {
  if (child?.pid && child.exitCode === null && child.signalCode === null) {
    const done = once(child, 'close');
    child.kill();
    await done;
  }
}

async function startBridge(ws, origin) {
  const child = spawn(bin, ['--serve', '--config', ws.cfg], {
    cwd: ws.root, env: ws.env, stdio: ['ignore', 'ignore', 'pipe'], windowsHide: true,
  });
  let log = '';
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('Fixture did not become ready')), 10000);
      child.once('error', error => { clearTimeout(timer); reject(error); });
      child.once('close', code => {
        clearTimeout(timer);
        reject(new Error('Fixture exited early (' + code + '): ' + log.trim()));
      });
      child.stderr.on('data', chunk => {
        log = (log + chunk).slice(-4096);
        if (log.includes('Dashboard: ' + origin + '/')) { clearTimeout(timer); resolve(); }
      });
    });
    return child;
  } catch (error) {
    await stop(child);
    throw error;
  }
}

async function launch(ws) {
  for (let attempt = 1; ; attempt++) {
    const [mcp, dashboard] = await reservePorts();
    const origin = 'http://127.0.0.1:' + dashboard;
    const config = JSON.stringify({ ...ws.raw, mcp_port: mcp, dashboard_port: dashboard });
    await fs.writeFile(ws.cfg, config, 'utf8');
    try {
      return { child: await startBridge(ws, origin), config, origin };
    } catch (error) {
      // The OS can give a reserved port to another test before bind.
      if (attempt >= 3 || !/(MCP|dashboard) port [0-9]+ unavailable:/.test(error.message)) throw error;
    }
  }
}

async function setup(root) {
  const env = { ...process.env, LOCALAPPDATA: path.join(root, 'outside-profile-guard') };
  const demo = path.join(root, 'demo'), manual = path.join(root, 'manual');
  const profile = path.join(root, 'profile');
  await Promise.all([demo, manual, profile].map(dir => fs.mkdir(dir)));
  const originals = new Map();
  for (const file of demoFiles) {
    const data = await fs.readFile(path.join(__dirname, '../docs/demo', file));
    originals.set(file, data);
    await fs.writeFile(path.join(demo, file), data);
  }
  const cfg = path.join(profile, 'bridge-rust.json');
  const raw = {
    workspaces: { demo, manual }, default_workspace: 'demo', readonly_workspaces: ['demo', 'manual'],
    mode: 'safe', token: randomBytes(32).toString('hex'), tunnel_mode: 'none', public_url: '',
    open_dashboard_on_start: false, allow_shell: false, allow_screen_capture: false, kompas_live: false,
  };
  return { root, demo, manual, cfg, env, raw, originals };
}

function publicMcp(ws) {
  const methods = [
    ['initialize', {
      protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'sessions-qa', version: '1' },
    }],
    ['tools/list', {}], ['prompts/list', {}], ['tools/call', { name: 'get_status', arguments: {} }],
  ];
  const rpc = methods.map(([method, params], i) => ({ jsonrpc: '2.0', id: i + 1, method, params }));
  rpc.splice(1, 0, { jsonrpc: '2.0', method: 'notifications/initialized' });
  const reply = execFileSync(bin, ['--config', ws.cfg, '--stdio'], {
    cwd: ws.root, env: ws.env, encoding: 'utf8', windowsHide: true, timeout: 10000,
    input: rpc.map(value => JSON.stringify(value)).join('\n') + '\n',
  }).trim().split(/\r?\n/).map(line => JSON.parse(line));
  assert.deepEqual(reply.map(value => value.id), [1, 2, 3, 4]);
  assert(reply.every(value => value.result && !value.error && !value.result.isError));
  return {
    tools: reply[1].result.tools, prompts: reply[2].result.prompts,
    capabilities: reply[0].result.capabilities, status: JSON.parse(reply[3].result.content[0].text),
  };
}

async function pageAt(browser, origin) {
  const context = await browser.newContext({ serviceWorkers: 'block', viewport: { width: 1280, height: 840 } });
  await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
  const page = await context.newPage(), denied = [], posts = [];
  page.setDefaultTimeout(7500);
  page.on('pageerror', error => denied.push(error.message));
  await page.route('**/*', route => {
    const req = route.request(), url = new URL(req.url());
    const read = req.method() === 'GET' && browserReads.has(url.pathname);
    const write = req.method() === 'POST' && !url.search &&
      (url.pathname === sessionPath || url.pathname === updatePath || url.pathname === evidencePath);
    if (url.origin !== origin || (!read && !write)) {
      denied.push(req.method() + ' ' + url.origin + url.pathname);
      return route.abort();
    }
    if (write) posts.push(req.postDataJSON());
    return route.continue();
  });
  await page.goto(origin + '/');
  await page.waitForFunction(() => document.querySelector('#srvText').textContent === 'Сервер онлайн');
  return { page, context, denied, posts };
}

function replyAt(page, method, pathname, id) {
  return page.waitForResponse(response => {
    const url = new URL(response.url());
    return url.pathname === pathname && response.request().method() === method &&
      (id === undefined || url.searchParams.get('id') === id);
  });
}

async function selectProject(page, project) {
  await page.getByRole('tab', { name: /Сессии/ }).click();
  await page.getByLabel('Проект', { exact: true }).selectOption(project);
}

function button(page, name) {
  return page.getByRole('button', { name, exact: true });
}

function noteIn(page, note) {
  return page.locator('#sessionEvents').getByText(note, { exact: true });
}

async function copy(page, buttonName, expected) {
  await button(page, buttonName).click();
  await page.waitForFunction(async value => await navigator.clipboard.readText() === value, expected);
}

async function create(page, task) {
  await selectProject(page, task.project);
  await button(page, 'Новая сессия').click();
  const form = page.locator('#sessionCreateForm');
  for (const key of ['title', 'agent', 'role', 'goal']) {
    await form.locator('[name="' + key + '"]').fill(task[key]);
  }
  const response = replyAt(page, 'POST', sessionPath);
  await button(page, 'Создать').click();
  assert.equal((await response).status(), 201);
  await page.getByRole('heading', { name: task.title, exact: true }).waitFor();
  assert.equal(await page.locator('#sessionDetailProject').textContent(), task.project);
  const identity = await page.locator('#sessionIdentity').innerText();
  assert(identity.includes(task.agent) && identity.includes(task.role));
  const id = (await page.locator('#sessionId').textContent()).trim();
  assert.match(id, /^[a-f0-9]{32}$/);
  await copy(page, 'Копировать ID', id);
  return id;
}

async function open(page, id, status) {
  const box = page.locator('#sessionIdBox');
  if (!await box.evaluate(el => el.open)) await box.locator('summary').click();
  await page.locator('#sessionExactId').fill(id);
  const response = replyAt(page, 'GET', sessionPath, id);
  await button(page, 'Открыть по ID').click();
  assert.equal((await response).status(), status);
}

async function mark(page, note) {
  await page.locator('#sessionNote').fill(note);
  const response = replyAt(page, 'POST', updatePath);
  await button(page, 'Сохранить отметку').click();
  assert.equal((await response).status(), 200);
  await noteIn(page, note).waitFor();
}

async function unchanged(ws, fixture) {
  for (const [file, data] of ws.originals) {
    assert((await fs.readFile(path.join(ws.demo, file))).equals(data), 'Modified fixture: ' + file);
  }
  assert.deepEqual((await fs.readdir(ws.demo)).sort(), demoFiles);
  assert.deepEqual(await fs.readdir(ws.manual), []);
  assert.equal(await fs.readFile(ws.cfg, 'utf8') === fixture.config, true, 'Profile changed outside fixture bootstrap');
  await assert.rejects(fs.stat(ws.env.LOCALAPPDATA), { code: 'ENOENT' });
}

test('manual sessions are owner-local, project scoped and resumable without touching files or MCP', {
  timeout: 60000,
  skip: !bin && 'Set BRIDGE_TEST_BIN to a freshly built binary for the loopback integration test',
}, async t => {
  const { chromium } = require('playwright');
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'bridge-сессии-'));
  let fixture, browser;
  t.after(async () => {
    try { if (browser) await browser.close(); }
    finally {
      try { await stop(fixture?.child); }
      finally { await fs.rm(root, { recursive: true, force: true, maxRetries: 3 }); }
    }
  });
  const ws = await setup(root);
  fixture = await launch(ws);
  const before = publicMcp(ws);
  assert.equal(before.status.mode, 'safe');
  assert.deepEqual(before.status.read_only, ['demo', 'manual']);

  const url = new URL(sessionPath, fixture.origin);
  url.searchParams.set('project', '@demo');
  // Ordinary headerless GET. An unpooled socket keeps this check on loopback,
  // even when a developer's environment configures a global HTTP proxy.
  const unownedStatus = await new Promise((resolve, reject) => {
    const req = http.get(url, { agent: false, signal: AbortSignal.timeout(6000) }, response => {
      response.resume();
      response.once('end', () => resolve(response.statusCode));
      response.once('error', reject);
    });
    req.once('error', reject);
  });
  assert.equal(unownedStatus, 403);

  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  const { page, context, denied, posts } = await pageAt(browser, fixture.origin);
  const a = await create(page, boardTask);
  const peer = await pageAt(browser, fixture.origin);
  await selectProject(peer.page, '@demo');
  await open(peer.page, a, 200);
  await peer.page.locator('#sessionDetail').waitFor();
  await page.locator('#sessionCountInputs summary').click();
  await page.locator('#sessionCountInputs [name="files_reviewed"]').fill('2');
  await page.locator('#sessionCountInputs [name="checks_run"]').fill('0');
  await mark(page, demoNote);
  await page.locator('#sessionCounts').getByText('Файлов просмотрено: 2', { exact: true }).waitFor();
  await page.locator('#sessionCounts').getByText('Проверок проведено: 0', { exact: true }).waitFor();

  const draft = 'Черновик второго окна, нельзя записать поверх новой отметки.';
  await peer.page.locator('#sessionNote').fill(draft);
  let response = replyAt(peer.page, 'POST', updatePath);
  await button(peer.page, 'Сохранить отметку').click();
  assert.equal((await response).status(), 409);
  await peer.page.locator('#sessionDetailWarning').getByText(/Сессия изменилась/).waitFor();
  assert(await button(peer.page, 'Сохранить отметку').isDisabled());
  response = replyAt(peer.page, 'GET', sessionPath, a);
  await button(peer.page, 'Обновить').click();
  assert.equal((await response).status(), 200);
  await noteIn(peer.page, demoNote).waitFor();
  assert.equal(await peer.page.locator('#sessionNote').inputValue(), draft);
  assert.equal(await noteIn(peer.page, draft).count(), 0);
  assert.deepEqual(peer.denied, []);
  await peer.context.close();

  const b = await create(page, manualTask);
  assert.notEqual(a, b);
  await mark(page, manualNote);
  await open(page, a, 404);
  assert.equal(await page.locator('#sessionList').getByText(boardTask.title, { exact: true }).count(), 0);
  await page.getByText('Такой сессии нет в выбранном проекте.', { exact: true }).waitFor();

  await selectProject(page, '@demo');
  await open(page, a, 200);
  await noteIn(page, demoNote).waitFor();
  await page.getByText('Сводка для передачи', { exact: true }).click();
  const brief = await page.locator('#sessionBrief').inputValue();
  assert(brief.includes(a) && brief.includes(boardTask.goal) && brief.includes(demoNote));
  assert(!brief.includes(b) && !brief.includes(manualNote) && !brief.includes(root) && !brief.includes(ws.raw.token));
  const beforeCopy = posts.length;
  await copy(page, 'Скопировать сводку', brief);
  assert.equal(posts.length, beforeCopy, 'Copy must not post anything');

  response = replyAt(page, 'POST', updatePath);
  await button(page, 'Завершить').click();
  assert.equal((await response).status(), 200);
  await page.locator('#sessionState').getByText('Завершена', { exact: true }).waitFor();
  const beforeArchive = posts.length;
  await button(page, 'Архивировать').click();
  assert.equal(posts.length, beforeArchive);
  response = replyAt(page, 'POST', updatePath);
  await button(page, 'Подтвердите архив').click();
  assert.equal((await response).status(), 200);
  await page.locator('#sessionState').getByText('В архиве', { exact: true }).waitFor();
  assert.deepEqual(posts.map(body => body.kind || 'create'), [
    'create', 'milestone', 'create', 'milestone', 'complete', 'archive',
  ]);
  assert.deepEqual(denied, []);
  assert.deepEqual(publicMcp(ws), before);
  await unchanged(ws, fixture);

  await context.close();
  await stop(fixture.child);
  fixture = await launch(ws);
  const resumed = await pageAt(browser, fixture.origin);
  await selectProject(resumed.page, '@demo');
  await open(resumed.page, a, 200);
  await resumed.page.locator('#sessionState').getByText('В архиве', { exact: true }).waitFor();
  await noteIn(resumed.page, demoNote).waitFor();
  assert.deepEqual(resumed.posts, []);
  assert.deepEqual(resumed.denied, []);
  await unchanged(ws, fixture);
});

// Independent C5 acceptance: regular two-project fixtures through owner HTTP
// and actual local MCP stdio. No installed profile, subprocess tools or network.
test('opt-in local stdio records only scoped read outcomes across two projects', {
  timeout: 60000,
  skip: !bin && 'Set BRIDGE_TEST_BIN to a freshly built C5 binary',
}, async t => {
  const { chromium } = require('playwright');
  const { spawnSync } = require('node:child_process');
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'bridge-bound-stdio-'));
  let fixture, browser;
  t.after(async () => {
    try { if (browser) await browser.close(); }
    finally {
      try { await stop(fixture?.child); }
      finally { await fs.rm(root, { recursive: true, force: true, maxRetries: 3 }); }
    }
  });
  const ws = await setup(root);
  const nestedRoot = path.join(ws.demo, 'read-set', 'separate-root');
  await fs.mkdir(nestedRoot, { recursive: true });
  const nestedMarker = 'SYNTHETIC NESTED SCOPE MARKER';
  await fs.writeFile(path.join(nestedRoot, 'fixture.txt'), nestedMarker);
  ws.raw.workspaces.nested = nestedRoot;
  fixture = await launch(ws);
  const otherProfile = path.join(path.dirname(ws.cfg), 'other-profile.json');
  await fs.writeFile(otherProfile, fixture.config);
  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  const { page, denied } = await pageAt(browser, fixture.origin);
  const api = (url, body) => page.evaluate(({ url, body }) => window.api(
    url, body ? { method: 'POST', body } : {}
  ), { url, body });
  const entries = Object.entries(ws.raw.workspaces).slice(0, 2).map(([name, location], i) => ({
    project: '@' + name + '/read-set', dir: path.join(location, 'read-set'),
    file: '@' + name + '/read-set/fixture.txt', marker: 'SYNTHETIC READ MARKER ' + i,
  }));
  assert.equal(entries.length, 2);
  const rpc = (method, params) => ({ method, params });
  const call = (name, args) => rpc('tools/call', { name, arguments: args });
  const list = rpc('tools/list', {});
  function invoke(scope, methods, override = {}) {
    const messages = methods.map((m, i) => ({ ...m, id: i + 1, jsonrpc: '2.0' }));
    const flags = scope ? ['--work-session', scope.row.id, '--work-project', override.project || scope.project] : [];
    const refused = Boolean(override.project || override.profile);
    const result = spawnSync(bin, ['--stdio', '--config', override.profile || ws.cfg, ...flags], {
      // A refused attachment exits before reading stdin. Don't race it by
      // writing to its pipe; still assert the process actually refused startup.
      ...(refused ? { stdio: ['ignore', 'pipe', 'pipe'] }
        : { input: messages.map(m => JSON.stringify(m)).join('\n') + '\n' }),
      cwd: path.dirname(ws.cfg), env: ws.env, encoding: 'utf8', windowsHide: true, timeout: 10000,
    });
    if (result.error) throw result.error;
    if (refused) {
      assert.ok(result.status > 0);
      assert.equal(result.stdout.trim(), '');
      assert.match(result.stderr, /work.session|profile/i);
      return;
    }
    assert.equal(result.status, 0, result.stderr);
    const replies = result.stdout.trim().split(/\r?\n/).map(line => JSON.parse(line));
    assert.deepEqual(replies.map(r => r.id), messages.map(m => m.id));
    return replies.map(r => r.result);
  }
  const detail = row => api(sessionPath + '?' + new URLSearchParams({ project: row.project, id: row.row.id }));
  const staged = [];
  try {
    for (const [i, row] of entries.entries()) {
      await fs.mkdir(row.dir, { recursive: true });
      staged.push(row.dir);
      await fs.writeFile(path.join(row.dir, 'fixture.txt'), row.marker);
      const made = await api(sessionPath, { project: row.project, title: 'Одинаковая проверка',
        agent: 'Астра', role: 'Рецензент', goal: 'Проверить синтетический текст.' });
      row.row = await api(updatePath, { project: row.project, id: made.id,
        expected_revision: made.revision, kind: 'milestone', note: 'Ручная контрольная отметка.',
        reported_counts: { checks_run: 10 + i } });
      assert.equal(row.row.observed_reads, null);
    }
    const [a, b] = entries;
    const unbound = invoke(null, [list])[0];
    assert.ok(unbound.tools.some(t => t.name === 'write_file'));
    invoke(a, [list], { project: b.project });
    invoke(a, [list], { profile: otherProfile });
    const missingProfile = path.join(path.dirname(ws.cfg), 'missing-profile.json');
    invoke(a, [list], { profile: missingProfile });
    await assert.rejects(fs.stat(missingProfile), { code: 'ENOENT' });
    const noProfile = spawnSync(bin, [
      '--stdio', '--work-session', a.row.id, '--work-project', a.project,
    ], { env: ws.env, cwd: ws.root, encoding: 'utf8', windowsHide: true, timeout: 10000 });
    if (noProfile.error) throw noProfile.error;
    assert.ok(noProfile.status > 0);
    assert.equal(noProfile.stdout.trim(), '');
    await assert.rejects(fs.stat(ws.env.LOCALAPPDATA), { code: 'ENOENT' });
    const mixed = (first, second) => call('read_multiple_files', { paths: [first.file, second.file] });
    const read = row => call('read_file', { path: row.file });
    const viaParentAlias = call('read_file', { path: a.project + '/separate-root/fixture.txt' });
    const [restricted, deniedA, nestedDenied, goodA, missedA] = invoke(a, [list, mixed(a,b), viaParentAlias,
      read(a), call('read_file', { path: a.project + '/not-present.txt' })]);
    const [goodB, deniedB, mixedB] = invoke(b, [read(b), read(a), mixed(a,b)]);
    assert.ok(restricted.tools.some(t => t.name === 'read_file'));
    assert.ok(!restricted.tools.some(t => t.name === 'write_file'));
    for (const [reply, row] of [[goodA,a],[goodB,b]]) {
      assert.equal(reply.isError, false);
      assert.equal(JSON.parse(reply.content[0].text).text, row.marker);
    }
    for (const reply of [deniedA,nestedDenied,deniedB,mixedB,missedA]) {
      assert.equal(reply.isError, true);
      assert.ok(entries.every(row => !JSON.stringify(reply).includes(row.marker)));
    }
    const after = await Promise.all(entries.map(detail));
    for (const [i,row] of after.entries()) {
      assert.equal(row.revision, entries[i].row.revision);
      assert.deepEqual(row.events, entries[i].row.events);
      assert.equal(row.reported_counts.checks_run, 10+i);
      assert.equal(row.observed_unavailable, false);
      const observed = row.observed_reads;
      assert.deepEqual([observed.source,observed.started,observed.succeeded,observed.failed,observed.unsettled],
        ['bound_stdio', i ? 1 : 2, 1, i ? 0 : 1, 0]);
      assert.ok(Number.isSafeInteger(observed.tool_elapsed_ms) && observed.tool_elapsed_ms >= 0);
      assert.deepEqual(observed.tools.map(tool => tool.tool), ['read_file']);
      assert.equal(observed.tools[0].tool_elapsed_ms, observed.tool_elapsed_ms);
      for (const other of entries) {
        assert.ok(!JSON.stringify(observed).includes(other.marker));
        assert.ok(!JSON.stringify(observed).includes(other.file));
      }
    }
    invoke(b, [list]); invoke(a, [list]);
    const [catalog, unchangedRead, ordinaryNestedRead] = invoke(null, [list,read(b),viaParentAlias]);
    assert.equal(ordinaryNestedRead.isError, false);
    assert.equal(JSON.parse(ordinaryNestedRead.content[0].text).text, nestedMarker);
    assert.deepEqual(catalog, unbound);
    assert.equal(unchangedRead.isError, false);
    assert.equal(JSON.parse(unchangedRead.content[0].text).text, b.marker);
    assert.deepEqual(await Promise.all(entries.map(detail)), after);
    assert.deepEqual(denied, []);
  } finally {
    for (const p of staged) await fs.rm(p, { recursive: true, force: true });
  }
});

// An owner link records an explicitly selected file fingerprint, never who
// edited the file. The two fixture profiles/workspaces intentionally reuse names.
test('owner-linked evidence checks only its file and survives an isolated restart', {
  timeout: 60000,
  skip: !bin && 'Set BRIDGE_TEST_BIN to a freshly built native binary',
}, async t => {
  const { chromium } = require('playwright');
  const { createHash } = require('node:crypto');
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'bridge-доказательства-'));
  let fixture, browser;
  t.after(async () => {
    try { if (browser) await browser.close(); }
    finally {
      try { await stop(fixture?.child); }
      finally { await fs.rm(root, { recursive: true, force: true, maxRetries: 3 }); }
    }
  });
  const ws = await setup(root);
  const target = 'sample-evidence.txt';
  const alphaFile = path.join(ws.demo, target), betaFile = path.join(ws.manual, target);
  const beforeText = 'SYNTHETIC-EVIDENCE-A\n', changedText = 'SYNTHETIC-EVIDENCE-B\n';
  const independentText = 'SYNTHETIC-EVIDENCE-C\n';
  const fixedMtime = new Date('2024-01-02T03:04:05Z'), oldAtime = new Date('2000-01-02T03:04:05Z');
  await fs.writeFile(alphaFile, beforeText);
  await fs.writeFile(betaFile, independentText);
  await fs.utimes(alphaFile, oldAtime, fixedMtime);
  fixture = await launch(ws);
  const publicSchema = publicMcp(ws);
  browser = await chromium.launch({ headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  const route = evidencePath, project = '@demo', other = '@manual';
  const url = (scope, id) => sessionPath + '?' + new URLSearchParams({ project: scope, ...(id ? { id } : {}) });
  const api = (page, path, body) => page.evaluate(({ path, body }) =>
    window.api(path, body ? { method: 'POST', body } : {}), { path, body });
  const preserved = row => [row.status, row.revision, row.events, row.reported_counts, row.observed_reads];
  const evidence = row => row.linked_evidence.find(ref => ref.path === target);
  const { page, context, denied, posts } = await pageAt(browser, fixture.origin);
  const a = await create(page, boardTask), b = await create(page, { ...boardTask, project: other });
  assert.notEqual(a, b);

  // The new route uses exactly the same owner-key gate as the old one.
  const keyless = await new Promise((resolve, reject) => {
    const req = http.request(fixture.origin + route, {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, agent: false, timeout: 5000,
    }, response => {
      response.resume();
      resolve(response.statusCode);
    });
    req.once('error', reject);
    req.once('timeout', () => req.destroy(new Error('Fixture keyless request timed out')));
    req.end('{}');
  });
  assert.equal(keyless, 403);

  const beforeA = await api(page, url(project, a)), beforeB = await api(page, url(other, b));
  const beta = await api(page, route, { project: other, id: b, expected_evidence_revision: beforeB.evidence_revision,
    action: 'link', path: target });
  const initialAtime = (await fs.stat(alphaFile)).atimeMs;
  await selectProject(page, project);
  await open(page, a, 200);
  await page.locator('#sessionEvidence summary').click();
  await page.locator('#sessionEvidencePath').fill(target);
  let reply = replyAt(page, 'POST', route);
  await page.locator('#saveSessionEvidence').click();
  assert.ok((await reply).ok());
  let linked = await api(page, url(project, a));
  let manualSnapshot = preserved(beforeA);
  assert.deepEqual(preserved(linked), manualSnapshot);
  assert.equal(evidence(linked).source, 'owner_linked');
  assert.equal(evidence(linked).bytes, Buffer.byteLength(beforeText));
  assert.match(evidence(linked).id, /^[0-9a-f]{32}$/);
  const captureAtime = (await fs.stat(alphaFile)).atimeMs;
  const wire = JSON.stringify(linked);
  assert.ok(!wire.includes(beforeText.trim()) && !wire.includes(JSON.stringify(ws.demo).slice(1,-1)));
  assert.ok(!wire.includes(createHash('sha256').update(beforeText).digest('hex')));
  const brief = await page.locator('#sessionBrief').inputValue();
  assert.ok(!brief.includes(target) && !brief.includes(beforeText.trim()));
  const row = page.locator('#sessionEvidenceList .evidence-row');
  async function check(expected) {
    if (!await page.locator('#sessionEvidence').evaluate(el => el.open)) await page.locator('#sessionEvidence summary').click();
    const response = replyAt(page, 'POST', route);
    await row.locator('[data-evidence-action="recheck"]').click();
    assert.ok((await response).ok());
    linked = await api(page, url(project, a));
    assert.equal(evidence(linked).status, expected);
    const label = { changed: 'Изменился', unavailable: 'Не удалось проверить' }[expected];
    if (label) await row.locator('.evidence-status').filter({ hasText: label }).waitFor();
    assert.deepEqual(preserved(linked), manualSnapshot);
  }
  await check('current');
  await fs.writeFile(alphaFile, changedText);
  await fs.utimes(alphaFile, oldAtime, fixedMtime); // same size and mtime, different bytes
  const parkedAtime = (await fs.stat(alphaFile)).atimeMs, postCount = posts.length;
  const list = await api(page, url(project));
  assert.ok(!JSON.stringify(list).includes(target));
  const untampered = await api(page, url(project, a));
  assert.equal(untampered.evidence_revision, linked.evidence_revision);
  assert.equal(evidence(untampered).status, 'current');
  assert.equal(posts.length, postCount);
  if (process.platform === 'linux' && captureAtime > initialAtime) {
    assert.equal((await fs.stat(alphaFile)).atimeMs, parkedAtime, 'GET must not open the target for content');
  }
  await check('changed');
  reply = replyAt(page, 'POST', route);
  await assert.rejects(api(page, route, { project, id: a, expected_evidence_revision: beforeA.evidence_revision,
    action: 'recheck', evidence_id: evidence(linked).id }));
  assert.equal((await reply).status(), 409);
  assert.deepEqual(await api(page, url(project, a)), linked);
  reply = replyAt(page, 'POST', updatePath);
  await button(page, 'Завершить').click();
  assert.equal((await reply).status(), 200);
  const completed = await api(page, url(project, a));
  assert.equal(completed.status, 'complete');
  manualSnapshot = preserved(completed);
  const moved = alphaFile + '.moved';
  await fs.rename(alphaFile, moved);
  assert.equal(evidence(await api(page, url(project, a))).status, 'changed');
  await check('unavailable');
  await button(page, 'Архивировать').click();
  reply = replyAt(page, 'POST', updatePath);
  await button(page, 'Подтвердите архив').click();
  assert.equal((await reply).status(), 200);
  const archived = await api(page, url(project, a));
  assert.equal(archived.status, 'archived');
  reply = replyAt(page, 'POST', route);
  await assert.rejects(api(page, route, { project, id: a, expected_evidence_revision: archived.evidence_revision,
    action: 'recheck', evidence_id: evidence(archived).id }));
  assert.equal((await reply).status(), 409);
  assert.deepEqual(await api(page, url(project, a)), archived);
  assert.deepEqual(await api(page, url(other, b)), beta);
  await selectProject(page, other);
  await open(page, a, 404);
  const detached = await api(page, route, { project: other, id: b, expected_evidence_revision: beta.evidence_revision,
    action: 'unlink', evidence_id: evidence(beta).id });
  assert.equal(detached.linked_evidence.length, 0);
  assert.deepEqual(preserved(detached), preserved(beforeB));
  assert.equal(await fs.readFile(betaFile, 'utf8'), independentText);
  assert.equal(await fs.readFile(moved, 'utf8'), changedText);
  assert.deepEqual((await fs.readdir(ws.demo)).sort(), [...demoFiles, target + '.moved'].sort());
  assert.deepEqual(await fs.readdir(ws.manual), [target]);
  assert.deepEqual(publicMcp(ws), publicSchema);
  assert.equal(await fs.readFile(ws.cfg, 'utf8'), fixture.config);
  assert.deepEqual(denied, []);
  await context.close();
  await stop(fixture.child);
  fixture = await launch(ws);
  const reopened = await pageAt(browser, fixture.origin);
  assert.deepEqual(await api(reopened.page, url(project, a)), archived);
  assert.deepEqual(reopened.posts, []);
  await reopened.context.close();
  await stop(fixture.child);
  const otherProfile = { ...ws, cfg: path.join(path.dirname(ws.cfg), 'other-profile.json') };
  fixture = await launch(otherProfile);
  const separate = await pageAt(browser, fixture.origin);
  assert.deepEqual((await api(separate.page, url(project))).items, []);
  await selectProject(separate.page, project);
  await open(separate.page, a, 404);
  assert.deepEqual(separate.denied, []);
});

// C7 label search runs on retained owner-local project rows, not just this page.
test('owner lookup finds old duplicate labels across pages without opening a session', {
  timeout: 60000,
  skip: !bin && 'Set BRIDGE_TEST_BIN to a fresh native build',
}, async t => {
  const { chromium } = require('playwright');
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'bridge-lookup-'));
  let fixture, browser;
  t.after(async () => {
    try { if (browser) await browser.close(); }
    finally {
      try { await stop(fixture?.child); }
      finally { await fs.rm(root, { recursive: true, force: true, maxRetries: 3 }); }
    }
  });
  const ws = await setup(root);
  fixture = await launch(ws);
  const oldCatalog = publicMcp(ws);
  browser = await chromium.launch({ headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  const { page, context, denied, posts } = await pageAt(browser, fixture.origin);
  const api = (page, route, body) => page.evaluate(({ route, body }) =>
    window.api(route, body ? { method: 'POST', body } : {}), { route, body });
  const project = '@demo', other = '@manual', query = 'СВЕРКА [А]';
  const label = { project, title: 'Сверка [а]', agent: 'Астра', role: 'Нормоконтроль',
    goal: 'Вручную проверить учебный файл.' };
  const url = (scope, options = {}) => sessionPath + '?' + new URLSearchParams({ project: scope, ...options });
  const put = data => api(page, sessionPath, { ...label, ...data });
  const a = await put({}), duplicate = await put({}), b = await put({ project: other });
  assert.equal(new Set([a.id, duplicate.id, b.id]).size, 3);
  const near = await put({ title: 'Сверка (а)', role: 'Редактор', goal: 'Сверка [а]' });
  for (let i = 1; i <= 21; i++) {
    await put({ title: 'Более новая карточка ' + i, agent: 'Дежурный', role: 'Редактор' });
  }
  const watched = path.join(ws.demo, 'board.py');
  const initial = await fs.stat(watched);
  const oldAtime = new Date('2000-01-02T03:04:05Z');
  await fs.utimes(watched, oldAtime, initial.mtime);
  const linked = await api(page, evidencePath, { project, id: a.id, action: 'link',
    path: 'board.py', expected_evidence_revision: a.evidence_revision });
  const didTouchAtime = (await fs.stat(watched)).atimeMs > oldAtime.getTime();
  await fs.utimes(watched, oldAtime, initial.mtime);
  const parkedAtime = (await fs.stat(watched)).atimeMs;
  const before = posts.length;
  const first = await api(page, url(project, { limit: '20' }));
  assert.equal(first.items.length, 20);
  assert(!first.items.some(row => row.id === a.id || row.id === duplicate.id));
  const one = await api(page, url(project, { query, limit: '1' }));
  const two = await api(page, url(project, { query, limit: '1', offset: '1' }));
  assert.equal(one.total, 2);
  assert.equal(two.total, 2);
  assert.equal(one.next_offset, 1);
  assert.equal(two.next_offset, null);
  const matchIds = new Set([a.id, duplicate.id]);
  assert.deepEqual(new Set([...one.items, ...two.items].map(row => row.id)), matchIds);
  assert.deepEqual((await api(page, url(project, { query: 'АСТРА | НОРМОКОНТРОЛЬ' }))).items
    .map(row => row.id).sort(), [...matchIds].sort());
  assert.deepEqual((await api(page, url(project, { query: 'асТ|НОрмо' }))).items
    .map(row => row.id).sort(), [...matchIds].sort());
  assert.deepEqual((await api(page, url(other, { query }))).items.map(row => row.id), [b.id]);
  assert.equal((await api(page, url(project, { query, status: 'archived' }))).total, 0);
  assert.ok(!Object.hasOwn(one, 'query') && !Object.hasOwn(two, 'query'));
  for (const options of [{ query, id: a.id }, { query: '' }, { query: ' ' },
    { query: 'Астра\nроль' }, { query: 'Астра\u2028роль' }, { query: 'я'.repeat(65) }]) {
    const bad = url(project, options);
    const rejected = page.waitForResponse(r => r.url().endsWith(bad));
    await assert.rejects(api(page, bad));
    assert.equal((await rejected).status(), 400);
  }
  const opened = [];
  page.on('request', request => {
    const endpoint = new URL(request.url());
    if (request.method() === 'GET' && endpoint.pathname === sessionPath && endpoint.searchParams.has('id')) {
      opened.push(endpoint.searchParams.get('id'));
    }
  });
  await selectProject(page, project);
  const [response] = await Promise.all([
    page.waitForResponse(response => {
      const endpoint = new URL(response.url());
      return response.request().method() === 'GET' && endpoint.pathname === sessionPath &&
        endpoint.searchParams.get('query')?.toLowerCase() === query.toLowerCase() &&
        endpoint.searchParams.get('project') === project;
    }),
    (async () => {
      await page.locator('#sessionFilter').fill(query);
      await page.locator('#runSessionSearch').click();
    })(),
  ]);
  assert.equal(response.status(), 200);
  assert.equal((await response.json()).total, 2);
  const hits = page.locator('#sessionList [data-session-id]');
  await page.locator('#sessionList [data-session-id="' + a.id + '"]').waitFor();
  assert.deepEqual(new Set(await hits.evaluateAll(els => els.map(el => el.dataset.sessionId))), matchIds);
  assert.equal(await page.locator('#sessionDetail').isVisible(), false);
  assert.deepEqual(opened, []);
  assert.equal(posts.length, before, 'Looking up labels must not submit or start anything');
  assert.equal(await page.locator('#sessionList [data-session-id="' + near.id + '"]').count(), 0);
  const openedResponse = replyAt(page, 'GET', sessionPath, duplicate.id);
  await page.locator('#sessionList [data-session-id="' + duplicate.id + '"]').click();
  assert.equal((await openedResponse).status(), 200);
  await page.waitForFunction(id => document.querySelector('#sessionId')?.textContent.trim() === id, duplicate.id);
  assert.deepEqual(opened, [duplicate.id]);
  assert.equal(posts.length, before);
  const still = await api(page, url(project, { id: a.id }));
  assert.deepEqual(still.linked_evidence, linked.linked_evidence);
  assert.equal(still.evidence_revision, linked.evidence_revision);
  if (process.platform === 'linux' && didTouchAtime) {
    assert.equal((await fs.stat(watched)).atimeMs, parkedAtime, 'Lookup must not read the pinned file');
  }
  assert.deepEqual(publicMcp(ws), oldCatalog);
  await unchanged(ws, fixture);
  assert.deepEqual(denied, []);
  await context.close();
  await stop(fixture.child);
  const otherProfile = { ...ws, cfg: path.join(path.dirname(ws.cfg), 'other-profile.json') };
  fixture = await launch(otherProfile);
  const separate = await pageAt(browser, fixture.origin);
  assert.deepEqual((await api(separate.page, url(project, { query }))).items, []);
  assert.deepEqual(separate.posts, []);
  assert.deepEqual(separate.denied, []);
});
