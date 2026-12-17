// Run alongside tests/dashboard_review.cjs. All HTTP requests and clipboard writes
// are intercepted by Playwright. No live server, account, agent or file is used.
const {test,before,after} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {chromium} = require('playwright');

const html = fs.readFileSync(process.env.DASHBOARD_FILE || path.resolve(__dirname,'../native/dashboard.html'),'utf8');
const origin = 'https://dashboard.invalid';
const key = 'Q29udHJhY3Q=';
let browser;
before(async () => {
  const executablePath = process.env.CHROMIUM_EXECUTABLE;
  browser = await chromium.launch({headless:true, ...(executablePath ? {executablePath} : {})});
});
after(async () => { if (browser) await browser.close(); });

const arg = (name,required = false) => ({name,required,description:'Параметр ' + name});
const samplePrompts = [
  {name:'project_brief',title:'Карта проекта',description:'Найти модули и тесты.',arguments:[arg('path',true),arg('focus')]},
  {name:'review_changes',title:'Ревью изменений',description:'Проверить изменения.',arguments:[arg('path',true),arg('scope')]},
  {name:'resume_checkpoint',title:'Продолжение работы',description:'Продолжить работу.',arguments:[arg('project'),arg('item'),arg('query')]}
];
const sampleTools = [
  {name:'read_file',description:'Read bounded text.',inputSchema:{properties:{path:{type:'string'},max_lines:{type:'integer'}},required:['path']}},
  {name:'git_diff',description:'Show working changes.',inputSchema:{properties:{staged:{type:'boolean'}}}},
  {name:'read_document',description:'Read PDF <first page> & sheets.',inputSchema:{properties:{path:{type:'string'},pages:{type:'string'}},required:['path']}},
  {name:'demo_options',description:'Sample choices.',inputSchema:{properties:{choice:{enum:['Первый','Второй'],type:'string'},labels:{type:'array',items:{type:'string'}}}}},
];
function row(id, name, ms = 0, ok = true, kind = 'tool') {
  return {id,ts:'12:00:00',kind,name,ms,ok,detail:`Запись ${id}`,error:ok ? null : 'Не удалось прочитать'};
}
const preview = text => ({messages:[{role:'user',content:{type:'text',text}}]});

const testSessionId = n => Number(n).toString(16).padStart(32,'0');
function sampleSession(n, fields = {}) {
  const ms = fields.updated_ms || Date.now() - 3*60000;
  return {id:testSessionId(n),project:'@alpha',title:'Проверка ' + n,agent:'Астра',role:'КОМПАС',
    goal:'Проверить лист чертежа.',status:'active',revision:1,created_ms:ms,updated_ms:ms,
    completed_ms:null,archived_ms:null,event_count:1,retained_event_count:1,reported_counts:null,
    source:'manual',events:[{revision:1,at_ms:ms,kind:'created',note:null}],...fields};
}
function fixtureSessions(route,u,state,body) {
  const p = u.pathname;
  if (route.request().method() === 'POST' && p === '/api/sessions') {
    const row = sampleSession(100 + state.sessions.length,{...body,role:body.role ?? null});
    state.sessions.unshift(row);
    return route.fulfill({status:201,json:row});
  }
  if (route.request().method() === 'POST') {
    const row = state.sessions.find(r => r.id === body.id && r.project === body.project);
    if (!row) return route.fulfill({status:404,json:{error:'Сессия не найдена',code:'session_not_found'}});
    if (row.revision !== body.expected_revision || row.status === 'archived') {
      return route.fulfill({status:409,json:{error:'Устаревшая ревизия',code:'session_conflict'}});
    }
    const now = Date.now();
    row.revision++;
    row.updated_ms = now;
    if (body.kind === 'complete') { row.status = 'complete'; row.completed_ms = now; }
    if (body.kind === 'archive') { row.status = 'archived'; row.archived_ms = now; }
    if (body.reported_counts) row.reported_counts = body.reported_counts;
    row.events.push({revision:row.revision,at_ms:now,kind:body.kind,note:body.note || null});
    row.event_count = row.retained_event_count = row.events.length;
    return route.fulfill({json:row});
  }
  const query = Object.fromEntries(u.searchParams.entries());
  state.sessionQueries.push(query);
  let rows = state.sessions.filter(row => row.project === query.project).sort((a,b) => b.updated_ms-a.updated_ms);
  if (query.id) {
    const row = rows.find(row => row.id === query.id);
    return route.fulfill(row ? {json:row} : {status:404,json:{error:'Сессия не найдена',code:'session_not_found'}});
  }
  if (query.status) rows = rows.filter(row => row.status === query.status);
  if (query.query) {
    const value = query.query.trim().toLowerCase();
    const pair = value.split('|').map(s => s.trim());
    rows = rows.filter(row => [row.title,row.agent,row.role,row.agent + ' | ' + row.role]
      .some(field => field?.toLowerCase().includes(value)) ||
      (pair.length === 2 && pair.every(Boolean) && row.agent.toLowerCase().includes(pair[0]) &&
        (row.role || '').toLowerCase().includes(pair[1])));
  }
  const from = Number(query.offset || 0);
  const to = from + Number(query.limit || 20);
  return route.fulfill({json:{project:query.project,items:rows.slice(from,to).map(({events,linked_evidence,...row}) => row),
    total:rows.length,next_offset:to < rows.length ? to : null,skipped_records:0,source:'manual'}});
}

function evidenceItem(n,path,fields = {}) {
  const ms = Date.now() - 15000;
  return {id:testSessionId(n),source:'owner_linked',path,bytes:19,linked_ms:ms,checked_ms:ms,status:'current',...fields};
}
function evidenceSession(n,entries = [],fields = {}) {
  return sampleSession(n,{evidence_unavailable:false,evidence_revision:entries.length,
    linked_evidence_count:entries.length,linked_evidence:entries,...fields});
}
function fixtureEvidence(route,state,body) {
  const row = state.sessions.find(r => r.id === body.id && r.project === body.project);
  const nope = (status,code) => route.fulfill({status,json:{error:'Вымышленная ошибка',code}});
  if (!row) return nope(404,'session_not_found');
  if (row.evidence_revision !== body.expected_evidence_revision || row.status === 'archived' ||
      (row.status !== 'active' && body.action !== 'recheck')) return nope(409,'session_conflict');
  if (body.action === 'link') {
    row.linked_evidence.push(evidenceItem(90+row.evidence_revision,body.path));
  } else {
    const item = row.linked_evidence.find(ref => ref.id === body.evidence_id);
    if (!item) return nope(404,'session_not_found');
    if (body.action === 'unlink') row.linked_evidence = row.linked_evidence.filter(ref => ref !== item);
    else if (body.action === 'recheck') {
      item.status = state.evidenceOutcomes.get(item.id) || 'current';
      item.checked_ms = Math.max(Date.now(),item.checked_ms+1);
    } else return nope(400,'invalid_session_request');
  }
  row.evidence_revision++;
  row.linked_evidence_count = row.linked_evidence.length;
  return route.fulfill({json:row});
}

async function setup(t, configure = () => {}) {
  const ctx = await browser.newContext({serviceWorkers:'block',viewport:{width:1280,height:840}});
  t.after(() => ctx.close());
  const page = await ctx.newPage();
  page.setDefaultTimeout(4000);
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  t.after(() => assert.deepEqual(errors,[]));
  const state = {
    requests:[], posts:[], failed:new Set(), diskFailures:0, sessions:[], sessionQueries:[], evidenceOutcomes:new Map(),
    tools:sampleTools, prompts:samplePrompts,
    activity:[row(1,'read_file',0),row(2,'read_document',1300,false),row(3,'read_file',2200),row(4,'config_update',9000,true,'config')],
    changes:[
      {id:23,tool:'undo:22',status:'committed',entries:[{path:'@alpha/two.txt'}]},
      {id:22,tool:'edit_file',status:'committed',entries:[{path:'@alpha/two.txt'}]},
      {id:21,tool:'edit_file',status:'committed',entries:[{path:'@alpha/one.txt'}]}
    ],
    procs:[{process_id:'p1',name:'Build',running:true},{process_id:'p2',name:'Тесты',running:false,exit_code:0}],
    workspaces:[
      {alias:'alpha',path:'Projects\\Alpha',default:true},
      {alias:'beta',path:'Projects\\Beta',default:false,readonly:true}
    ],
    reply:async (route,args) => route.fulfill({json:preview('Готово: ' + JSON.stringify(args))}),
  };
  configure(state);
  await page.addInitScript(() => {
    window.setInterval = () => 0;
    window.copies = [];
    Object.defineProperty(navigator,'clipboard',{value:{writeText:async text => window.copies.push(text)}});
  });
  await page.route('**/*',async route => {
    const req = route.request();
    const u = new URL(req.url());
    if (u.origin !== origin) {
      errors.push('Unexpected request outside fixture');
      return route.abort();
    }
    const p = u.pathname;
    if (p === '/') return route.fulfill({
      contentType:'text/html; charset=utf-8',
      headers:{'Content-Security-Policy':`default-src 'none'; connect-src 'self'; style-src 'unsafe-inline'; script-src 'nonce-${key}'; base-uri 'none'; form-action 'none'`},
      body:html.replaceAll('{{KEY}}',key)
    });
    state.requests.push(p);
    if (req.headers()['x-bridge-key'] !== key) errors.push('Fixture key missing for ' + p);
    if (state.failed.has(p)) return route.fulfill({status:503,json:{error:'Временно недоступно'}});
    if (req.method() === 'POST') {
      const body = req.postDataJSON();
      state.posts.push([p,body]);
      if (p === '/api/prompts/preview') return state.reply(route,body);
      if (p === '/api/sessions' || p === '/api/sessions/update') return fixtureSessions(route,u,state,body);
      if (p === '/api/sessions/evidence') return fixtureEvidence(route,state,body);
    }
    if (p === '/api/sessions') return fixtureSessions(route,u,state);
    const data = {
      '/api/status':{
        status:{mode:state.mode || 'safe',version:'fixture',tools:state.tools.length,tunnel:'off'},
        workspaces:state.workspaces, config:state.config || {}, endpoints:{local_mcp:'http://127.0.0.1:8877/mcp',local_sse:'http://127.0.0.1:8877/sse'}
      },
      '/api/changes':state.changes,'/api/processes':state.procs,
      '/api/activity':{items:state.activity.filter(e => e.id > Number(u.searchParams.get('since') || 0)),disk_write_failures:state.diskFailures},
      '/api/prompts':state.prompts,'/api/tools':state.tools
    };
    if (p in data) return route.fulfill({json:data[p]});
    errors.push('Unexpected request ' + p);
    return route.abort();
  });
  await page.goto(origin + '/');
  await page.waitForFunction(() => {
    const count = id => document.getElementById(id).textContent;
    return count('cntLogs') === '4' && count('cntChanges') === '3' && count('cntProcs') === '2' &&
      !count('toolsGrid').includes('Загрузка инструментов') && !count('promptState').includes('Загрузка подсказок') &&
      count('srvText') === 'Сервер онлайн';
  });
  return {page,state};
}
const active = page => page.evaluate(() => document.activeElement.id);
const copies = page => page.evaluate(() => window.copies);
const poll = page => page.evaluate(() => pollActivity());
const selected = page => page.locator('[role=tab][aria-selected=true]').getAttribute('id');
async function jump(page,query) {
  await page.keyboard.press('Control+k');
  await page.fill('#jumpSearch',query);
  await page.keyboard.press('Enter');
}

test('palette navigates sections, templates and schemas without running any tool', async t => {
  const {page,state} = await setup(t);
  await page.click('#quickOpen');
  assert.equal(await active(page),'jumpSearch');
  await page.keyboard.press('ArrowDown');
  assert.equal(await page.getAttribute('#jumpSearch','aria-activedescendant'),'option-1');
  await page.keyboard.press('Enter');
  assert.equal(await selected(page),'tab-prompts');
  await jump(page,'review_changes');
  assert.equal(await active(page),'promptArg0');
  assert.equal(await page.textContent('#promptTitle'),'Ревью изменений');
  await jump(page,'max_lines');
  assert.equal(await selected(page),'tab-tools');
  assert.equal(await page.getAttribute('details[open]','data-tool-name'),'read_file');
  await jump(page,'рабочие папки');
  assert.ok(await page.locator('#workspaces h2').evaluate(el => el === document.activeElement));
  await page.click('#quickOpen');
  await page.keyboard.press('Escape');
  assert.equal(await active(page),'quickOpen');
  assert.deepEqual(state.posts,[]);
});

test('roving tabs and slash search respect text input and dialog focus', async t => {
  const {page} = await setup(t);
  await page.focus('#tab-logs');
  await page.keyboard.press('ArrowLeft');
  assert.equal(await active(page),'tab-procs');
  await page.keyboard.press('Home');
  await page.keyboard.press('ArrowRight');
  assert.equal(await selected(page),'tab-tools');
  await page.keyboard.press('/');
  assert.equal(await active(page),'toolFilter');
  await page.keyboard.type('git/file');
  assert.equal(await page.inputValue('#toolFilter'),'git/file');
  await page.click('#quickOpen');
  await page.fill('#jumpSearch','нет-совпадений-123');
  await page.keyboard.press('Enter');
  assert.equal(await page.isVisible('#launcher'),true);
  assert.equal(await page.getAttribute('#jumpSearch','aria-activedescendant'),null);
  await page.keyboard.press('Escape');
  assert.equal(await page.isVisible('#launcher'),false);
});

test('tool catalog groups, schema details, clipboard and exact activity scope', async t => {
  const {page,state} = await setup(t);
  await page.click('#toolsCountText');
  await page.selectOption('#toolGroup','Git');
  assert.equal(await page.locator('.tool-cell').count(),1);
  await page.fill('#toolFilter','unknown parameter');
  assert.match(await page.textContent('#toolsGrid'),/не найдены/);
  await page.click('#resetTools');
  await page.fill('#toolFilter','max lines');
  assert.equal(await page.locator('.tool-cell').count(),1);
  await page.click('.tool-cell summary');
  assert.match(await page.textContent('.tool-param:first-child'),/path.*string.*\s+Обязательно/);
  await page.click('[data-tool-action=copy]');
  assert.deepEqual(await copies(page),['read_file']);
  await page.click('[data-tool-action=logs]');
  assert.equal(await selected(page),'tab-logs');
  assert.equal(await page.locator('.log-row').count(),2);
  assert.equal(await page.isDisabled('#logKind'),true);
  assert.equal(await page.inputValue('#logKind'),'tool');
  await page.click('#logToolScope');
  assert.equal(await page.inputValue('#logKind'),'');
  assert.equal(await page.locator('.log-row').count(),4);
  await jump(page,'demo_options');
  assert.match(await page.textContent('details[open]'),/Первый \/ Второй/);
  assert.match(await page.textContent('details[open]'),/array<string>/);
  await jump(page,'read_document');
  assert.match(await page.textContent('details[open]'),/<first page> & sheets/);
  assert.deepEqual(state.posts,[]);
});

test('prompt preview is explicit, required inputs are validated and blank optional values are omitted', async t => {
  const {page,state} = await setup(t);
  await page.click('#tab-prompts');
  assert.deepEqual(await page.locator('#projectAliases option').evaluateAll(nodes => nodes.map(n => n.value)),['@alpha','@beta']);
  const path = page.locator('#promptFields [name=path]');
  await path.fill('  ');
  await page.click('#previewPrompt');
  assert.equal(await path.getAttribute('aria-invalid'),'true');
  assert.deepEqual(state.posts,[]);
  await path.fill('  @alpha/src ');
  await page.click('#previewPrompt');
  await page.waitForSelector('#promptPreview:visible');
  assert.deepEqual(state.posts,[['/api/prompts/preview',{name:'project_brief',arguments:{path:'@alpha/src'}}]]);
  await page.click('#copyPrompt');
  assert.deepEqual(await copies(page),[await page.inputValue('#promptPreview')]);
  await page.fill('[name=focus]','Файл & <имя>');
  assert.equal(await page.inputValue('#promptPreview'),'');
  assert.equal(await page.isDisabled('#copyPrompt'),true);
  await page.locator('.prompt-pick').nth(1).click();
  await path.fill('.');
  await page.selectOption('[name=scope]','staged');
  await page.click('#previewPrompt');
  await page.waitForSelector('#promptPreview:visible');
  assert.deepEqual(state.posts[1][1],{name:'review_changes',arguments:{path:'.',scope:'staged'}});
  await page.locator('.prompt-pick').first().click();
  assert.equal(await page.inputValue('[name=focus]'),'Файл & <имя>');
  assert.equal(await page.isDisabled('#copyPrompt'),true);
  await page.click('#resetPrompt');
  assert.equal(await path.inputValue(),'');
  assert.deepEqual(await page.evaluate(() => Object.keys(localStorage)),[]);
});

test('an old prompt response cannot replace a newer preview after form edits', async t => {
  const {page,state} = await setup(t);
  let unblock;
  const gate = new Promise(resolve => { unblock = resolve; });
  state.reply = async (route,body) => {
    if (body.arguments.focus === 'first') await gate;
    return route.fulfill({json:preview(body.arguments.focus)});
  };
  await page.click('#tab-prompts');
  await page.fill('[name=path]','.');
  await page.fill('[name=focus]','first');
  const sent = page.waitForRequest(r => r.url().endsWith('/preview'));
  await page.click('#previewPrompt');
  await sent;
  assert.equal(await page.isDisabled('#previewPrompt'),true);
  await page.fill('[name=focus]','second');
  await page.click('#previewPrompt');
  await page.waitForSelector('#promptPreview:visible');
  assert.equal(await page.inputValue('#promptPreview'),'second');
  const finished = page.waitForEvent('requestfinished', r => r.url().endsWith('/preview') && r.postDataJSON().arguments.focus === 'first');
  unblock();
  await finished;
  await page.evaluate(() => new Promise(requestAnimationFrame));
  assert.equal(await page.inputValue('#promptPreview'),'second');
  state.reply = route => route.fulfill({status:400,json:{error:'Неизвестный алиас рабочей папки.'}});
  await page.fill('[name=path]','@other');
  await page.click('#previewPrompt');
  await page.waitForSelector('#promptError:visible');
  assert.match(await page.textContent('#promptError'),/Неизвестный алиас/);
  assert.equal(await page.isDisabled('#copyPrompt'),true);
  assert.equal(await page.isDisabled('#previewPrompt'),false);
});

test('catalog failures are distinct from empty state and support local retry', async t => {
  const {page,state} = await setup(t, s => s.failed = new Set(['/api/tools','/api/prompts']));
  await page.click('#tab-tools');
  assert.equal(await page.textContent('#cntTools'),'?');
  state.failed.clear();
  await page.click('#toolsGrid [data-retry]');
  await page.waitForSelector('.tool-cell');
  assert.equal(await page.textContent('#cntTools'),'4');
  await page.click('#tab-prompts');
  assert.equal(await page.textContent('#cntPrompts'),'?');
  await page.click('#promptState [data-retry]');
  await page.waitForSelector('.prompt-pick');
  assert.equal(await page.textContent('#cntPrompts'),'3');
  assert.deepEqual(state.posts,[]);
});

test('activity metrics reflect visible events, excluding settings from tool P95', async t => {
  const {page,state} = await setup(t);
  const stats = () => page.textContent('#logStats');
  assert.match(await stats(),/4 из 4.*Ошибок: 1.*P95: 2200 мс.*UTC/);
  await page.check('#logErrOnly');
  assert.match(await stats(),/1 из 4.*P95: 1300/);
  await page.uncheck('#logErrOnly');
  await page.check('#logSlow');
  assert.equal(await page.locator('.log-row').count(),3);
  await page.selectOption('#logKind','tool');
  assert.equal(await page.locator('.log-row').count(),2);
  await page.fill('#logFilter','ПрОчитать документ');
  assert.equal(await page.locator('.log-row').count(),0);
  await page.fill('#logFilter','ПрОчитать document');
  assert.equal(await page.locator('.log-row').count(),1);
  await page.click('#resetLogs');
  await page.selectOption('#logKind','config');
  assert.doesNotMatch(await stats(),/P95/);
  await page.click('#resetLogs');
  assert.equal(await page.locator('.log-row').count(),4);
  assert.deepEqual(state.posts,[]);
});

test('pause freezes inspection, keeps a bounded live ring and hiding is local and reversible', async t => {
  const {page,state} = await setup(t);
  await page.click('#pauseLogs');
  state.activity.push(...Array.from({length:360},(_,i) => row(5+i,'read_file',i)));
  await poll(page);
  assert.equal(await page.locator('.log-row').count(),4);
  assert.match(await page.textContent('#logBuffer'),/360.*350/);
  await page.click('#clearLogsBtn');
  assert.equal(await page.locator('.log-row').count(),0);
  await page.click('#clearLogsBtn');
  assert.equal(await page.locator('.log-row').count(),4);
  await page.click('#pauseLogs');
  assert.equal(await page.locator('.log-row').count(),350);
  assert.equal(await page.locator('.log-row').first().getAttribute('data-log-id'),'364');
  await page.click('#clearLogsBtn');
  state.activity.push(row(365,'get_status'));
  await poll(page);
  assert.equal(await page.locator('.log-row').count(),1);
  assert.deepEqual(state.posts,[]);
});

test('inspection position survives inbound events and offline indicators recover on empty polls', async t => {
  const {page,state} = await setup(t);
  state.activity.push(...Array.from({length:45},(_,i) => row(5+i,'read_file')));
  await poll(page);
  await page.locator('#logBox').evaluate(box => box.scrollTop = 350);
  const anchor = page.locator('[data-log-id="39"]');
  // A new disk warning can shift the entire panel. What must remain stable is
  // the inspected row's position within the scrollable activity viewport.
  const rowOffset = () => anchor.evaluate(row => row.getBoundingClientRect().top - row.parentElement.getBoundingClientRect().top);
  const top = await rowOffset();
  state.activity.push(row(50,'read_file'));
  state.diskFailures = 2;
  await poll(page);
  assert.ok(Math.abs((await rowOffset()) - top) <= 1);
  assert.match(await page.textContent('#diskWarning'),/2/);
  assert.equal(await page.isVisible('#diskWarning'),true);
  state.failed.add('/api/activity');
  await poll(page);
  assert.equal(await page.textContent('#cntLogs'),'?');
  assert.equal(await page.isVisible('#logWarning'),true);
  state.failed.clear();
  state.diskFailures = 0;
  await poll(page);
  assert.equal(await page.textContent('#cntLogs'),'50');
  assert.equal(await page.isVisible('#logWarning'),false);
  assert.equal(await page.isVisible('#diskWarning'),false);
});

test('filtering changes preserves undo eligibility and process search does not submit actions', async t => {
  const {page,state} = await setup(t);
  await page.click('#tab-changes');
  await page.fill('#changeFilter','#22');
  assert.equal(await page.locator('#changesList .tab-row').count(),1);
  assert.equal(await page.locator('[data-undo]').count(),0);
  assert.match(await page.textContent('#changesList'),/Отменено/);
  await page.fill('#changeFilter','one.txt');
  await page.click('[data-undo="21"]');
  await page.evaluate(() => loadChangesAndProcs());
  assert.match(await page.textContent('[data-undo="21"]'),/Подтвердить/);
  await page.fill('#changeFilter','two');
  await page.fill('#changeFilter','one');
  assert.equal(await page.textContent('[data-undo="21"]'),'Откатить');
  await page.click('#tab-procs');
  await page.fill('#processFilter','тесты');
  assert.equal(await page.locator('#procsList .tab-row').count(),1);
  assert.equal(await page.locator('[data-stop]').count(),0);
  assert.deepEqual(state.posts,[]);
});

test('exact tool names beat descriptions and an explicit choice survives a late catalog', async t => {
  const {page,state} = await setup(t,s => {
    s.tools = [{name:'read_many',description:'Batch form of read_file.'}, ...sampleTools];
    s.failed.add('/api/prompts');
  });
  await jump(page,'read_file');
  assert.equal(await page.getAttribute('details[open]','data-tool-name'),'read_file');

  let unblock;
  const gate = new Promise(resolve => { unblock = resolve; });
  let attempts = 0;
  await page.route(origin + '/api/prompts', async route => {
    attempts++;
    await gate;
    return route.fulfill({json:[{...samplePrompts[0],title:'Read all'}]});
  });
  try {
    await page.click('#tab-prompts');
    await page.click('#promptState [data-retry]');
    assert.equal(await page.isDisabled('#promptState [data-retry]'),true);
    await page.click('#quickOpen');
    await page.fill('#jumpSearch','read');
    await page.keyboard.press('ArrowDown');
    const chosen = page.locator('#jumpOptions [aria-selected=true]');
    assert.match(await chosen.textContent(),/read_file/);
    unblock();
    await page.getByRole('option',{name:/Read all/}).waitFor();
    assert.match(await chosen.textContent(),/read_file/);
    await page.keyboard.press('Enter');
    assert.equal(await page.getAttribute('details[open]','data-tool-name'),'read_file');
    assert.equal(attempts,1);
    assert.deepEqual(state.posts,[]);
  } finally { unblock(); }
});

test('schema search shows actual limits and dry_run filtering never invokes a tool', async t => {
  const {page,state} = await setup(t,s => {
    s.tools = [...sampleTools, {
      name:'batch_preview', description:'Имена файлов.', inputSchema:{properties:{
        dry_run:{type:'boolean',default:false},
        lines:{type:'integer',minimum:0,maximum:150,default:0,description:'Объём выборки'},
        names:{type:'array',items:{type:'string'},maxItems:16}
      }}
    }];
  });
  await page.click('#tab-tools');
  await page.check('#toolDryRun');
  assert.equal(await page.locator('.tool-cell').count(),1);
  await page.click('.tool-cell summary');
  assert.match(await page.textContent('.tool-cell'),/По умолчанию: false/);
  assert.match(await page.textContent('.tool-cell'),/По умолчанию: 0 · Мин\.: 0 · Макс\.: 150/);
  assert.match(await page.textContent('.tool-cell'),/Макс. элементов: 16/);
  await page.uncheck('#toolDryRun');
  await page.fill('#toolFilter','объем-выборки');
  assert.equal(await page.getAttribute('details[open]','data-tool-name'),'batch_preview');
  await page.check('#toolDryRun');
  await jump(page,'git_diff');
  assert.equal(await page.isChecked('#toolDryRun'),false);
  assert.equal(await page.getAttribute('details[open]','data-tool-name'),'git_diff');
  assert.deepEqual(state.posts,[]);
});

test('empty catalogs are valid, not failures, and status retries survive a disconnected bridge', async t => {
  const {page,state} = await setup(t,s => { s.tools = []; s.prompts = []; });
  await page.click('#tab-tools');
  assert.match(await page.textContent('#toolsGrid'),/пуст/);
  assert.equal(await page.textContent('#cntTools'),'0');
  await page.click('#tab-prompts');
  assert.match(await page.textContent('#promptState'),/нет доступных/);
  assert.equal(await page.isVisible('#promptForm'),false);
  assert.equal(await page.locator('[data-retry]').count(),0);
  state.failed.add('/api/status');
  await page.evaluate(() => loadStatus());
  assert.equal(await page.isVisible('#statusWarning'),true);
  assert.equal(await page.isDisabled('#copyUrlBtn'),true);
  state.failed.clear();
  await page.click('#retryStatus');
  await page.waitForSelector('#statusWarning',{state:'hidden'});
  assert.equal(await page.isDisabled('#copyUrlBtn'),false);
  assert.deepEqual(state.posts,[]);
});

test('the composer detects conflicting search fields, rejects missing text and offers manual copy', async t => {
  const {page,state} = await setup(t);
  await jump(page,'resume_checkpoint');
  await page.fill('[name=item]','Первая задача');
  await page.fill('[name=query]','задача');
  await page.click('#previewPrompt');
  assert.match(await page.textContent('#promptError'),/либо имя задачи/);
  assert.deepEqual(state.posts,[]);
  await page.fill('[name=item]','');
  state.reply = route => route.fulfill({json:preview(' ')});
  await page.click('#previewPrompt');
  await page.waitForSelector('#promptError:visible');
  assert.match(await page.textContent('#promptError'),/нет готового текста/);
  assert.equal(await page.isDisabled('#copyPrompt'),true);
  state.reply = route => route.fulfill({status:400,json:{error:'query: слишком длинный текст.'}});
  await page.click('#previewPrompt');
  await page.waitForSelector('[name=query][aria-invalid=true]');
  assert.equal(await active(page),'promptArg2');
  await page.fill('[name=query]','Текст');
  state.reply = route => route.fulfill({json:preview('Первый абзац.\n\nВторой абзац.')});
  await page.click('#previewPrompt');
  await page.waitForSelector('#promptPreview:visible');
  await page.evaluate(() => navigator.clipboard.writeText = async () => { throw new Error('Unavailable'); });
  await page.click('#copyPrompt');
  await page.waitForFunction(() => document.activeElement.id === 'promptPreview');
  assert.ok(await page.locator('#promptPreview').evaluate(el => el.selectionStart === 0 && el.selectionEnd === el.value.length));
  assert.deepEqual(await copies(page),[]);
});

test('P95 uses nearest rank rather than maximum for a twenty-call sample', async t => {
  const {page,state} = await setup(t);
  state.activity.push(...Array.from({length:17},(_,index) => row(index+5,'read_file',index+1)));
  await poll(page);
  assert.match(await page.textContent('#logStats'),/21 из 21.*P95: 1300 мс/);
});

const diagnostic = (row,state,reason_codes = []) => ({...row,dashboard_availability:{state,reason_codes}});
const cardByName = (page,name) => page.locator('.tool-cell[data-tool-name="' + name + '"]');

test('local catalog explains blocked and conditional tools without exposing a disabled schema', async t => {
  const unknownCode = 'DO-NOT-RENDER-<unexpected>';
  const forbidden = {name:'write_file',description:'DO-NOT-RENDER-DETAIL',
    inputSchema:{properties:{secret_arg:{type:'string'},dry_run:{type:'boolean'}}}};
  const {page,state} = await setup(t,s => {
    s.tools = [
      diagnostic(sampleTools[0],'available'),
      diagnostic(sampleTools[1],'disabled',['disabled_in_settings']),
      diagnostic(forbidden,'disabled',['safe_read_only',unknownCode,unknownCode]),
      diagnostic({name:'git_branch'},'limited',['branch_list_only']),
      diagnostic({name:'kompas_export'},'disabled',['kompas_not_built']),
      diagnostic({name:'notify'},'limited',['desktop_notification_unavailable']),
      diagnostic({name:'contradictory'},'available',['windows_required']),
      sampleTools[2],
    ];
  });
  await page.click('#tab-tools');
  await page.selectOption('#toolAvailability','disabled');
  assert.equal(await page.locator('.tool-cell').count(),3);
  assert.match(await page.textContent('#toolStats'),/3 из 8 в каталоге/);
  const write = cardByName(page,'write_file');
  await write.locator('summary').click();
  assert.match(await write.textContent(),/режим safe не разрешает/);
  assert.match(await write.textContent(),/не указал понятную причину/);
  assert.equal(await write.locator('.tool-reasons li').count(),2);
  assert.doesNotMatch(await write.textContent(),/DO-NOT-RENDER|secret_arg|dry_run/);
  assert.equal(await write.locator('.tool-fields, [data-tool-action=copy], [data-tool-action=schema]').count(),0);
  assert.match(await cardByName(page,'kompas_export').textContent(),/не содержит поддержки КОМПАС/);
  assert.match(await cardByName(page,'git_diff').textContent(),/Отключён в конфигурации/);
  await page.check('#toolDryRun');
  assert.equal(await page.locator('.tool-cell').count(),0);
  await page.click('#resetTools');
  await page.selectOption('#toolAvailability','limited');
  assert.equal(await page.locator('.tool-cell').count(),2);
  assert.match(await cardByName(page,'git_branch').textContent(),/только посмотреть список веток/);
  assert.match(await cardByName(page,'notify').textContent(),/Системные уведомления.+не поддерживаются/);
  await page.selectOption('#toolAvailability','unknown');
  assert.equal(await page.locator('.tool-cell').count(),2);
  assert.equal(await cardByName(page,'contradictory').getAttribute('data-tool-state'),'unknown');
  assert.equal(await cardByName(page,'read_document').getAttribute('data-tool-state'),'unknown');
  await jump(page,'kompas_export');
  assert.equal(await page.inputValue('#toolAvailability'),'');
  assert.equal(await page.getAttribute('.tool-cell[open]','data-tool-name'),'kompas_export');
  assert.deepEqual(state.posts,[]);
});

test('export copies only the declared input schema of known read tools, never a request envelope', async t => {
  const schema = {type:'object',properties:{path:{type:'string'},max_lines:{type:'integer',maximum:4000}},
    required:['path'],additionalProperties:false};
  const item = (name,state = 'available',readOnlyHint = true,reason_codes = []) => diagnostic({
    name,inputSchema:schema,annotations:{readOnlyHint}
  },state,reason_codes);
  const {page,state} = await setup(t,s => {
    s.tools = [
      item('read_file'),item('get_file_url'),item('notify'),item('run_command'),
      item('git_diff','available',false),item('read_document','limited',true,['safe_read_only']),
      {name:'list_directory',inputSchema:schema,annotations:{readOnlyHint:true}},
    ];
  });
  await jump(page,'read_file');
  const copy = page.locator('[data-tool-action=schema]');
  assert.equal(await copy.count(),1);
  await copy.click();
  const values = await copies(page);
  assert.equal(values.length,1);
  assert.deepEqual(JSON.parse(values[0]),schema);
  for (const name of ['get_file_url','notify','run_command','git_diff','read_document','list_directory']) {
    await jump(page,name);
    assert.equal(await copy.count(),0,name);
  }
  assert.deepEqual(state.posts,[]);
  assert.equal(state.requests.filter(p => p === '/api/tools').length,1);
});

test('tool status refresh is read-only and preserves inspection as a schema becomes unavailable', async t => {
  const {page,state} = await setup(t,s => {
    s.tools = [diagnostic(sampleTools[0],'available')];
  });
  await jump(page,'read_file');
  const tool = cardByName(page,'read_file');
  await tool.locator('[data-tool-action=copy]').focus();
  state.mode = 'developer';
  state.tools = [diagnostic({name:'read_file'},'disabled',['disabled_in_settings'])];
  await page.evaluate(() => loadStatus());
  await page.waitForSelector('[data-tool-state=disabled]');
  assert.equal(await tool.getAttribute('open'),'');
  assert.equal(await tool.locator('summary').evaluate(e => e === document.activeElement),true);
  assert.equal(await tool.locator('[data-tool-action=copy]').count(),0);

  state.tools = [diagnostic(sampleTools[0],'available')];
  await page.click('#refreshTools');
  await page.waitForSelector('[data-tool-state=available]');
  assert.equal(await tool.getAttribute('open'),'');
  assert.equal(state.requests.filter(p => p === '/api/tools').length,3);
  state.failed.add('/api/status');
  await page.evaluate(() => loadStatus());
  assert.equal(await page.isVisible('#toolSync'),true);
  assert.match(await page.textContent('#toolSync'),/последний полученный каталог/);
  state.failed.clear();
  await page.evaluate(() => loadStatus());
  await page.waitForSelector('#toolSync',{state:'hidden'});
  assert.equal(state.requests.filter(p => p === '/api/tools').length,4);
  assert.deepEqual(state.posts,[]);
});

test('a late catalog never replaces the snapshot for changed settings', async t => {
  const old = diagnostic(sampleTools[0],'available');
  const current = diagnostic({name:'read_file'},'disabled',['disabled_in_settings']);
  const {page,state} = await setup(t,s => s.tools = [old]);
  let unblock;
  const gate = new Promise(resolve => { unblock = resolve; });
  let calls = 0;
  await page.route(origin + '/api/tools',async route => {
    calls++;
    if (calls === 1) {
      await gate;
      return route.fulfill({json:[old]});
    }
    return route.fulfill({json:[current]});
  });
  try {
    await page.click('#tab-tools');
    const sent = page.waitForRequest(origin + '/api/tools');
    await page.click('#refreshTools');
    await sent;
    state.mode = 'developer';
    await page.evaluate(() => loadStatus());
    await page.waitForSelector('[data-tool-state=disabled]');
    const response = page.waitForResponse(resp => resp.url() === origin + '/api/tools');
    unblock();
    await (await response).finished();
    await page.evaluate(() => new Promise(requestAnimationFrame));
    assert.equal(await cardByName(page,'read_file').getAttribute('data-tool-state'),'disabled');
    assert.equal(await page.isDisabled('#refreshTools'),false);
    assert.equal(calls,2);
    assert.deepEqual(state.posts,[]);
  } finally { unblock(); }
});

test('sessions are queried lazily, scoped to a project, and human labels do not identify a row', async t => {
  const {page,state} = await setup(t,s => {
    s.sessions = [sampleSession(1),sampleSession(2),sampleSession(3,{
      project:'@beta',title:'Только бета',agent:'Ревьюер',role:'Вёрстка'
    })];
  });
  assert.deepEqual(state.sessionQueries,[]);
  await jump(page,'сессии');
  assert.equal(await selected(page),'tab-sessions');
  await page.waitForSelector('[data-session-id="'+testSessionId(1)+'"]');
  assert.equal(await page.inputValue('#sessionProject'),'@alpha');
  assert.equal(await page.locator('#sessionList .session-pick').count(),2);
  assert.match(await page.textContent('#sessionList'),/Астра \| КОМПАС/);
  assert.doesNotMatch(await page.textContent('#sessionList'),/Только бета|0000000000000000/);
  await page.locator('[data-session-id="'+testSessionId(2)+'"]').click();
  await page.waitForSelector('#sessionDetail:visible');
  assert.equal(await page.textContent('#sessionId'),testSessionId(2));
  assert.equal(await page.textContent('#sessionTitle'),'Проверка 2');
  assert.match(await page.textContent('#sessionFreshness'),/Список получен:.*UTC/);
  await page.selectOption('#sessionProject','@beta');
  await page.waitForSelector('[data-session-id="'+testSessionId(3)+'"]');
  assert.equal(await page.isVisible('#sessionDetail'),false);
  assert.equal(await page.inputValue('#sessionBrief'),'');
  assert.equal(await page.textContent('#sessionGoal'),'');
  assert.match(await page.textContent('#sessionList'),/Только бета/);
  assert.doesNotMatch(await page.textContent('#sessionList'),/Проверка 2/);
  await page.fill('#sessionFilter',testSessionId(2));
  await page.click('#openSessionId');
  await page.waitForFunction(() => document.getElementById('sessionPlaceholder').textContent.includes('нет в выбранном проекте'));
  assert.equal(await page.isVisible('#sessionDetail'),false);
  assert.deepEqual(state.sessionQueries.map(q => [q.project,q.id ?? null]),[
    ['@alpha',null],['@alpha',testSessionId(2)],['@beta',null],['@beta',testSessionId(2)]
  ]);
  assert.deepEqual(state.posts,[]);
});

test('session create validates UTF-8 fields and explicit copy returns only the selected manual brief', async t => {
  const {page,state} = await setup(t);
  await page.click('#tab-sessions');
  await page.waitForFunction(() => !document.getElementById('newSession').disabled);
  assert.match(await page.textContent('#sessionList'),/ещё нет сессий/);
  await page.click('#newSession');
  await page.click('#createSession');
  assert.match(await page.textContent('#sessionCreateError'),/Название/);
  assert.deepEqual(state.posts,[]);
  const form = page.locator('#sessionCreateForm');
  await form.locator('[name=title]').fill('Проверить <лист>');
  await form.locator('[name=agent]').fill('А'.repeat(60));
  await form.locator('[name=role]').fill('КОМПАС');
  await form.locator('[name=goal]').fill('Проверить позиции.\nСверить рамку.');
  await page.click('#createSession');
  assert.match(await page.textContent('#sessionCreateError'),/до 80 байт UTF-8/);
  assert.deepEqual(state.posts,[]);
  await form.locator('[name=agent]').fill('Астра');
  await page.click('#createSession');
  await page.waitForSelector('#sessionDetail:visible');
  assert.equal(await page.textContent('#sessionTitle'),'Проверить <лист>');
  assert.equal(await page.textContent('#sessionIdentity'),'Астра | КОМПАС');
  assert.equal(await page.textContent('#sessionGoal'),'Проверить позиции.\nСверить рамку.');
  assert.equal(await page.locator('#sessionTitle *').count(),0);
  assert.match(await page.textContent('#sessionEvents'),/Создана/);
  assert.deepEqual(state.posts,[['/api/sessions',{project:'@alpha',title:'Проверить <лист>',agent:'Астра',role:'КОМПАС',
    goal:'Проверить позиции.\nСверить рамку.'}]]);
  assert.deepEqual(await copies(page),[]);
  await page.click('#copySessionId');
  await page.click('#sessionResume summary');
  const brief = await page.inputValue('#sessionBrief');
  assert.match(brief,/Ручная сводка/);
  assert.match(brief,/@alpha/);
  assert.match(brief,/КОМПАС/);
  await page.click('#copySessionBrief');
  assert.deepEqual(await copies(page),[state.sessions[0].id,brief]);
  assert.deepEqual(await page.evaluate(() => Object.keys(localStorage)),[]);
  assert.equal(state.posts.length,1);
});

test('session updates keep honest manual counts, require revision and confirm archive', async t => {
  const {page,state} = await setup(t,s => {
    s.sessions = [sampleSession(1,{reported_counts:{files_reviewed:2}})];
  });
  await page.click('#tab-sessions');
  await page.click('[data-session-id="'+testSessionId(1)+'"]');
  await page.click('#saveSessionMilestone');
  assert.match(await page.textContent('#sessionUpdateError'),/Отметка/);
  assert.deepEqual(state.posts,[]);
  await page.fill('#sessionNote','Сверка выполнена <на копии>');
  await page.click('#sessionCountInputs summary');
  await page.fill('#sessionUpdateForm [name=checks_run]','0');
  await page.click('#saveSessionMilestone');
  await page.waitForFunction(() => document.getElementById('sessionUpdated').textContent.includes('Ревизия 2'));
  assert.deepEqual(state.posts[0],['/api/sessions/update',{
    project:'@alpha',id:testSessionId(1),expected_revision:1,kind:'milestone',
    note:'Сверка выполнена <на копии>',reported_counts:{files_reviewed:2,checks_run:0}
  }]);
  assert.match(await page.textContent('#sessionCounts'),/Ручные счётчики/);
  assert.match(await page.textContent('#sessionCounts'),/Проверок проведено: 0/);
  assert.match(await page.textContent('#sessionEvents'),/Сверка выполнена <на копии>/);
  await page.click('#completeSession');
  await page.waitForFunction(() => document.getElementById('sessionState').textContent === 'Завершена');
  assert.deepEqual(state.posts[1][1],{project:'@alpha',id:testSessionId(1),expected_revision:2,kind:'complete'});
  await page.click('#archiveSession');
  assert.match(await page.textContent('#archiveSession'),/Подтвердите/);
  assert.equal(state.posts.length,2);
  assert.equal(await page.isVisible('#saveSessionMilestone'),false);
  await page.click('#archiveSession');
  await page.waitForFunction(() => document.getElementById('sessionState').textContent === 'В архиве');
  assert.deepEqual(state.posts[2][1],{project:'@alpha',id:testSessionId(1),expected_revision:3,kind:'archive'});
  assert.equal(await page.isVisible('#sessionUpdateForm'),false);
  assert.deepEqual(state.posts.map(([endpoint]) => endpoint),Array(3).fill('/api/sessions/update'));
});

test('revision conflict keeps the unsent note until an explicit refresh and resend', async t => {
  const {page,state} = await setup(t,s => s.sessions = [sampleSession(1)]);
  await page.click('#tab-sessions');
  await page.click('[data-session-id="'+testSessionId(1)+'"]');
  await page.fill('#sessionNote','Локальный черновик');
  state.sessions[0].revision = 2;
  state.sessions[0].events.push({revision:2,kind:'milestone',at_ms:Date.now(),note:'Другая отметка'});
  await page.click('#saveSessionMilestone');
  await page.waitForSelector('#sessionDetailWarning:visible');
  assert.equal(await page.inputValue('#sessionNote'),'Локальный черновик');
  assert.equal(await page.isDisabled('#saveSessionMilestone'),true);
  assert.equal(await page.isDisabled('#copySessionBrief'),true);
  assert.equal(state.posts.length,1);
  await page.click('#refreshSessions');
  await page.waitForFunction(() => document.getElementById('sessionUpdated').textContent.includes('Ревизия 2'));
  assert.equal(await page.inputValue('#sessionNote'),'Локальный черновик');
  assert.equal(await page.isDisabled('#saveSessionMilestone'),false);
  assert.equal(state.posts.length,1);
  await page.click('#saveSessionMilestone');
  await page.waitForFunction(() => document.getElementById('sessionUpdated').textContent.includes('Ревизия 3'));
  assert.deepEqual(state.posts.map(([,body]) => body.expected_revision),[1,2]);
});

test('session filtering, scoped ID restoration and paging preserve exact manual metadata', async t => {
  const now = Date.now();
  const {page,state} = await setup(t,s => {
    s.sessions = Array.from({length:22},(_,index) => sampleSession(index+1,{
      agent:index % 2 ? 'Астра' : 'Ревьюер',updated_ms:now-index*12*3600000
    }));
    s.sessions[1].status = 'complete';
  });
  await page.click('#tab-sessions');
  await page.waitForSelector('.session-pick');
  assert.equal(await page.locator('.session-pick').count(),20);
  await page.selectOption('#sessionAgent','Астра');
  await page.selectOption('#sessionStatus','complete');
  await page.waitForSelector('[data-session-id="'+testSessionId(2)+'"]');
  await page.selectOption('#sessionDate','1');
  assert.equal(await page.locator('.session-pick').count(),1);
  assert.match(await page.textContent('#sessionList'),/Проверка 2/);
  await page.selectOption('#sessionAgent','');
  await page.selectOption('#sessionStatus','');
  await page.selectOption('#sessionDate','');
  await page.waitForFunction(() => document.getElementById('sessionStats').textContent.includes('Сессий в проекте: 22'));
  await page.click('#sessionIdBox summary');
  await page.fill('#sessionExactId',testSessionId(22));
  await page.press('#sessionExactId','Enter');
  await page.waitForSelector('#sessionDetail:visible');
  assert.equal(await page.textContent('#sessionId'),testSessionId(22));
  assert.equal(await page.textContent('#sessionTitle'),'Проверка 22');
  await page.click('#moreSessions');
  const opened = page.locator('[data-session-id="'+testSessionId(22)+'"]');
  await opened.waitFor();
  assert.equal(await opened.getAttribute('aria-pressed'),'true');
  assert.equal(await page.locator('.session-pick').count(),22);
  assert.equal(await page.isVisible('#moreSessions'),false);
  assert.deepEqual(state.posts,[]);
});

test('late session detail cannot leak across projects and failed read is recoverable', async t => {
  const {page,state} = await setup(t,s => {
    s.sessions = [sampleSession(1,{goal:'Внутренний текст альфа'}),sampleSession(2,{project:'@beta',goal:'Внутренний текст бета'})];
  });
  let unblock;
  const gate = new Promise(resolve => { unblock = resolve; });
  const held = origin + '/api/sessions?project=%40alpha&id=' + testSessionId(1);
  await page.route(held, async route => {
    await gate;
    return route.fallback();
  });
  try {
    await page.click('#tab-sessions');
    const sent = page.waitForRequest(held);
    await page.click('[data-session-id="'+testSessionId(1)+'"]');
    await sent;
    await page.selectOption('#sessionProject','@beta');
    await page.click('[data-session-id="'+testSessionId(2)+'"]');
    await page.waitForSelector('#sessionDetail:visible');
    assert.equal(await page.textContent('#sessionGoal'),'Внутренний текст бета');
    const done = page.waitForResponse(held);
    unblock();
    await (await done).finished();
    await page.evaluate(() => new Promise(requestAnimationFrame));
    assert.equal(await page.textContent('#sessionGoal'),'Внутренний текст бета');
    assert.doesNotMatch(await page.inputValue('#sessionBrief'),/текст альфа/);
    state.failed.add('/api/sessions');
    await page.click('#refreshSessions');
    await page.waitForSelector('#sessionDetailWarning:visible');
    await page.waitForFunction(() => document.getElementById('sessionFreshness').textContent.includes('устаревшим'));
    assert.equal(await page.isDisabled('#newSession'),true);
    state.failed.clear();
    await page.click('#refreshSessions');
    await page.waitForSelector('#sessionDetailWarning',{state:'hidden'});
    assert.equal(await page.isDisabled('#saveSessionMilestone'),false);
    assert.deepEqual(state.posts,[]);
  } finally { unblock(); }
});

test('rebound aliases clear previous-project details and disconnected sessions refresh when next opened', async t => {
  const {page,state} = await setup(t,s => s.sessions = [sampleSession(1,{goal:'Старая цель'})]);
  await page.click('#tab-sessions');
  await page.click('[data-session-id="'+testSessionId(1)+'"]');
  await page.fill('#sessionNote','Ещё не сохранено');
  await page.click('#tab-logs');
  state.failed.add('/api/status');
  await page.evaluate(() => loadStatus());
  state.failed.clear();
  await page.evaluate(() => loadStatus());
  assert.equal(state.sessionQueries.filter(p => p.id).length,1);
  await page.click('#tab-sessions');
  await page.waitForFunction(() => !document.getElementById('saveSessionMilestone').disabled);
  assert.equal(state.sessionQueries.filter(p => p.id).length,2);
  assert.equal(await page.inputValue('#sessionNote'),'Ещё не сохранено');
  state.workspaces[0].path = 'C:\\DifferentProject';
  state.sessions = [sampleSession(2,{goal:'Новая цель'})];
  await page.evaluate(() => loadStatus());
  await page.waitForSelector('[data-session-id="'+testSessionId(2)+'"]');
  assert.equal(await page.inputValue('#sessionProject'),'@alpha');
  assert.equal(await page.isVisible('#sessionDetail'),false);
  assert.equal(await page.textContent('#sessionGoal'),'');
  assert.equal(await page.textContent('#sessionEvents'),'');
  assert.equal(await page.inputValue('#sessionBrief'),'');
  assert.equal(await page.inputValue('#sessionNote'),'');
  assert.deepEqual(state.posts,[]);
});

function readCounts(tool,started,succeeded,failed,tool_elapsed_ms = 0) {
  return {tool,started,succeeded,failed,unsettled:started-succeeded-failed,tool_elapsed_ms};
}
function observedFixture(tools, at = Date.now()) {
  const sums = Object.fromEntries(['started','succeeded','failed','unsettled','tool_elapsed_ms']
    .map(key => [key,tools.reduce((sum,row) => sum + row[key],0)]));
  return {source:'bound_stdio',updated_ms:at,tools,...sums};
}
async function inspectSession(page,n) {
  await page.click('[data-session-id="'+testSessionId(n)+'"]');
  await page.waitForFunction(id => document.getElementById('sessionId').textContent === id,testSessionId(n));
}
test('observed totals show only bound local reads and keep manual data/copy separate', async t => {
  const {page,state} = await setup(t,s => {
    s.sessions = [sampleSession(1,{reported_counts:{files_reviewed:18,checks_run:3},observed_unavailable:false,
      observed_reads:observedFixture([
        readCounts('read_file',3,2,1,86),
        readCounts('search_code',2,2,0),
        readCounts('read_document',2,0,0)
      ])})];
  });
  await page.click('#tab-sessions');
  await inspectSession(page,1);
  assert.equal(await page.getAttribute('#sessionObserved','open'),null);
  assert.match(await page.textContent('#sessionCounts'),/Ручные счётчики.*Файлов просмотрено: 18/);
  assert.match(await page.textContent('#sessionObservedLabel'),/Принято: 7/);
  await page.click('#sessionObserved summary');
  const metrics = await page.locator('#sessionObservedTotals dd').allTextContents();
  assert.deepEqual(metrics,['7','4','1','2','86 мс']);
  assert.match(await page.textContent('#sessionObserved'),/не время работы агента/);
  assert.match(await page.textContent('#sessionObservedState'),/результат не записан.+не признак того, что вызов ещё выполняется/);
  assert.match(await page.textContent('#sessionObservedMeta'),/Последняя запись моста:.*UTC/);
  const toolRows = await page.locator('#sessionObservedTools li').allTextContents();
  assert.match(toolRows[1],/search_code[\s\S]+Сумма: 0 мс/);
  assert.match(toolRows[2],/read_document[\s\S]+Без исхода: 2[\s\S]+Сумма: —/);
  await page.click('#sessionResume summary');
  const brief = await page.inputValue('#sessionBrief');
  assert.match(brief,/Ручная сводка/);
  assert.doesNotMatch(brief,/bound_stdio|read_file|search_code|tool_elapsed/);
  await page.click('#copySessionBrief');
  assert.deepEqual(await copies(page),[brief]);
  assert.deepEqual(state.posts,[]);
});

test('missing, corrupt and unreadable observed metrics never render fabricated zero totals', async t => {
  const {page,state} = await setup(t,s => {
    const data = observedFixture([readCounts('read_file',1,1,0)]);
    s.sessions = [
      sampleSession(1,{observed_reads:null,observed_unavailable:false}),
      sampleSession(2,{observed_reads:null,observed_unavailable:true}),
      sampleSession(3,{observed_reads:{...data,source:'unverified'},observed_unavailable:false}),
      sampleSession(4,{observed_reads:{...data,started:5},observed_unavailable:false}),
      sampleSession(5,{observed_reads:observedFixture([readCounts('future_tool',1,1,0)]),observed_unavailable:false}),
      sampleSession(6),
      sampleSession(7,{status:'archived',observed_reads:null,observed_unavailable:false}),
    ];
  });
  await page.click('#tab-sessions');
  await inspectSession(page,1);
  await page.click('#sessionObserved summary');
  assert.match(await page.textContent('#sessionObservedState'),/Нет сохранённых/);
  assert.equal(await page.isVisible('#sessionObservedSetup'),true);
  assert.equal(await page.isVisible('#sessionObservedTotals'),false);
  for (const id of [2,3,4,5]) {
    await inspectSession(page,id);
    assert.equal(await page.getAttribute('#sessionObserved','open'),null);
    assert.match(await page.textContent('#sessionObservedState'),/Числа неизвестны/);
    assert.equal(await page.locator('#sessionObservedTotals dd').count(),0);
    assert.equal(await page.locator('#sessionObservedTools li').count(),0);
  }
  await inspectSession(page,6);
  assert.equal(await page.isVisible('#sessionObserved'),false);
  await inspectSession(page,7);
  await page.click('#sessionObserved summary');
  assert.equal(await page.isVisible('#sessionObservedSetup'),false);
  assert.deepEqual(state.posts,[]);
});

test('observed read refresh does not change manual revision and leaving scope clears all metrics', async t => {
  const {page,state} = await setup(t,s => {
    s.sessions = [
      sampleSession(1,{observed_reads:observedFixture([readCounts('read_file',1,0,0)]),observed_unavailable:false}),
      sampleSession(2,{project:'@beta',observed_reads:null,observed_unavailable:false})
    ];
  });
  await page.click('#tab-sessions');
  await inspectSession(page,1);
  await page.click('#sessionObserved summary');
  assert.deepEqual(await page.locator('#sessionObservedTotals dd').allTextContents(),['1','0','0','1','—']);
  await page.fill('#sessionNote','Ручной черновик');
  state.sessions[0].observed_reads = observedFixture([readCounts('read_file',4,3,1,101)]);
  await page.click('#refreshSessions');
  await page.waitForFunction(() => document.getElementById('sessionObservedLabel').textContent.includes('4'));
  assert.equal(await page.getAttribute('#sessionObserved','open'),'');
  assert.deepEqual(await page.locator('#sessionObservedTotals dd').allTextContents(),['4','3','1','0','101 мс']);
  assert.match(await page.textContent('#sessionUpdated'),/Ревизия 1/);
  assert.equal(await page.inputValue('#sessionNote'),'Ручной черновик');
  state.failed.add('/api/sessions');
  await page.click('#refreshSessions');
  await page.waitForFunction(() => document.getElementById('sessionObservedState').textContent.includes('последнего чтения записи'));
  assert.equal(await page.isDisabled('#copySessionBrief'),true);
  state.failed.clear();
  await page.selectOption('#sessionProject','@beta');
  await inspectSession(page,2);
  assert.equal(await page.locator('#sessionObservedTotals dd').count(),0);
  assert.equal(await page.textContent('#sessionObservedTools'),'');
  assert.doesNotMatch(await page.textContent('#sessionDetail'),/101 мс|read_file/);
  assert.deepEqual(state.posts,[]);
});

const openEvidence = async page => {
  await page.waitForSelector('#sessionEvidence:visible');
  await page.click('#sessionEvidence summary');
};
function evidenceAction(page,action,id) {
  return page.locator('[data-evidence-action="'+action+'"][data-evidence-id="'+id+'"]');
}
test('evidence linking is an explicit choice of one project-relative file and keeps manual drafts', async t => {
  const {page,state} = await setup(t,s => s.sessions = [evidenceSession(1)]);
  await page.click('#tab-sessions');
  await inspectSession(page,1);
  assert.deepEqual(state.posts,[]);
  await page.fill('#sessionNote','Ручная заметка в работе');
  await openEvidence(page);
  assert.match(await page.textContent('#sessionEvidenceState'),/пока нет/);
  const input = page.locator('#sessionEvidencePath');
  for (const bad of ['C:\\Project\\private.txt','../private.txt','@beta/notes.txt','docs//notes.txt']) {
    await input.fill(bad);
    await page.click('#saveSessionEvidence');
    assert.equal(await input.getAttribute('aria-invalid'),'true');
  }
  assert.deepEqual(state.posts,[]);
  await input.fill('docs\\сверка.txt');
  assert.deepEqual(state.posts,[]);
  await page.click('#saveSessionEvidence');
  await page.waitForSelector('#sessionEvidenceList .evidence-row');
  assert.deepEqual(state.posts,[['/api/sessions/evidence',{
    project:'@alpha',id:testSessionId(1),expected_evidence_revision:0,action:'link',path:'docs/сверка.txt'
  }]]);
  assert.match(await page.textContent('#sessionEvidenceList'),/docs\/сверка\.txt/);
  assert.match(await page.textContent('.evidence-status'),/Снимок сохранён/);
  assert.equal(await page.inputValue('#sessionNote'),'Ручная заметка в работе');
  assert.match(await page.textContent('#sessionUpdated'),/Ревизия 1/);
  assert.doesNotMatch(await page.inputValue('#sessionBrief'),/сверка\.txt/);
  assert.deepEqual(await copies(page),[]);
});

test('one recheck records an as-of result without replacing the baseline or reading other rows', async t => {
  const a = evidenceItem(21,'lib/model.py',{fingerprint:'DO-NOT-RENDER-DIGEST'});
  const b = evidenceItem(22,'notes/outline.txt');
  const baseline = a.linked_ms;
  const {page,state} = await setup(t,s => s.sessions = [evidenceSession(1,[a,b])]);
  await page.click('#tab-sessions');
  await inspectSession(page,1);
  await openEvidence(page);
  assert.doesNotMatch(await page.textContent('#sessionEvidence'),/DO-NOT-RENDER-DIGEST/);
  assert.match(await page.textContent('#sessionEvidence'),/не показывает, кто их редактировал/);
  assert.equal(await page.getByRole('button',{name:'Проверить все'}).count(),0);
  state.evidenceOutcomes.set(a.id,'changed');
  await evidenceAction(page,'recheck',a.id).click();
  await page.waitForFunction(id => document.querySelector('[data-evidence-ref="'+id+'"] .evidence-status')?.textContent === 'Изменился',a.id);
  assert.deepEqual(state.posts[0],['/api/sessions/evidence',{
    project:'@alpha',id:testSessionId(1),expected_evidence_revision:2,action:'recheck',evidence_id:a.id
  }]);
  assert.equal(a.linked_ms,baseline);
  assert.equal(b.checked_ms,b.linked_ms);
  assert.match(await page.textContent('[data-evidence-ref="'+a.id+'"] .evidence-times'),/Последняя сверка:.*UTC/);
  assert.match(await page.textContent('[data-evidence-ref="'+b.id+'"] .evidence-status'),/Снимок сохранён/);
  state.evidenceOutcomes.set(a.id,'unavailable');
  await evidenceAction(page,'recheck',a.id).click();
  await page.waitForFunction(id => document.querySelector('[data-evidence-ref="'+id+'"] .evidence-status')?.textContent === 'Не удалось проверить',a.id);
  assert.equal(a.linked_ms,baseline);
  assert.equal(state.posts[1][1].expected_evidence_revision,3);
  assert.equal(state.posts[1][1].evidence_id,a.id);
});

test('unlink needs a second click and completed or archived sessions cannot change the list', async t => {
  const a = evidenceItem(32,'lib/a.rs');
  const b = evidenceItem(33,'lib/b.rs');
  const c = evidenceItem(34,'lib/c.rs');
  const {page,state} = await setup(t,s => {
    s.sessions = [evidenceSession(1,[a]),evidenceSession(2,[b],{status:'complete'}),
      evidenceSession(3,[c],{status:'archived'})];
  });
  await page.click('#tab-sessions');
  await inspectSession(page,1);
  await openEvidence(page);
  await evidenceAction(page,'unlink',a.id).click();
  assert.match(await evidenceAction(page,'unlink',a.id).textContent(),/Подтвердите/);
  assert.deepEqual(state.posts,[]);
  await evidenceAction(page,'unlink',a.id).click();
  await page.waitForFunction(() => document.getElementById('sessionEvidenceState').textContent.includes('пока нет'));
  assert.deepEqual(state.posts[0],['/api/sessions/evidence',{
    project:'@alpha',id:testSessionId(1),expected_evidence_revision:1,action:'unlink',evidence_id:a.id
  }]);
  assert.equal(await page.locator('.evidence-row').count(),0);
  await inspectSession(page,2);
  await openEvidence(page);
  assert.equal(await page.isVisible('#sessionEvidenceForm'),false);
  assert.equal(await evidenceAction(page,'unlink',b.id).count(),0);
  await evidenceAction(page,'recheck',b.id).click();
  await page.waitForFunction(id => document.querySelector('[data-evidence-ref="'+id+'"] .evidence-status')?.textContent === 'Совпал',b.id);
  assert.equal(state.posts[1][1].id,testSessionId(2));
  await inspectSession(page,3);
  await openEvidence(page);
  assert.equal(await page.isVisible('#sessionEvidenceForm'),false);
  assert.equal(await evidenceAction(page,'recheck',c.id).count(),0);
  assert.equal(await evidenceAction(page,'unlink',c.id).count(),0);
  assert.match(await page.textContent('#sessionEvidenceState'),/Архивная сессия/);
  assert.equal(state.posts.length,2);
});

test('evidence CAS conflict requires refresh and refuses unscoped or unreadable records', async t => {
  const a = evidenceItem(41,'docs/current.txt');
  const {page,state} = await setup(t,s => {
    s.sessions = [
      evidenceSession(1,[a]),
      evidenceSession(2,[evidenceItem(42,'../another-project/secret.txt')]),
      evidenceSession(3,[],{evidence_unavailable:true,linked_evidence:null}),
    ];
  });
  await page.click('#tab-sessions');
  await inspectSession(page,1);
  await openEvidence(page);
  await page.fill('#sessionEvidencePath','docs/new.txt');
  state.sessions[0].evidence_revision++;
  await evidenceAction(page,'recheck',a.id).click();
  await page.waitForSelector('#sessionEvidenceError:visible');
  assert.match(await page.textContent('#sessionEvidenceError'),/Обновите сессию/);
  assert.equal(await evidenceAction(page,'recheck',a.id).isDisabled(),true);
  assert.equal(await page.isDisabled('#saveSessionMilestone'),false);
  assert.equal(await page.inputValue('#sessionEvidencePath'),'docs/new.txt');
  assert.equal(state.posts.length,1);
  await page.click('#refreshSessions');
  await page.waitForFunction(() => {
    const button = document.querySelector('[data-evidence-action=recheck]');
    return !!button && !button.disabled;
  });
  assert.equal(await page.inputValue('#sessionEvidencePath'),'docs/new.txt');
  assert.equal(state.posts.length,1);
  await evidenceAction(page,'recheck',a.id).click();
  await page.waitForFunction(() => document.querySelector('.evidence-status')?.textContent === 'Совпал');
  assert.equal(state.posts[1][1].expected_evidence_revision,2);
  await inspectSession(page,2);
  await openEvidence(page);
  assert.match(await page.textContent('#sessionEvidenceState'),/недоступен/);
  assert.doesNotMatch(await page.textContent('#sessionDetail'),/another-project|secret\.txt|current\.txt/);
  assert.equal(await page.isVisible('#sessionEvidenceForm'),false);
  await inspectSession(page,3);
  await openEvidence(page);
  assert.match(await page.textContent('#sessionEvidenceState'),/Нельзя определить/);
  assert.equal(await page.locator('.evidence-row').count(),0);
  assert.equal(state.posts.length,2);
});

test('a late successful evidence mutation cannot repopulate a rebound project alias', async t => {
  const {page,state} = await setup(t,s => s.sessions = [evidenceSession(1)]);
  const result = evidenceSession(1,[evidenceItem(51,'docs/only-old-project.md')]);
  const endpoint = origin + '/api/sessions/evidence';
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  let calls = 0;
  await page.route(endpoint, async route => {
    calls++;
    assert.equal(route.request().method(),'POST');
    await gate;
    return route.fulfill({json:result});
  });
  try {
    await page.click('#tab-sessions');
    await inspectSession(page,1);
    await openEvidence(page);
    await page.fill('#sessionEvidencePath','docs/only-old-project.md');
    const sent = page.waitForRequest(endpoint);
    await page.click('#saveSessionEvidence');
    await sent;
    state.workspaces[0].path = 'C:\\NewProject';
    state.sessions = [evidenceSession(2,[])];
    await page.evaluate(() => loadStatus());
    assert.equal(await page.isVisible('#sessionDetail'),false);
    release();
    await page.waitForSelector('[data-session-id="'+testSessionId(2)+'"]');
    assert.doesNotMatch(await page.textContent('#sessionDetail'),/only-old-project/);
    await inspectSession(page,2);
    await openEvidence(page);
    assert.equal(await page.locator('.evidence-row').count(),0);
    assert.equal(await page.inputValue('#sessionEvidencePath'),'');
    assert.equal(calls,1);
  } finally { release(); }
});

async function searchSessions(page,query) {
  await page.fill('#sessionFilter',query);
  await page.press('#sessionFilter','Enter');
}
async function waitForMatches(page,total) {
  await page.waitForFunction(count =>
    document.getElementById('sessionStats').textContent.includes('Совпадений: '+count) &&
    document.getElementById('sessionList').getAttribute('aria-busy') === 'false',total);
}
test('server search reaches older matching labels and never chooses an ambiguous or single result', async t => {
  const now = Date.now();
  const {page,state} = await setup(t,s => {
    s.sessions = Array.from({length:26},(_,i) => sampleSession(i+1,{
      agent:'Редактор',role:'Вёрстка',updated_ms:now-i*60000
    }));
    s.sessions.push(
      sampleSession(31,{title:'Проверить лист',updated_ms:now-80*60000}),
      sampleSession(32,{title:'Проверить лист',updated_ms:now-80*60000}),
      sampleSession(33,{title:'Одна особая задача',updated_ms:now-90*60000}),
      sampleSession(34,{project:'@beta',title:'Не из альфы',updated_ms:now})
    );
  });
  await page.click('#tab-sessions');
  await page.waitForSelector('.session-pick');
  assert.equal(await page.locator('.session-pick').count(),20);
  assert.equal(await page.locator('[data-session-id="'+testSessionId(31)+'"]').count(),0);
  await searchSessions(page,'аст | комп');
  await waitForMatches(page,3);
  assert.equal(await page.isVisible('#sessionDetail'),false);
  assert.equal(state.sessionQueries.filter(q => q.id).length,0);
  for (const id of [31,32]) {
    const row = page.locator('[data-session-id="'+testSessionId(id)+'"]');
    assert.match(await row.textContent(),/Астра \| КОМПАС/);
    assert.match(await row.textContent(),new RegExp(testSessionId(id).slice(-8)));
    assert.equal(await row.getAttribute('aria-pressed'),'false');
  }
  assert.doesNotMatch(await page.textContent('#sessionList'),/Не из альфы/);
  const first = page.locator('.session-pick').first();
  await first.focus();
  await page.keyboard.press('ArrowDown');
  assert.ok(await page.locator('.session-pick').nth(1).evaluate(el => el === document.activeElement));
  await page.keyboard.press('Enter');
  await page.waitForSelector('#sessionDetail:visible');
  const opened = await page.textContent('#sessionId');
  assert.equal(opened,await page.locator('.session-pick').nth(1).getAttribute('data-session-id'));
  assert.equal(state.sessionQueries.filter(q => q.id).length,1);
  await searchSessions(page,'Одна особая');
  await waitForMatches(page,1);
  assert.equal(state.sessionQueries.filter(q => q.id).length,1);
  assert.equal(await page.textContent('#sessionId'),opened);
  assert.equal(await page.isVisible('#sessionOpenedElsewhere'),true);
  assert.deepEqual(await copies(page),[]);
  assert.deepEqual(state.posts,[]);
});

test('server status and query are stable across paging and clear returns to the first general page', async t => {
  const ms = Date.now();
  const {page,state} = await setup(t,s => {
    s.sessions = [
      ...Array.from({length:24},(_,i) => sampleSession(i+1,{
        status:'complete',updated_ms:ms-i*2000
      })),
      ...Array.from({length:5},(_,i) => sampleSession(40+i,{status:'active',updated_ms:ms+i*2000})),
    ];
  });
  await page.click('#tab-sessions');
  await page.waitForSelector('.session-pick');
  await searchSessions(page,'КОМПАС');
  await waitForMatches(page,29);
  await page.selectOption('#sessionStatus','complete');
  await waitForMatches(page,24);
  assert.equal(await page.locator('.session-pick').count(),20);
  assert.match(await page.textContent('#sessionStats'),/Совпадений: 24.*Загружено: 20/);
  await page.click('#moreSessions');
  await page.waitForFunction(() => document.querySelectorAll('.session-pick').length === 24);
  const calls = state.sessionQueries.filter(q => q.status === 'complete');
  assert.deepEqual(calls.map(q => [q.project,q.query,q.offset]),[
    ['@alpha','КОМПАС','0'],['@alpha','КОМПАС','20']
  ]);
  assert.equal(await page.isVisible('#moreSessions'),false);
  await page.click('#clearSessionSearch');
  await page.waitForFunction(() => document.getElementById('sessionStats').textContent.includes('Сессий в проекте: 29'));
  assert.equal(await page.inputValue('#sessionFilter'),'');
  assert.equal(await page.inputValue('#sessionStatus'),'');
  assert.equal(await page.locator('.session-pick').count(),20);
  assert.deepEqual(state.sessionQueries.at(-1),{project:'@alpha',limit:'20',offset:'0'});
  assert.deepEqual(state.posts,[]);
});

test('typing is debounced, exact ID and invalid UTF-8 length never become human queries', async t => {
  const {page,state} = await setup(t,s => s.sessions = [sampleSession(1),sampleSession(2,{agent:'Нина'})]);
  await page.click('#tab-sessions');
  await page.waitForSelector('.session-pick');
  await page.evaluate(() => {
    const input = document.getElementById('sessionFilter');
    for (const draft of ['К','КО','КОМПАС']) {
      input.value = draft;
      input.dispatchEvent(new Event('input',{bubbles:true}));
    }
  });
  await waitForMatches(page,2);
  assert.deepEqual(state.sessionQueries.filter(q => q.query).map(q => q.query),['КОМПАС']);
  await page.fill('#sessionFilter','я'.repeat(65));
  assert.equal(await page.getAttribute('#sessionFilter','aria-invalid'),'true');
  assert.match(await page.textContent('#sessionSearchError'),/128 байт/);
  assert.equal(state.sessionQueries.filter(q => q.query).length,1);
  await page.fill('#sessionFilter',testSessionId(2));
  assert.equal(await page.inputValue('#sessionExactId'),testSessionId(2));
  assert.equal(await page.isVisible('#openSessionId'),true);
  assert.equal(state.sessionQueries.filter(q => q.id).length,0);
  await page.click('#openSessionId');
  await page.waitForSelector('#sessionDetail:visible');
  assert.deepEqual(state.sessionQueries.filter(q => q.id),[{project:'@alpha',id:testSessionId(2)}]);
  assert.equal(state.sessionQueries.filter(q => q.query).length,1);
  assert.deepEqual(await page.evaluate(() => Object.keys(localStorage)),[]);
  assert.deepEqual(state.posts,[]);
});

test('a late list for an older query or another project cannot replace current results', async t => {
  const {page,state} = await setup(t,s => {
    s.sessions = [sampleSession(1,{title:'Старый запрос'}),sampleSession(2,{title:'Верный результат'}),
      sampleSession(3,{project:'@beta',title:'Только бета'})];
  });
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  const held = url => url.pathname === '/api/sessions' && url.searchParams.get('query') === 'Старый';
  await page.route(held, async route => {
    await gate;
    // Chromium may have cancelled the request; an already running server
    // response must be harmless in either case.
    await route.fallback().catch(() => {});
  });
  try {
    await page.click('#tab-sessions');
    await page.waitForSelector('.session-pick');
    const sent = page.waitForRequest(req => held(new URL(req.url())));
    await searchSessions(page,'Старый');
    await sent;
    await searchSessions(page,'Верный');
    await waitForMatches(page,1);
    assert.match(await page.textContent('#sessionList'),/Верный результат/);
    release();
    await page.evaluate(() => new Promise(requestAnimationFrame));
    assert.doesNotMatch(await page.textContent('#sessionList'),/Старый запрос/);
    await page.evaluate(() => {
      const search = document.getElementById('sessionFilter');
      search.value = 'не переносить';
      search.dispatchEvent(new Event('input',{bubbles:true}));
      const project = document.getElementById('sessionProject');
      project.value = '@beta';
      project.dispatchEvent(new Event('change',{bubbles:true}));
    });
    await page.waitForSelector('[data-session-id="'+testSessionId(3)+'"]');
    assert.equal(await page.inputValue('#sessionFilter'),'');
    assert.match(await page.textContent('#sessionList'),/Только бета/);
    assert.ok(!state.sessionQueries.some(q => q.project === '@beta' && q.query));
    assert.ok(!state.sessionQueries.some(q => q.query === 'не переносить'));
    assert.equal(await page.isVisible('#sessionDetail'),false);
    assert.deepEqual(state.posts,[]);
  } finally { release(); }
});

test('the console fits narrow and wide layouts in either theme', async t => {
  const {page} = await setup(t, s => {
    s.workspaces[0].path = 'C:\\' + 'LongPath'.repeat(22);
    s.prompts = [...samplePrompts,
      {name:'review_document',title:'Проверка документа',arguments:[arg('path',true),arg('pages'),arg('focus')]},
      {name:'trace_symbol',title:'Где используется символ',arguments:[arg('definition_path',true),arg('symbol',true),arg('scan_root',true)]}
    ];
  });
  for (const width of [320,360,390,641,768,980,1280]) {
    await page.setViewportSize({width,height:820});
    await page.click('#themeBtn');
    for (const tab of ['logs','tools','prompts','sessions','changes','procs']) {
      await page.click('#tab-' + tab);
      const overflow = await page.evaluate(() => {
        const keep = 'main, header, .topbar-inner, .console-tools, .ws-row, .hero, .tool-cell, .tab-panel.active, .prompt-editor, .prompt-pick, .ws-acts, .session-filters, .session-id-box, .session-pick, .session-main, input, select, textarea, .btn, .tab';
        return [...document.querySelectorAll(keep)].filter(el => {
          const rect = el.getBoundingClientRect();
          return rect.width && (rect.left < -1 || rect.right > innerWidth + 1);
        }).map(el => el.id || el.className);
      });
      assert.deepEqual(overflow,[],`Offscreen controls at ${width}px / ${tab}`);
      if (tab === 'tools') {
        await page.selectOption('#toolAvailability','available');
        assert.equal(await page.isVisible('#resetTools'),true);
        await page.click('#resetTools');
      }
    }
    await page.click('#tab-prompts');
    assert.equal(await page.locator('.prompt-pick').count(),5);
    assert.ok(await page.locator('#promptList').evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    await page.locator('.prompt-pick').last().click();
    assert.equal(await page.textContent('#promptTitle'),'Где используется символ');
    await page.click('#tab-logs');
    assert.ok(await page.locator('.log-row .badge').evaluateAll(nodes =>
      nodes.every(el => el.getBoundingClientRect().right <= el.parentElement.getBoundingClientRect().right + 1)));
    await page.click('#quickOpen');
    assert.ok(await page.locator('#launcher').evaluate(el => el.getBoundingClientRect().width <= innerWidth));
    await page.keyboard.press('Escape');
  }
});

