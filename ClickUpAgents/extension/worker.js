'use strict';
importScripts('pair.js');
// The page never receives the pairing key, lease, or generic access to the loopback server.
// v0.4.0: Queue polling and lifecycle live in the Service Worker so switching, minimizing,
// or closing the main ClickUp Brain tab never stops subagent dispatch or loses jobs.
const session = chrome.storage.session;
const trusted = chrome.storage.local.setAccessLevel({ accessLevel: 'TRUSTED_CONTEXTS' }).then(() => chrome.storage.local, () => session);
const PROTO = 3;
const EXT_VER = chrome.runtime?.getManifest?.().version || '0.6.0';
const ALARM_NAME = 'cua:sw_poll';
const defaultTitle = 'ClickUp Agents · включить/отключить фоновый приём';
chrome.action.setTitle({ title: defaultTitle }).catch(() => { });

const getSession = async key => (await session.get(key))[key];
const putSession = (key, value) => session.set({ [key]: value });
const getLocal = async key => (await (await trusted).get(key))[key];
const putLocal = async (key, value) => { try { await (await trusted).set({ [key]: value }); } catch { /* best-effort */ } };
const removeLocal = async key => { try { await (await trusted).remove(key); } catch { /* best-effort */ } };

const jobKey = tab => 'job:' + tab;
const failKey = id => 'fail:' + id;
const ownKey = tab => 'child:' + tab;
const cacheKey = ws => 'list:' + ws;
const wsCfgKey = ws => 'ws_cfg:' + ws;

const valid = s => typeof s === 'string' && /^[1-9]\d{0,31}$/.test(s);
const same = (a, b) => !!a && !!b && a.model.toLowerCase() === b.model.toLowerCase() && a.effort === b.effort;
function locationOf(url) {
  try {
    const u = new URL(url), m = u.pathname.match(/^\/(\d+)\/ai\/brain\/?$/), ids = u.searchParams.getAll('conversationId');
    if (u.origin !== 'https://app.clickup.com' || !m || !valid(m[1]) || ids.length > 1 || (ids.length && !valid(ids[0]))) return null;
    return { ws: m[1], chat: ids[0] || null };
  } catch { return null; }
}
const matches = (loc, ws, chat) => loc?.ws === ws && loc.chat === chat;

// Serialize short mutations across tabs and SW ticks. No call waits for a page to generate an answer.
let tail = Promise.resolve();
function serial(fn) { const p = tail.then(fn, fn); tail = p.catch(() => { }); return p; }
function ensure(ok, message) { if (!ok) throw new Error(message); }

async function post(op, data) {
  let r;
  try {
    r = await fetch('http://127.0.0.1:38761/' + op, {
      method: 'POST', cache: 'no-store', credentials: 'omit', redirect: 'error', signal: AbortSignal.timeout(6000),
      headers: { Authorization: 'Bearer ' + PAIR, 'Content-Type': 'application/json' },
      body: JSON.stringify({ v: PROTO, ...data }),
    });
  } catch { throw Object.assign(new Error('Нет соединения с локальным мостом'), { temporary: true }); }
  let body;
  try { body = await r.json(); } catch { throw Object.assign(new Error('Неверный ответ локального моста'), { temporary: true }); }
  if (!r.ok || !body.ok) throw Object.assign(new Error(body.error || 'Запрос не принят мостом'), { temporary: r.status>=500 || ([405,408,429].includes(r.status) && ['started','done','synced','heartbeat','fail','wake-ack','steer-ack'].includes(op)) });
  return body;
}

async function cached(ws) { const k = cacheKey(ws); return (await getLocal(k)) || null; }
async function cache(ws, roster) {
  if (!roster || roster.workspace !== ws || !Array.isArray(roster.agents)) return;
  await putLocal(cacheKey(ws), roster);
}

async function getController() { return (await getLocal('controller')) || null; }
async function saveController(ctrl) { await putLocal('controller', ctrl); return ctrl; }
async function getSavedCfg(ws) {
  const row = await getLocal(wsCfgKey(ws));
  return row?.model && row?.effort ? { model: row.model, effort: row.effort } : null;
}
async function saveCfg(ws, cfg) {
  if (!ws || !cfg?.model || !cfg?.effort) return null;
  const clean = { model: String(cfg.model), effort: String(cfg.effort), updatedAt: Date.now() };
  await putLocal(wsCfgKey(ws), clean);
  const ctrl = await getController();
  if (ctrl?.enabled && ctrl.ws === ws && !same(ctrl.lastConfig, clean)) {
    await saveController({ ...ctrl, lastConfig: { model: clean.model, effort: clean.effort } });
  }
  return { model: clean.model, effort: clean.effort };
}

async function setGlobalBadge(text, color, tip = defaultTitle) {
  await Promise.allSettled([
    chrome.action.setBadgeText({ text }),
    chrome.action.setTitle({ title: tip }),
    chrome.action.setBadgeBackgroundColor({ color }),
  ]);
}

function wake(tab) { chrome.tabs.sendMessage(tab, { type: 'cua:wake' }, { frameId: 0 }).catch(() => { }); }
async function probe(tab, prevPrompt = null) {
  let timeout;
  try {
    return await Promise.race([
      chrome.tabs.sendMessage(tab, { type: 'cua:probe', prevPrompt }, { frameId: 0 }),
      new Promise((_, reject) => { timeout = setTimeout(() => reject(Error('Нет ответа от вкладки')), 2400); }),
    ]);
  } finally { clearTimeout(timeout); }
}

let swTimer = null;
let swPolling = false;
function clearSwTimer() { if (swTimer) { clearTimeout(swTimer); swTimer = null; } }
function scheduleSwPoll(ms) {
  clearSwTimer();
  swTimer = setTimeout(() => { serial(() => swPollOnce()).catch(() => { }); }, ms);
}

async function ensureAlarm() {
  try { await chrome.alarms?.create(ALARM_NAME, { periodInMinutes: 0.5 }); } catch { /* ignore */ }
}

async function ensureOffscreen() {
  try {
    if (!chrome.offscreen?.createDocument) return;
    if (chrome.runtime.getContexts) {
      const existing = await chrome.runtime.getContexts({ contextTypes: ['OFFSCREEN_DOCUMENT'] });
      if (existing.length > 0) return;
    }
    await chrome.offscreen.createDocument({
      url: 'offscreen.html',
      reasons: ['WORKERS'],
      justification: 'Maintain uninterrupted background polling and multi-hour subagent heartbeats.',
    });
  } catch { /* already exists or unavailable in headless test */ }
}

async function closeOffscreen() {
  try {
    if (chrome.offscreen?.closeDocument) await chrome.offscreen.closeDocument();
  } catch { /* ignore */ }
}

async function disableController() {
  clearSwTimer();
  const prev = await getController();
  await removeLocal('controller');
  await session.remove('bridge_status');
  try { await chrome.alarms?.clear(ALARM_NAME); } catch { /* ignore */ }
  await closeOffscreen();
  await setGlobalBadge('', '#3860D9', defaultTitle);
  if (prev?.adminTabId != null) wake(prev.adminTabId);
  const tabs = await chrome.tabs.query({ url: 'https://app.clickup.com/*' }).catch(() => []);
  for (const t of tabs) wake(t.id);
}

async function toggle(tab) {
  const ctrl = await getController();
  const loc = locationOf(tab.url);
  // Clicking the toolbar icon while ON for the same workspace (or outside ClickUp) turns it OFF.
  if (ctrl?.enabled && (!loc || loc.ws === ctrl.ws)) {
    return disableController();
  }
  if (!loc?.ws) {
    await setGlobalBadge('!', '#B74D17', 'Откройте ClickUp AI Brain и нажмите значок расширения');
    return;
  }
  const roster = await cached(loc.ws);
  if (await getSession(jobKey(tab.id)) || (loc.chat && roster?.agents?.some(x => x.conversationId === loc.chat))) {
    await setGlobalBadge('!', '#B74D17', 'Выберите главный чат или обзор Brain, не вкладку агента');
    return;
  }
  const p = await probe(tab.id).catch(() => null);
  const saved = (p?.config ? await saveCfg(loc.ws, p.config) : null) || await getSavedCfg(loc.ws);
  const nextCtrl = {
    enabled: true,
    platform: 'clickup',
    ws: loc.ws,
    adminChat: loc.chat || null,
    adminTabId: tab.id,
    lastConfig: saved,
    enabledAt: Date.now(),
    session: crypto.randomUUID(),
  };
  await saveController(nextCtrl);
  await ensureAlarm();
  await ensureOffscreen();
  await setGlobalBadge('ON', '#3860D9', `ClickUp Agents ON · workspace ${loc.ws} (фоновый приём). Нажмите, чтобы отключить.`);
  wake(tab.id);
  scheduleSwPoll(80);
}
chrome.action.onClicked.addListener(tab => {
  serial(() => toggle(tab)).catch(() => setGlobalBadge('!', '#B74D17', 'Проверьте вкладку и обновите страницу'));
});

const base = j => ({ workspace: j.workspace, admin: j.admin || null, id: j.id, lease: j.lease, model: j.model, effort: j.effort });
const cleanError = e => String(e?.message || e || 'Нет подтверждения').slice(0, 1200);

// Persist a final acknowledgement before network I/O. Retry only the report, never the click.
async function flush(j) {
  const key = j.key || jobKey(j.tab);
  if (Date.now() > j.discardAt) {
    await session.remove(key);
    if (j.cleanupBlankTab && j.tab != null) chrome.tabs.remove(j.tab).catch(() => { });
    return { ok: false, error: 'Проверьте статус запуска в реестре' };
  }
  try {
    const r = await post(j.op, { ...base(j), ...j.payload });
    await cache(j.workspace, r.roster);
    await session.remove(key);
    if ((j.createdForSync || j.cleanupBlankTab) && j.tab != null) { chrome.tabs.remove(j.tab).catch(() => { }); }
    if (j.op === 'done' && j.autoClose && r.state === 'completed') {
      await safeClose(j, true).catch(e=>console.warn('auto_close', cleanError(e)));
    }
    return { ok: true, state: r.state };
  } catch (e) {
    if (!e.temporary && (j.op === 'done' || j.op === 'synced')) {
      const failure = { ...j, key, op: 'fail', payload: { error: cleanError(e) } };
      await putSession(key, failure); return flush(failure);
    }
    if (!e.temporary) {
      await session.remove(key);
      if (j.cleanupBlankTab && j.tab != null) chrome.tabs.remove(j.tab).catch(() => { });
      return { ok: false, error: cleanError(e) };
    }
    await putSession(key, { ...j, key, again: Date.now() + 3500 });
    return { ok: true, pending: true };
  }
}

async function finish(j, op, payload) {
  const key = j.key || (op === 'closed' ? failKey(j.id) : jobKey(j.tab));
  if (op === 'closed' && j.tab != null) await session.remove(jobKey(j.tab));
  const cleanupBlankTab = op === 'fail'
    && !!(j.createdByExt && !j.conversationId && (j.phase === 'opening' || j.phase === 'preparing'))
    && !/черновик/i.test(String(payload?.error || ''));
  const item = { ...base(j), key, tab: j.tab, session:j.session, conversationId:j.conversationId, autoClose:j.autoClose && j.createdByExt, createdForSync: !!j.createdForSync, cleanupBlankTab, phase: 'outbox', op, payload, again: 0, discardAt: Date.now() + 1200000 };
  await putSession(key, item);
  return flush(item);
}
const fail = (j, e) => finish(j, 'fail', { error: cleanError(e) });

// A submitted run may only resume observation. The page never receives its lease or prompt.
function observedRun(j) {
  return j?.kind==='send' && j.phase==='running' && valid(j.workspace) && valid(j.conversationId) &&
    valid(j.userMessageId) && j.conversationId!==j.admin && typeof j.thread==='string' && j.thread.length>0 && j.thread.length<=500;
}
function observerFor(j, tab, doc) {
  const observer={...j,tab,doc,observeOnly:true,reopens:(j.reopens||0)+1,nextCheckAt:0};
  delete observer.prompt; delete observer.key; delete observer.createdForSync; delete observer.cleanupBlankTab;
  return observer;
}
async function enqueueObserver(j) {
  const key='observe:'+j.id;
  const saved={...j,key,tab:null,doc:null,again:Date.now()+2000,observeOnly:true};
  delete saved.prompt;
  await putSession(key,saved);
  await session.remove(jobKey(j.tab));
  scheduleSwPoll(2100);
}
async function tryObserver(key,j) {
  if (!observedRun(j) || Date.now()>=j.until) return fail(j,'Ожидание восстановления истекло. Поручение не повторялось.');
  const ctrl=await getController();
  if (!ctrl?.enabled || ctrl.session!==j.session || ctrl.ws!==j.workspace || ctrl.adminChat===j.conversationId) {
    return fail(j,'Контроллер сменился. Повторная отправка заблокирована.');
  }
  const hold=await getSession('capacity:'+j.workspace);
  if (hold?.holdNew && Date.now()-hold.at<30000) return;
  const retry=()=>putSession(key,{...j,again:Date.now()+5000});
  try {
    // Validate the original lease before opening anything. A passive read never renews a lease.
    const ack=await post('heartbeat',{...base(j),generating:false});
    if (!ack?.active) {await session.remove(key);return;}
    const peers=await related(j.workspace,j.conversationId);
    if (peers.length>1) return fail(j,'У диалога несколько вкладок. Откройте историю для сверки.');
    let tab=peers[0];
    if (tab) {
      const other=await getSession(jobKey(tab.id));
      if (other?.id===j.id) {await session.remove(key);return;}
      if (other || tab.pinned || tab.pendingUrl || tab.discarded) return retry();
    } else {
      tab=await createChildTab(ctrl,`https://app.clickup.com/${j.workspace}/ai/brain?conversationId=${j.conversationId}`);
    }
    const observer={...observerFor(j,tab.id,null),createdByExt:!peers.length,attachBy:Math.min(j.until,Date.now()+60000)};
    await session.set({[jobKey(tab.id)]:observer,[ownKey(tab.id)]:{ws:j.workspace,chat:j.conversationId,agent:j.agentId}});
    await session.remove(key);wake(tab.id);
  } catch (err) {
    if (err?.temporary) return retry();
    return fail(j,'Не удалось восстановить наблюдение: '+cleanError(err));
  }
}
function observerPayload(j) {
  return {mode:'observe',job:{id:j.id,workspace:j.workspace,conversationId:j.conversationId,
    model:j.model,effort:j.effort,observeOnly:true,kind:'observe',userMessageId:j.userMessageId,
    thread:j.thread,observations:j.observations||[],until:j.until}};
}

async function sweepJobs() {
  const now = Date.now();
  let retried = false;
  for (const [k, j] of Object.entries(await session.get(null))) {
    if (k.startsWith('observe:')) {
      if (j.phase==='outbox') { if (!retried && j.again<=now) {await flush({...j,key:k});retried=true;} }
      else if (!retried && j.again<=now) {await tryObserver(k,j);retried=true;}
      continue;
    }
    if (k.startsWith('wakeReceipt:')) {
      if (!retried && j.again <= now) { await flushWakeReceipt(k, j); retried = true; }
      continue;
    }
    if (!k.startsWith('job:') && !k.startsWith('fail:')) continue;
    if (j.phase === 'outbox') {
      if (!retried && j.again <= now) { await flush({ ...j, key: k }); retried = true; }
      continue;
    }
    if (j.observeOnly && !j.doc && j.phase==='running' && j.attachBy && now>=j.attachBy) {
      await fail(j,'Наблюдатель не загрузился за минуту. Поручение не повторено, проверьте сохранённый чат.');
      continue;
    }
    if (j.until <= now) {
      await fail(j, j.phase === 'running'
        ? 'Нет подтверждения от вкладки агента. Проверьте чат. Повторной отправки не было.'
        : 'Истекло время работы вкладки. Проверьте чат.');
      continue;
    }
    // An open URL is not evidence of generation. Wake only the original document's
    // observer, never the submit path. Do not await the tab inside serial(): its
    // heartbeat or final receipt must be able to use this same queue.
    if (j.phase !== 'running' || j.tab == null || !j.doc || now < (j.nextCheckAt || 0)) continue;
    await putSession(k, { ...j, nextCheckAt: now + 15000 });
    chrome.tabs.sendMessage(j.tab, {
      type: 'cua:check_run', id: j.id, workspace: j.workspace,
      conversationId: j.conversationId, userMessageId: j.userMessageId,
    }, { documentId: j.doc }).catch(() => { /* no proof: leave the existing deadline intact */ });
  }
}

async function related(ws, chat, except) {
  const tabs = await chrome.tabs.query({ url: 'https://app.clickup.com/*' });
  return tabs.filter(t => t.id !== except && matches(locationOf(t.pendingUrl || t.url), ws, chat));
}

async function pickWindowId(ctrl) {
  if (ctrl?.adminTabId != null) {
    const main = await chrome.tabs.get(ctrl.adminTabId).catch(() => null);
    if (main?.windowId != null) return main.windowId;
  }
  const cuTabs = await chrome.tabs.query({ url: 'https://app.clickup.com/*' }).catch(() => []);
  if (cuTabs.length && cuTabs[0].windowId != null) return cuTabs[0].windowId;
  const win = await chrome.windows?.getLastFocused?.().catch(() => null);
  return win?.id ?? undefined;
}

async function createChildTab(ctrl, url) {
  const windowId = await pickWindowId(ctrl);
  const opts = { url, active: false };
  if (windowId != null) opts.windowId = windowId;
  return chrome.tabs.create(opts);
}

// Only this map can authorize a pre-click RPC. No tabs or jobs are recovered by clicking again.
const wakeFlights = new Map();
const wakeAddress = j => ({workspace:j.workspace, missionId:j.missionId, wakeId:j.id, conversationId:j.conversationId});
async function flushWakeReceipt(key, item) {
  if (Date.now() >= item.expires) { await session.remove(key); return; }
  try {
    await post('wake-ack', item.body);
  } catch (e) {
    if (e.temporary) { await putSession(key, {...item, again:Date.now()+3500}); return; }
  }
  await session.remove(key);
}
async function armWakeFromTab(m, s, loc) {
  const f = wakeFlights.get(m.wakeId);
  if (!f || f.requested || f.tab !== s.tab.id || !s.documentId) return {ok:false};
  const j = f.job;
  const senderOrigin = (() => { try { return new URL(s.url).origin; } catch { return ''; } })();
  // In ClickUp's Angular SPA, history.pushState updates tab.url (loc) while sender.url may stay at the pre-pushState route.
  if (!matches(loc, j.workspace, j.conversationId) || senderOrigin !== 'https://app.clickup.com'
      || m.conversationId !== j.conversationId || m.workspace !== j.workspace || m.missionId !== j.missionId) return {ok:false};
  const c = await getController();
  if (!c?.enabled || c.ws !== j.workspace || c.session !== f.session || Date.now() >= j.offerUntil) return {ok:false};
  const peers = await related(j.workspace, j.conversationId);
  if (peers.length !== 1 || peers[0].id !== f.tab || peers[0].pendingUrl || wakeFlights.get(j.id) !== f) return {ok:false};
  f.requested = true;
  const grant = await post('wake-arm', wakeAddress(j));
  // Don't expose the bridge's pairing data or other jobs to the content script.
  if (grant.accepted !== true || grant.phase !== 'armed' || !(grant.clickBefore > Date.now())) return {ok:false};
  return {ok:true, clickBefore:grant.clickBefore};
}
async function deliverWake(ctrl, job) {
  if (job.workspace !== ctrl.ws || !valid(job.conversationId) || typeof job.id !== 'string' ||
      !job.id.startsWith('wake_') || !(job.offerUntil > Date.now())) return {outcome:'wrong_chat'};
  const peers = await related(job.workspace, job.conversationId);
  if (peers.length > 1) return {outcome:'ambiguous_tabs'};
  const url = `https://app.clickup.com/${job.workspace}/ai/brain?conversationId=${job.conversationId}`;
  const tab = peers[0] || await createChildTab(ctrl, url);
  if (await getSession(jobKey(tab.id)) || await getSession(ownKey(tab.id))) return {outcome:'unsafe_tab'};
  const readyBy = Math.min(job.offerUntil - 4000, Date.now()+15000);
  let ready = false;
  while (Date.now() < readyBy) {
    const t = await chrome.tabs.get(tab.id).catch(() => null);
    if (!t || t.discarded) return {outcome:'not_ready'};
    if (!t.pendingUrl && matches(locationOf(t.url),job.workspace,job.conversationId)) {
      const p = await probe(tab.id).catch(() => null);
      if (matches(p,job.workspace,job.conversationId)) {
        if (p.busy) return {outcome:'busy'};
        ready = true; break;
      }
    } else if (!t.pendingUrl && t.status === 'complete' && t.url && t.url !== 'about:blank') {
      return {outcome:'wrong_chat'};
    }
    await new Promise(resolve => setTimeout(resolve,350));
  }
  if (!ready) return {outcome:'not_ready'};
  const c = await getController();
  if (!c?.enabled || c.session !== ctrl.session || c.ws !== job.workspace) return {outcome:'disabled'};
  let timer;
  const flight = {job, tab:tab.id, session:ctrl.session, requested:false};
  wakeFlights.set(job.id, flight);
  try {
    const reply = await Promise.race([
      chrome.tabs.sendMessage(tab.id, {type:'cua:mission_wake_v2',...wakeAddress(job),
        prompt:job.prompt,offerUntil:job.offerUntil}, {frameId:0}).catch(() => null),
      new Promise(resolve => { timer = setTimeout(() => resolve({outcome:'worker_timeout'}),45000); })
    ]);
    return reply || {outcome:'content_missing'};
  } finally { clearTimeout(timer); wakeFlights.delete(job.id); }
}
async function dispatchWake(ctrl, job) {
  const r = await deliverWake(ctrl, job).catch(() => ({outcome:'tab_error'}));
  const key = 'wakeReceipt:'+job.id;
  const item = {body:{...wakeAddress(job), outcome:r.outcome, messageId:valid(r.messageId)?r.messageId:null},
    again:Date.now()+3500, expires:Date.now()+120000};
  // Retain only a small receipt; never enqueue the text or the DOM click.
  try { await putSession(key, item); } catch { /* the ledger stays armed if neither channel works */ }
  await flushWakeReceipt(key,item);
}

async function safeClose(j, auto) {
  const ctrl = await getController();
  ensure(ctrl?.enabled && ctrl.session === j.session && ctrl.ws === j.workspace &&
    ctrl.adminTabId !== j.tab && ctrl.adminChat !== j.conversationId && j.admin !== j.conversationId,
    'Главный чат или контроллер изменился');
  const p = await probe(j.tab);
  const tab = await chrome.tabs.get(j.tab);
  ensure(!tab.pinned && !tab.pendingUrl && !tab.discarded && (!auto || !tab.active) &&
    matches(locationOf(tab.url), j.workspace, j.conversationId) && matches(p, j.workspace, j.conversationId) &&
    p.editor && p.empty && !p.busy, 'Вкладка защищена, занята, содержит черновик или сменила адрес');
  await chrome.tabs.remove(j.tab);
}

async function dispatcherSnapshot(ctrl) {
  const tabs = [];
  let main = null;
  for (const t of await chrome.tabs.query({url:'https://app.clickup.com/*'})) {
    const loc = locationOf(t.pendingUrl || t.url);
    if (!loc || loc.ws !== ctrl.ws || !loc.chat) continue;
    if (loc.chat === ctrl.adminChat) {
      if (!main || t.id === ctrl.adminTabId) {
        const p = await probe(t.id).catch(()=>null);
        if (matches(p, ctrl.ws, loc.chat)) main = {chat:p.chat, editor:p.editor, empty:p.empty, busy:p.busy, config:p.config};
      }
    } else tabs.push({conversationId:loc.chat, tabId:t.id, pinned:t.pinned, active:t.active, discarded:t.discarded});
  }
  const tracking = Object.entries(await session.get(null)).filter(([k,v]) =>
    (k.startsWith('observe:') || k === jobKey(v?.tab)) && v?.workspace === ctrl.ws).map(([,v])=>v.id);
  return {main, tabs, tracking};
}

async function dispatch(ctrl, job) {
  if (job.kind === 'wake') {
    ensure(job.wakeProtocol === 2, 'Установите соответствующий мост с wake v2. Ничего не отправлено.');
    // Do not hold serial() while a content script asks this same worker for a permit.
    void dispatchWake(ctrl, job).catch(() => setGlobalBadge('!', '#B74D17', 'Проверьте миссию и главный чат'));
    return;
  }
  try {
    const closing = job.kind === 'close';
    const isSync = job.kind === 'sync' || closing;
    ensure(isSync || job.kind === 'send', 'Неизвестный тип поручения');
    ensure(job.workspace === ctrl.ws, 'Workspace задания не совпадает с активным контроллером');
    ensure((!ctrl.adminChat || job.conversationId!==ctrl.adminChat) && (!job.admin || job.conversationId!==job.admin),'Нельзя отправить задание в главный чат');
    ensure(!job.conversationId || valid(job.conversationId), 'Некорректный ID агента');
    if (isSync) ensure(valid(job.conversationId), 'Для чтения чата нужен conversationId');

    const peers = await related(job.workspace, job.conversationId);
    let child, createdForSync = false, createdByExt = false;
    if (closing) {
      if (!peers.length) return finish(job, 'closed', {conversationId:job.conversationId, alreadyClosed:true, closedTabs:0});
      ensure(peers.length === 1, 'Несколько вкладок агента');
      child = peers[0];
      ensure(!child.pinned && !child.pendingUrl && !child.discarded && !(await getSession(jobKey(child.id))), 'Вкладка защищена или занята');
      if (!job.syncFirst) {
        await safeClose({...job, session:ctrl.session, tab:child.id}, false);
        return finish(job, 'closed', {conversationId:job.conversationId, closedTabs:1});
      }
    } else if (isSync) {
      const reusable = peers.find(t => !t.pinned && !t.discarded && !t.pendingUrl);
      if (reusable && !(await getSession(jobKey(reusable.id)))) {
        child = reusable;
      }
      if (!child) {
        const url = `https://app.clickup.com/${job.workspace}/ai/brain?conversationId=${job.conversationId}`;
        child = await createChildTab(ctrl, url);
        createdForSync = !job.keepOpen;
        createdByExt = true;
      }
    } else if (peers.length) {
      if (!job.conversationId) {
        // New agent spawn: allow reusing an idle empty /ai/brain tab (or one with our own stale just-submitted draft).
        const prev = await getSession('lastNewPrompt:' + job.workspace);
        const prevPrompt = prev && Date.now() - prev.at < 180000 ? prev.prompt : null;
        for (const t of peers) {
          if (await getSession(jobKey(t.id))) {
            throw new Error('Другой новый чат ещё запускается. Подождите пару секунд.');
          }
          const p = await probe(t.id, prevPrompt).catch(() => null);
          if (p && ((!p.empty && !p.ownStaleDraft) || p.busy)) {
            throw new Error('Открыт другой новый чат с общим черновиком. Сохраните его и закройте вкладку.');
          }
          if (!child && !t.pinned && !t.discarded && !t.pendingUrl) {
            child = t;
          }
        }
        if (!child) {
          child = await createChildTab(ctrl, `https://app.clickup.com/${job.workspace}/ai/brain`);
          createdByExt = true;
        }
      } else {
        ensure(peers.length === 1, 'Закройте дублирующиеся вкладки этого агента');
        child = peers[0];
        ensure(!child.pinned && !child.discarded && !child.pendingUrl && !(await getSession(jobKey(child.id))),
          'Вкладка агента закреплена, выгружена или уже занята другим запуском.');
        const p = await probe(child.id);
        ensure(matches(p, job.workspace, job.conversationId) && p.empty && !p.busy, 'У агента есть черновик или незавершённый ответ');
      }
    } else {
      // Closed agent chat (or fresh new agent): open reliably by saved conversationId regardless of main tab state.
      const url = `https://app.clickup.com/${job.workspace}/ai/brain` + (job.conversationId ? '?conversationId=' + job.conversationId : '');
      child = await createChildTab(ctrl, url);
      createdByExt = true;
    }

    const j = { ...job, closing, kind: isSync ? 'sync' : 'send', createdForSync, createdByExt, tab: child.id, session: ctrl.session, phase: 'opening', until: Date.now() + (isSync ? 90000 : 75000) };
    await putSession(jobKey(child.id), j);
    wake(child.id);
  } catch (e) {
    const errText = cleanError(e);
    try {
      const r = await post('fail', { ...base(job), error: errText });
      await cache(job.workspace, r.roster);
    } catch (netErr) {
      if (netErr.temporary) {
        const key = failKey(job.id);
        await putSession(key, { ...base(job), key, phase: 'outbox', op: 'fail', payload: { error: errText }, again: Date.now() + 3500, discardAt: Date.now() + 1200000 });
      }
    }
  }
}

async function resolveLiveConfig(ctrl) {
  // Try the remembered admin tab first, without failing if it was closed or switched.
  if (ctrl.adminTabId != null) {
    const p = await probe(ctrl.adminTabId).catch(() => null);
    if (p?.ws===ctrl.ws && (!ctrl.adminChat || p.chat===ctrl.adminChat) && p.config) return saveCfg(ctrl.ws,p.config);
  }
  const saved = ctrl.lastConfig || await getSavedCfg(ctrl.ws);
  return saved;
}

// Single authoritative bridge poller running in the Service Worker.
async function swPollOnce() {
  if (swPolling) return;
  swPolling = true;
  let nextMs = 0;
  try {
    await sweepJobs();
    const ctrl = await getController();
    if (!ctrl?.enabled) {
      clearSwTimer();
      try { await chrome.alarms?.clear(ALARM_NAME); } catch { }
      return;
    }
    const roster = await cached(ctrl.ws);
    const liveCfg = await resolveLiveConfig(ctrl);
    let connection = 'online', error = '', lastPollAt = Date.now();
    try {
      const snapshot = await dispatcherSnapshot(ctrl);
      const r = await post('next', {
        snapshot,
        workspace: ctrl.ws,
        admin: ctrl.adminChat || null,
        config: snapshot.main?.config || liveCfg || null,
        rev: roster?.rev ?? null,
        extVersion: EXT_VER, wakeProtocol: 2,
      });
      ensure(r.v === PROTO, 'Нужна соответствующая версия моста (v3)');
      if (r.resources) await putSession('capacity:'+ctrl.ws,{...r.resources,at:Date.now()});
      if (r.savedConfig) await saveCfg(ctrl.ws, r.savedConfig);
      if (r.roster) await cache(ctrl.ws, r.roster);
      for (const item of r.observe || []) {
        const j = {...item, session:ctrl.session, phase:'running', observeOnly:true};
        if (observedRun(j) && j.workspace === ctrl.ws && !snapshot.tracking.includes(j.id)) {
          const key = 'observe:'+j.id;
          await putSession(key,{...j,key,again:0});
        }
      }
      if (r.job) {
        await dispatch(ctrl, r.job);
      }
      if (r.resources?.holdNew) await setGlobalBadge('RAM','#B74D17',`Новые запуски на паузе. Свободно ${r.resources.freeMiB} МиБ. Наблюдение продолжается.`);
      else await setGlobalBadge('ON', '#3860D9', `ClickUp Agents ON · ${ctrl.ws} · мост подключён`);
      nextMs = 1800;
    } catch (e) {
      connection = e.temporary ? 'offline' : 'error';
      error = cleanError(e);
      // Never auto-disable on transient bridge restart/offline; keep retrying.
      await setGlobalBadge('...', '#B74D17', `ClickUp Agents ON · ожидание моста (${error})`);
      nextMs = 4000;
    }
    await putSession('bridge_status', { connection, error, lastPollAt, ws: ctrl.ws });
  } finally {
    swPolling = false;
    if (nextMs) scheduleSwPoll(nextMs);
  }
}

async function deliver(j, s, loc) {
  if (j.phase === 'outbox') {
    if (j.again <= Date.now()) return (await flush(j)).pending ? { mode: 'pending' } : { mode: 'idle' };
    return { mode: 'pending' };
  }
  if (observedRun(j) && (!j.doc || j.doc!==s.documentId)) {
    const c=await getController();
    if (!s.documentId || !matches(loc,j.workspace,j.conversationId) || !matches(locationOf(s.url),j.workspace,j.conversationId) ||
        !c?.enabled || c.ws!==j.workspace || c.session!==j.session || c.adminChat===j.conversationId ||
        (j.doc && (j.reopens||0)>=2) || j.until<=Date.now()) {
      await fail(j,'Нельзя безопасно продолжить наблюдение. Проверьте историю чата.');return {mode:'idle'};
    }
    const o=j.doc?observerFor(j,j.tab,s.documentId):{...j,doc:s.documentId,observeOnly:true};
    await putSession(jobKey(o.tab),o);
    return observerPayload(o);
  }
  // No old or partial observer may fall through to the composer path.
  if ((j.observeOnly || j.phase==='running') && !j.doc) return {mode:'idle'};
  if (j.doc) {
    if (j.doc !== s.documentId) await fail(j, 'Страница перезагружена. Повторная отправка заблокирована.');
    return { mode: 'idle' };
  }
  if (j.until <= Date.now() || !matches(loc, j.workspace, j.conversationId) || !s.documentId) {
    await fail(j, 'Неверный адрес или истекло время открытия вкладки');
    return { mode: 'idle' };
  }
  await putSession(jobKey(j.tab), { ...j, doc: s.documentId, phase: 'preparing' });
  const prev = !j.conversationId ? await getSession('lastNewPrompt:' + j.workspace) : null;
  const prevPrompt = prev && Date.now() - prev.at < 180000 ? prev.prompt : null;
  return { mode: 'job', job: { id: j.id, kind: j.kind || 'send', workspace: j.workspace, conversationId: j.conversationId, prompt: j.prompt, prevPrompt, model: j.model, effort: j.effort } };
}

async function stage(m, j) {
  if (m.type==='cua:fail') return fail(j,m.error);
  if (j.observeOnly && !['cua:heartbeat','cua:done'].includes(m.type)) return {ok:false,error:'Режим только наблюдения'};
  try {
    const tab = await chrome.tabs.get(j.tab), loc = locationOf(tab.pendingUrl || tab.url);
    if (m.type === 'cua:heartbeat') {
      if (j.phase !== 'running') return { ok: true, active: false, steers: [] };
      ensure(same(m, j), 'Другая модель или effort');
      ensure(matches(loc, j.workspace, j.conversationId) && j.until > Date.now(), 'Запуск устарел или изменился адрес чата');
      if (m.generating !== true) return { ok: true, active: true, steers: [] };
      try {
        const ack = await post('heartbeat', { ...base(j), generating: m.generating });
        if (ack.active === false) {
          await session.remove(jobKey(j.tab));
          return { ok: true, active: false, steers: [] };
        }
        if (ack.active === true) {
          const until = Math.min(Date.now() + 1200000, Date.parse(ack.deadline) || Infinity);
          await putSession(jobKey(j.tab), { ...j, until });
        }
        return { ok: true, active: true, deadline: ack.deadline, steers: ack.steers || [] };
      } catch (netErr) {
        if (netErr.temporary) return { ok: true, active: true, pending: true, steers: [] };
        return { ok: false, active: false, error: cleanError(netErr), steers: [] };
      }
    }
    if (m.type === 'cua:poll_steer') {
      if (j.phase !== 'running') return { ok: true, steers: [] };
      try { return await post('steers', { ...base(j) }); } catch { return { ok: true, steers: [] }; }
    }
    if (m.type==='cua:steer_ack') {
      if (j.phase!=='running' || !matches(loc,j.workspace,j.conversationId) || !same(m,j)) return {ok:false};
      try {
        const r=await post('steer-ack',{...base(j),steerId:m.steerId,ok:!!m.ok,error:m.error||null,
          proof:m.proof||null,draftVisible:m.draftVisible===true});
        const p=m.proof;
        if (r.state==='observed' && r.steerId===m.steerId && p?.role==='user' && valid(p.messageId) &&
            p.conversationId===j.conversationId && p.userMessageId===j.userMessageId && typeof p.content==='string') {
          const observations=[...(j.observations||[]).filter(x=>x.steerId!==r.steerId),
            {messageId:p.messageId,steerId:r.steerId,content:p.content,role:'user',lateReceipt:p.late===true}];
          await putSession(jobKey(j.tab),{...j,observations:observations.slice(-99)});
        }
        return r;
      } catch {return {ok:false};}
    }
    ensure(j.until > Date.now(), 'Задание устарело');
    if (m.type === 'cua:synced') {
      ensure(j.kind === 'sync', 'Неверный тип задания для synced');
      ensure(matches(loc, j.workspace, j.conversationId), 'Адрес чата изменился при чтении');
      ensure(Array.isArray(m.messages), 'Ожидается массив сообщений');
      if (j.closing) {
        ensure(m.messages.length > 0, 'Не удалось прочитать переписку, вкладка оставлена открытой');
        await post('snapshot', {...base(j), conversationId:j.conversationId, messages:m.messages});
        await safeClose(j, false);
        return finish(j, 'closed', {conversationId:j.conversationId, closedTabs:1, messages:m.messages});
      }
      return finish(j, 'synced', { conversationId: j.conversationId, title: String(m.title || '').slice(0, 200), messages: m.messages });
    }
    ensure(same(m, j), 'Другая модель или effort');
    if (m.type === 'cua:arm') {
      ensure(!j.admin || j.conversationId!==j.admin,'Нельзя писать в родительский чат миссии');
      ensure(j.kind !== 'sync' && j.phase === 'preparing', 'Неверная фаза запуска');
      ensure(matches(loc, j.workspace, j.conversationId), 'Изменился адрес вкладки агента');
      ensure(!tab.pinned, 'Вкладка агента закреплена');
      const ctrl = await getController();
      ensure(ctrl?.enabled && ctrl.ws === j.workspace, 'Фоновый приём отключён');
      ensure(!ctrl.adminChat || j.conversationId !== ctrl.adminChat, 'Цель совпала с главным чатом');
      const prev = !j.conversationId ? await getSession('lastNewPrompt:' + j.workspace) : null;
      const prevPrompt = prev && Date.now() - prev.at < 180000 ? prev.prompt : null;
      for (const peer of await related(j.workspace, j.conversationId, j.tab)) {
        ensure(!(await getSession(jobKey(peer.id))), 'Другая вкладка с тем же адресом уже занята');
        const pp = await probe(peer.id, prevPrompt).catch(() => null);
        ensure(!pp || ((pp.empty || pp.ownStaleDraft) && !pp.busy), 'Есть другая вкладка с тем же черновиком');
      }
      await post('arm', { ...base(j), conversationId: j.conversationId });
      await putSession(jobKey(j.tab), { ...j, phase: 'armed', until: Date.now() + 85000 });
      return { ok: true };
    }
    ensure(valid(m.conversationId) && matches(loc, j.workspace, m.conversationId) && (!j.conversationId || j.conversationId === m.conversationId) && (!j.admin || m.conversationId !== j.admin), 'Некорректный адрес ответа');
    ensure(valid(m.userMessageId), 'Не найден ID нового сообщения');
    if (m.type === 'cua:started') {
      ensure(j.phase === 'armed', 'Нет разрешения на отправку');
      const report = { ...base(j), conversationId: m.conversationId, userMessageId: m.userMessageId, thread:m.thread };
      try { await post('started', report); } catch (e) { if (!e.temporary) throw e; await post('started', report); }
      if (!j.conversationId && typeof j.prompt === 'string') {
        await putSession('lastNewPrompt:' + j.workspace, { prompt: j.prompt, at: Date.now() });
      }
      const active = { ...j, phase: 'running', conversationId: m.conversationId, userMessageId: m.userMessageId, thread:m.thread, observations:[], until: Date.now() + 1200000 };
      delete active.prompt;
      await session.set({ [jobKey(j.tab)]: active, [ownKey(j.tab)]: { ws: j.workspace, chat: m.conversationId, agent: j.agentId } });
      return { ok: true };
    }
    ensure(m.type === 'cua:done' && j.phase === 'running' && m.userMessageId === j.userMessageId && valid(m.answerMessageId), 'Ответ не относится к выданному поручению');
    ensure(typeof m.answer === 'string' && m.answer.trim() && m.answer.length <= 500000, 'Ответ пуст или длиннее 500 000 символов. Откройте чат.');
    return finish(j, 'done', {
      conversationId: j.conversationId,
      userMessageId: j.userMessageId,
      answerMessageId: m.answerMessageId,
      answer: m.answer,
      reasoning: typeof m.reasoning === 'string' ? m.reasoning.slice(0, 500000) : null,
      messagesAfter: Array.isArray(m.messagesAfter) ? m.messagesAfter.slice(0, 100) : [],
    });
  } catch (e) { await fail(j, e); return { ok: false, error: cleanError(e) }; }
}

async function handle(m, s) {
  if (m?.type === 'cua:keepalive' && s.id === chrome.runtime.id) {
    const ctrl = await getController();
    if (ctrl?.enabled) {
      const bs = await getSession('bridge_status');
      if (!bs?.lastPollAt || Date.now() - bs.lastPollAt > 2500) scheduleSwPoll(40);
    }
    return { ok: true };
  }
  if (s.id !== chrome.runtime.id || s.frameId !== 0 || !s.tab || !m?.type?.startsWith('cua:')) return null;
  if (s.origin && s.origin !== 'https://app.clickup.com') return null;
  const tab = s.tab.id;
  const j = await getSession(jobKey(tab));
  const current = await chrome.tabs.get(tab).catch(() => null);
  if (!current) return { mode: 'idle' };
  const loc = locationOf(current.pendingUrl || current.url);
  if (m.type === 'cua:wake_arm_v2') {
    if (j || current.pendingUrl || current.discarded || await getSession(ownKey(tab))) return {ok:false};
    return armWakeFromTab(m, s, loc);
  }
  if (j) {
    if (m.type === 'cua:poll') return deliver(j, s, loc);
    if (j.phase === 'outbox' || m.id !== j.id || !j.doc || j.doc !== s.documentId) return { ok: false, error: 'Устаревшая страница' };
    return stage(m, j);
  }
  const ctrl = await getController();
  if (!ctrl?.enabled) return { mode: 'idle' };
  if (m.type === 'cua:off') { await disableController(); return { mode: 'idle' }; }
  if (!loc || loc.ws !== ctrl.ws) return { mode: 'idle' };
  // Never show the admin panel inside a child agent tab owned by the extension.
  const own = await getSession(ownKey(tab));
  if (own && matches(loc, own.ws, own.chat)) return { mode: 'idle' };
  const roster = await cached(ctrl.ws);
  if (loc.chat && roster?.agents?.some(x => x.conversationId === loc.chat)) return { mode: 'idle' };

  if (m.type === 'cua:history') {
    ensure(/^a_[a-f0-9-]{36}$/.test(m.agentId), 'Неверный ID агента');
    return post('history', { workspace: ctrl.ws, admin: ctrl.adminChat || null, agentId: m.agentId, offset: m.offset || 0 });
  }
  if (m.type === 'cua:transcript') {
    ensure(/^a_[a-f0-9-]{36}$/.test(m.agentId), 'Неверный ID агента');
    return post('transcript', { workspace: ctrl.ws, admin: ctrl.adminChat || null, agentId: m.agentId, offset: m.offset || 0 });
  }
  if (m.type === 'cua:mission_stop') {
    const r = await post('mission-stop', { workspace: ctrl.ws, missionId: m.missionId, reason: m.reason || 'Остановлено из панели расширения' });
    await cache(ctrl.ws, r.roster);
    return r;
  }
  if (m.type === 'cua:sync') {
    ensure(/^a_[a-f0-9-]{36}$/.test(m.agentId) || valid(m.chat), 'Неверный ID агента или чата');
    const r = await post('sync-request', { workspace: ctrl.ws, admin: ctrl.adminChat || null, agentId: m.agentId, chat: m.chat, name: m.name, role: m.role });
    await cache(ctrl.ws, r.roster);
    scheduleSwPoll(60);
    return r;
  }
  if (m.type === 'cua:poll') {
    if (m.config && (!ctrl.adminChat || loc.chat===ctrl.adminChat)) await saveCfg(ctrl.ws,m.config);
    const bs = await getSession('bridge_status');
    // Keep the SW poll loop warm whenever a Brain tab checks in, without double-calling /next.
    if (!bs?.lastPollAt || Date.now() - bs.lastPollAt > 2000) {
      await swPollOnce();
    }
    const freshBs = (await getSession('bridge_status')) || { connection: 'offline', error: 'Ожидание опроса моста' };
    const freshRoster = await cached(ctrl.ws);
    const savedCfg = await getSavedCfg(ctrl.ws);
    return {
      mode: 'admin',
      persistent: true,
      connection: freshBs.connection,
      error: freshBs.error || '',
      ws: ctrl.ws,
      chat: loc.chat || ctrl.adminChat || null,
      savedConfig: savedCfg,
      revision: freshRoster?.rev ?? null,
      roster: freshRoster && (m.rev !== freshRoster.rev || m.workspace !== ctrl.ws) ? freshRoster : undefined,
    };
  }
  return null;
}

chrome.runtime.onMessage.addListener((m, s, reply) => {
  serial(() => handle(m, s)).then(reply, e => reply({ ok: false, error: cleanError(e) }));
  return true;
});

async function changed(tab, url, removed = false) {
  const loc = locationOf(url), ctrl = await getController(), j = await getSession(jobKey(tab)), own = await getSession(ownKey(tab));
  // Closing or navigating away from the admin tab MUST NOT stop SW background polling!
  if (ctrl?.enabled && ctrl.adminTabId === tab && (removed || !matches(loc, ctrl.ws, ctrl.adminChat))) {
    await saveController({ ...ctrl, adminTabId: null });
  }
  if (own && (removed || !matches(loc, own.ws, own.chat))) await session.remove(ownKey(tab));
  if (!j || j.phase === 'outbox') return;
  if (!removed && j.phase === 'armed' && !j.conversationId && loc?.ws === j.workspace && (!j.admin || loc.chat !== j.admin)) return;
  if (removed && observedRun(j) && (j.reopens||0)<2 && j.until>Date.now() && ctrl?.enabled &&
      ctrl.ws===j.workspace && ctrl.session===j.session && ctrl.adminChat!==j.conversationId) {
    await enqueueObserver(j);return;
  }
  if (removed || !matches(loc, j.workspace, j.conversationId)) await fail(j, removed ? 'Вкладка агента закрыта' : 'Агент перешёл в другой чат');
}

chrome.tabs.onRemoved.addListener(tab => { serial(() => changed(tab, null, true)); });
chrome.tabs.onUpdated.addListener((tab, info) => {
  if (info.url) {
    serial(async () => {
      await changed(tab, info.url);
      if (info.url.startsWith('https://app.clickup.com/')) {
        const ctrl = await getController();
        if (ctrl?.enabled) scheduleSwPoll(200);
      }
    });
  }
});
chrome.tabs.onReplaced.addListener((_, old) => { serial(() => changed(old, null, true)); });

async function boot() {
  const ctrl = await getController();
  if (!ctrl?.enabled) return;
  await ensureAlarm();
  await ensureOffscreen();
  await setGlobalBadge('ON', '#3860D9', `ClickUp Agents ON · workspace ${ctrl.ws} (фоновый приём)`);
  scheduleSwPoll(150);
}
chrome.runtime.onStartup?.addListener(() => { serial(boot); });
chrome.runtime.onInstalled?.addListener(() => { serial(boot); });
chrome.alarms?.onAlarm.addListener(alarm => {
  if (alarm.name !== ALARM_NAME) return;
  serial(() => swPollOnce());
});
serial(boot);
