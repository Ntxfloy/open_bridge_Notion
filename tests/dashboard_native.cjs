// End-to-end test of a freshly built Rust binary (never the installed bridge).
// cargo build --locked
// BRIDGE_TEST_BIN=./target/debug/OpenNotionBridge-Rust node --test tests/dashboard_native.cjs
// PowerShell: $env:BRIDGE_TEST_BIN = '.\target\debug\OpenNotionBridge-Rust.exe'
// Requires Playwright + Chromium. No tunnel, user settings or external requests.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs/promises');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const bin = process.env.BRIDGE_TEST_BIN && path.resolve(process.env.BRIDGE_TEST_BIN);

async function reservePorts() {
  // Reserve both at once: the OS may recycle a port immediately on close.
  const servers = [net.createServer(), net.createServer()];
  try {
    await Promise.all(servers.map(s => once(s.listen(0, '127.0.0.1'), 'listening')));
    return servers.map(s => s.address().port);
  } finally {
    await Promise.all(servers.map(s => new Promise(resolve => s.close(resolve))));
  }
}

function stdio(cfg, methods) {
  const commands = [
    { jsonrpc: '2.0', id: 1, method: 'initialize', params: {
      protocolVersion: '2025-03-26', capabilities: {}, clientInfo: { name: 'dashboard-qa', version: '1' },
    } },
    { jsonrpc: '2.0', method: 'notifications/initialized' },
    ...methods.map(([method, params], i) => ({ jsonrpc: '2.0', id: i + 2, method, params })),
  ];
  const text = execFileSync(bin, ['--stdio', '--config', cfg], {
    input: commands.map(c => JSON.stringify(c)).join('\n') + '\n',
    cwd: path.dirname(cfg), encoding: 'utf8', timeout: 10000, windowsHide: true,
  });
  const replies = text.trim().split(/\r?\n/).map(line => JSON.parse(line));
  assert.deepEqual(replies.map(r => r.id), Array.from({ length: methods.length + 1 }, (_, i) => i + 1));
  assert.ok(replies[0].result.capabilities.prompts);
  assert.ok(replies[0].result.capabilities.tools);
  return replies.slice(1).map(reply => {
    assert.ok(reply.result, 'Expected a result, got: ' + JSON.stringify(reply));
    return reply.result;
  });
}

async function startBridge(cfg, origin) {
  const child = spawn(bin, ['--serve', '--config', cfg], {
    cwd: path.dirname(cfg), stdio: ['ignore', 'ignore', 'pipe'], windowsHide: true,
  });
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('Fixture did not become ready')), 12000);
      let log = '';
      child.once('error', err => { clearTimeout(timer); reject(err); });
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
  } catch (e) {
    await stopBridge(child);
    throw e;
  }
}

async function stopBridge(child) {
  if (child?.pid && child.exitCode === null && child.signalCode === null) {
    const done = once(child, 'close');
    child.kill();
    await done;
  }
}

async function launchFixture(cfg, work, mode) {
  for (let attempt = 1; ; attempt++) {
    const [mcp, dashboard] = await reservePorts();
    const origin = 'http://127.0.0.1:' + dashboard;
    const config = JSON.stringify({
      mode, workspaces: { demo: work }, default_workspace: 'demo', readonly_workspaces: ['demo'],
      disabled_tools: ['git_diff'], token: randomBytes(32).toString('hex'),
      tunnel_mode: 'none', open_dashboard_on_start: false, allow_shell: false,
      allow_screen_capture: false, kompas_live: false, dashboard_port: dashboard, mcp_port: mcp,
    });
    await fs.writeFile(cfg, config);
    try {
      return { child: await startBridge(cfg, origin), config, origin };
    } catch (e) {
      // A parallel suite may have taken a port between reservation and startup.
      if (attempt >= 3 || !/(MCP|dashboard) port [0-9]+ unavailable:/.test(e.message)) throw e;
    }
  }
}

const testOptions = {
  skip: !bin && 'Set BRIDGE_TEST_BIN to a freshly built binary for the loopback integration test',
  timeout: 50000,
};

async function openFixture(t, { mode = 'safe', preview = false } = {}) {
  const { chromium } = require('playwright');
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'open-bridge-qa-'));
  const work = path.join(root, 'work');
  const cfg = path.join(root, 'fixture.json');
  let child;
  let browser;
  t.after(async () => {
    try {
      if (browser) await browser.close();
    } finally {
      try { await stopBridge(child); }
      finally { await fs.rm(root, { recursive: true, force: true, maxRetries: 3 }); }
    }
  });
  await fs.mkdir(work);
  const fixture = await launchFixture(cfg, work, mode);
  child = fixture.child;
  const { config, origin } = fixture;
  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  const ctx = await browser.newContext({ serviceWorkers: 'block' });
  const page = await ctx.newPage();
  const errors = [];
  const posts = [];
  page.on('pageerror', err => errors.push(err.message));
  page.setDefaultTimeout(7500);
  const reads = new Set(['/', '/favicon.ico', '/api/status', '/api/prompts', '/api/tools',
    '/api/processes', '/api/changes', '/api/activity']);
  await page.route('**/*', route => {
    const req = route.request();
    const url = new URL(req.url());
    const allowed = (req.method() === 'GET' && reads.has(url.pathname))
      || (preview && req.method() === 'POST' && url.pathname === '/api/prompts/preview');
    if (url.origin !== origin || !allowed) {
      errors.push('Unexpected request: ' + req.method() + ' ' + url.pathname);
      return route.abort();
    }
    if (req.method() === 'POST') posts.push(req.postDataJSON());
    return route.continue();
  });
  const unchanged = async () => {
    assert.deepEqual(errors, []);
    assert.deepEqual(await fs.readdir(work), []);
    assert.equal(await fs.readFile(cfg, 'utf8'), config, 'A read-only screen must not change bridge settings');
    const activity = path.join(root, '.bridge-rust-state', 'activity.jsonl');
    await assert.rejects(fs.stat(activity), { code: 'ENOENT' }, 'Discovery/preview should not execute a tool');
  };
  return { cfg, config, origin, page, posts, unchanged };
}

test('dashboard prompt discovery and preview exactly match local MCP stdio', testOptions, async t => {
  const { cfg, origin, page, posts, unchanged } = await openFixture(t, { preview: true });
  const request = { name: 'project_brief', arguments: { path: '@demo', focus: 'Тест UTF-8: каталог 📁' } };
  const [{ prompts }, expectedPreview] = stdio(cfg, [['prompts/list', {}], ['prompts/get', request]]);
  assert.ok(prompts.some(p => p.name === request.name));
  assert.ok(!prompts.some(p => p.name === 'review_changes'));
  const [list] = await Promise.all([
    page.waitForResponse(origin + '/api/prompts'),
    page.goto(origin + '/').then(() => page.locator('#tab-prompts').click()),
  ]);
  assert.equal(list.status(), 200);
  assert.deepEqual(await list.json(), prompts);
  const choices = page.locator('#promptList .prompt-pick');
  await choices.filter({ hasText: request.name }).click();
  assert.equal(await choices.count(), prompts.length);
  for (const [k, v] of Object.entries(request.arguments)) {
    await page.locator('#promptFields [name="' + k + '"]').fill(v);
  }
  assert.equal(posts.length, 0, 'Filling the form should not request a preview');
  const [reply] = await Promise.all([
    page.waitForResponse(origin + '/api/prompts/preview'),
    page.locator('#previewPrompt').click(),
  ]);
  assert.equal(reply.status(), 200);
  assert.deepEqual(await reply.json(), expectedPreview);
  const output = page.locator('#promptPreview');
  await output.waitFor({ state: 'visible' });
  assert.equal(await output.inputValue(), expectedPreview.messages[0].content.text);
  assert.deepEqual(posts, [request]);
  await unchanged();
});

for (const mode of ['safe', 'developer']) {
  test('real tool diagnostics are read-only and preserve MCP discovery (' + mode + ')', testOptions, async t => {
    const { cfg, config, origin, page, posts, unchanged } = await openFixture(t, { mode });
    const [{ tools: publicTools }] = stdio(cfg, [['tools/list', {}]]);
    const mcp = new Map(publicTools.map(tool => [tool.name, tool]));
    const kompas = mcp.has('kompas_status');
    if (process.env.BRIDGE_TEST_EXPECT_KOMPAS !== undefined) {
      assert.ok(['0', '1'].includes(process.env.BRIDGE_TEST_EXPECT_KOMPAS), 'Use 0 or 1 for expected CAD feature');
      assert.equal(kompas, process.env.BRIDGE_TEST_EXPECT_KOMPAS === '1', 'Fresh test binary has the expected build profile');
    }
    const [response] = await Promise.all([
      page.waitForResponse(origin + '/api/tools'),
      page.goto(origin + '/').then(() => page.locator('#tab-tools').click()),
    ]);
    assert.equal(response.status(), 200);
    const rows = await response.json();
    assert.ok(Array.isArray(rows));
    const api = new Map(rows.map(tool => [tool.name, tool]));
    assert.equal(api.size, rows.length, 'Every tool gets at most one dashboard row');
    for (const [name, publicTool] of mcp) {
      assert.ok(!('dashboard_availability' in publicTool), name + ': owner-only metadata leaked into MCP discovery');
      assert.ok(api.has(name), name + ': missing owner-local catalog row');
    }
    // Static metadata must not contain actual workspace locations or credentials.
    const wire = JSON.stringify(rows);
    const profile = JSON.parse(config);
    assert.ok(!wire.includes(profile.token));
    assert.ok(!wire.includes(JSON.stringify(profile.workspaces.demo)));

    for (const row of rows) {
      const { dashboard_availability: availability, ...rest } = row;
      assert.ok(['available', 'limited', 'disabled'].includes(availability.state), row.name);
      assert.ok(Array.isArray(availability.reason_codes), row.name);
      assert.equal(new Set(availability.reason_codes).size, availability.reason_codes.length, row.name);
      assert.equal(availability.reason_codes.length === 0, availability.state === 'available', row.name);
      if (availability.state === 'disabled') {
        assert.deepEqual(rest, { name: row.name }, row.name + ': disabled row must omit schema and arguments');
      } else {
        assert.deepEqual(rest, mcp.get(row.name), row.name + ': local catalog must use the existing schema');
      }
    }

    function state(name, status, ...codes) {
      const descriptor = api.get(name);
      assert.ok(descriptor, 'Missing descriptor: ' + name);
      assert.deepEqual(descriptor.dashboard_availability, { state: status, reason_codes: codes }, name);
    }
    state('read_file', 'available');
    state('git_diff', 'disabled', 'disabled_in_settings');
    state('write_file', ...(mode === 'safe'
      ? ['disabled', 'safe_read_only'] : ['limited', 'readonly_workspace_scope']));
    state('git_branch', 'limited', mode === 'safe' ? 'branch_list_only' : 'readonly_workspace_scope');
    state('run_command', 'disabled', ...(mode === 'safe' ? ['safe_read_only'] : []), 'programs_blocked_with_references');
    const win = process.platform === 'win32';
    if (win) {
      state('take_screenshot', 'disabled', ...(mode === 'safe' ? ['safe_read_only'] : []),
        'capture_requires_agent', 'capture_opt_in_required');
      state('notify', 'available');
    } else {
      state('take_screenshot', 'disabled', 'windows_required');
      state('notify', 'limited', 'desktop_notification_unavailable');
    }
    if (kompas) {
      state('kompas_status', 'available');
      if (win) {
        state('kompas_document_info', 'disabled', ...(mode === 'safe' ? ['safe_read_only'] : []), 'kompas_live_disabled');
      } else {
        state('kompas_document_info', 'disabled', 'windows_required');
      }
    } else {
      state('kompas_status', 'disabled', 'kompas_not_built');
      state('kompas_document_info', 'disabled', 'kompas_not_built');
    }
    // Existing MCP catalog advertises schemas, not whether an operation will succeed.
    assert.ok(mcp.has('write_file'));
    assert.ok(!mcp.has('git_diff'));
    assert.ok(mcp.has('take_screenshot'));

    const all = page.locator('.tool-cell');
    const card = name => page.locator('.tool-cell[data-tool-name="' + name + '"]');
    await card('read_file').waitFor();
    assert.equal(await all.count(), rows.length);
    assert.equal(await card('read_file').getAttribute('data-tool-state'), 'available');
    await page.locator('#toolAvailability').selectOption('disabled');
    assert.equal(await card('read_file').count(), 0);
    const disabled = card('git_diff');
    await disabled.locator('summary').click();
    assert.equal(await disabled.getAttribute('data-tool-state'), 'disabled');
    assert.ok((await disabled.locator('.tool-reasons').innerText()).trim());
    assert.equal(await disabled.locator('.tool-fields, [data-tool-action="schema"]').count(), 0);
    await page.locator('#toolAvailability').selectOption('limited');
    assert.equal(await disabled.count(), 0);
    const limited = card('git_branch');
    await limited.locator('summary').click();
    assert.equal(await limited.getAttribute('data-tool-state'), 'limited');
    assert.ok((await limited.locator('.tool-reasons').innerText()).trim());
    assert.equal(await limited.locator('[data-tool-action="schema"]').count(), 0);
    assert.deepEqual(posts, []);
    await unchanged();
  });
}
