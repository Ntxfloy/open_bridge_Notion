// npm install --no-save --no-package-lock playwright && npx playwright install chromium
// node --test tests/dashboard_review.cjs. No live server is contacted.
const {test,before,after}=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs');
const path=require('node:path');
const {chromium}=require('playwright');
const html=fs.readFileSync(process.env.DASHBOARD_FILE || path.resolve(__dirname,'../native/dashboard.html'),'utf8');
const fixture='https://dashboard.invalid';
let browser;
before(async()=>{browser=await chromium.launch({headless:true,...(process.env.CHROMIUM_EXECUTABLE?{executablePath:process.env.CHROMIUM_EXECUTABLE}:{})});});
after(async()=>{if(browser) await browser.close();});
async function setup(t){
  const ctx=await browser.newContext({serviceWorkers:'block'});t.after(()=>ctx.close());
  const page=await ctx.newPage();page.setDefaultTimeout(2200);
  const state={requests:[],counts:{},overrides:{},ws:[{alias:'alpha',path:'fixture/alpha',default:true,readonly:false},{alias:'beta',path:'fixture/beta',default:false,readonly:false}],
    changes:[{id:53,tool:'undo:51',status:'committed',entries:[{path:'@alpha/a.txt'}]},{id:52,tool:'edit_file',status:'committed',entries:[{path:'@alpha/b.txt'}]},{id:51,tool:'write_file',status:'committed',entries:[{path:'@alpha/a.txt'}]},{id:50,tool:'apply_patch',status:'recovery_required',entries:[{path:'@alpha/c.txt'}]}],
    procs:[{process_id:'proc1',name:'fixture-build',running:true,exit_code:null}], activity:[{id:1,kind:'tool',name:'get_status',detail:'args=0',ok:true,ts:'12:01:00',ms:0}],token:'test-value-not-a-credential'};
  await page.addInitScript(()=>{window.setInterval=()=>0;});
  await page.route('**/*',async route=>{
    const req=route.request(),u=new URL(req.url());if(u.origin!==fixture){await route.abort();return;}
    const name=u.pathname,method=req.method();state.counts[name]=(state.counts[name]||0)+1;
    if(name==='/'){await route.fulfill({contentType:'text/html; charset=utf-8',headers:{'Content-Security-Policy':"default-src 'none'; connect-src 'self'; script-src 'nonce-Q29udHJhY3Q='; style-src 'unsafe-inline'"},body:html.replaceAll('{{KEY}}','Q29udHJhY3Q=')});return;}
    const body=method==='POST'?req.postDataJSON():null;if(body)state.requests.push([name,body]);
    const custom=state.overrides[name];if(custom){await custom(route,body,u);return;}
    let value;
    if(name==='/api/status')value={status:{mode:'developer',tools:42,version:'fixture',tunnel:'vps: SSH process running (HTTPS not probed)'},workspaces:state.ws,config:{allow_screen_capture:false,open_dashboard_on_start:false,tunnel_mode:'vps',vps_remote_port:18767},endpoints:{local_mcp:'local-fixture',local_sse:'sse-fixture'}};
    else if(name==='/api/changes')value=state.changes;
    else if(name==='/api/processes')value=state.procs;
    else if(name==='/api/activity')value={items:state.activity.filter(e=>e.id>Number(u.searchParams.get('since')||0))};
    else if(name==='/api/tools')value=[];
    else if(name==='/api/token')value={token:state.token};
    else value={ok:true};
    await route.fulfill({json:value});
  });
  await page.goto(fixture+'/');await page.waitForFunction(()=>document.querySelector('#srvText').textContent==='Сервер онлайн' && document.querySelector('#cntChanges').textContent==='4' && document.querySelector('#cntProcs').textContent==='1' && document.querySelector('#cntLogs').textContent==='1');
  return {page,state};
}
test('history shows actual entries and only offers a valid undo',async t=>{const{page}=await setup(t);const text=await page.locator('#changesList').textContent();assert.ok(text.includes('@alpha/b.txt'));assert.ok(text.includes('Нужна проверка'));assert.deepEqual(await page.locator('[data-undo]').evaluateAll(bs=>bs.map(b=>b.dataset.undo)),['52']);});
test('running process shows its configured name',async t=>{const{page}=await setup(t);assert.match(await page.locator('#procsList').textContent(),/fixture-build/);});
test('newly rendered destructive control is never already armed',async t=>{const{page,state}=await setup(t);let button=page.locator('[data-ws-act=remove][data-alias=beta]');await button.click();assert.match(await button.textContent(),/Точно/);state.ws[1].path='fixture/other';await page.evaluate(()=>loadStatus());assert.equal(await button.textContent(),'Удалить');await button.click();await page.evaluate(()=>new Promise(r=>setTimeout(r,40)));assert.equal(state.requests.filter(x=>x[0]==='/api/workspaces').length,0);assert.match(await button.textContent(),/Точно/);const response=page.waitForResponse(r=>r.url().endsWith('/api/workspaces'));await button.click();await response;assert.equal(state.requests.filter(x=>x[0]==='/api/workspaces').length,1);});
test('unchanged poll preserves focus and visible confirmation',async t=>{const{page}=await setup(t);const button=page.locator('[data-ws-act=remove][data-alias=beta]');await button.click();await page.evaluate(()=>loadStatus());assert.match(await button.textContent(),/Точно/);assert.equal(await button.evaluate(b=>b===document.activeElement),true);});
test('secret is fetched only on demand and cleared when hidden',async t=>{const{page,state}=await setup(t);assert.equal(state.counts['/api/token']||0,0);await page.locator('#toggleTokBtn').click();await page.waitForFunction(()=>document.querySelector('#tokenInput').type==='text');assert.equal(await page.locator('#tokenInput').inputValue(),state.token);await page.locator('#toggleTokBtn').click();assert.equal(await page.locator('#tokenInput').inputValue(),'');assert.equal(state.counts['/api/token'],1);});
test('overlapping activity refreshes do not duplicate rows; zero ms is visible',async t=>{const{page,state}=await setup(t);let requests=0;state.overrides['/api/activity']=async route=>{requests++;await new Promise(r=>setTimeout(r,40));await route.fulfill({json:{items:[{id:2,kind:'tool',name:'read_file',detail:'',ok:true,ts:'12:01:01',ms:0}]}})};await page.evaluate(()=>Promise.all([pollActivity(),pollActivity(),pollActivity()]));assert.equal(requests,1);assert.equal(await page.locator('.log-row').count(),2);assert.match(await page.locator('.log-ms').first().textContent(),/0 ms/);});
test('invalid VPS port is not silently substituted',async t=>{const{page,state}=await setup(t);await page.locator('#toggleTunnelDrawer').click();await page.locator('#vpsPort').fill('0');await page.locator('#saveTunnelBtn').click();await page.evaluate(()=>new Promise(r=>setTimeout(r,40)));assert.equal(state.requests.filter(x=>x[0]==='/api/config').length,0);assert.equal(await page.locator('#vpsPort').getAttribute('aria-invalid'),'true');});
test('failed setting reverts to the last saved state',async t=>{const{page,state}=await setup(t);state.overrides['/api/config']=route=>route.fulfill({status:400,json:{error:'fixture: not saved'}});await page.locator('#chkScreen').click();await page.waitForFunction(()=>document.querySelector('#toast').textContent.includes('not saved'));assert.equal(await page.locator('#chkScreen').isChecked(),false);});
test('failed history read is distinct from empty history',async t=>{const{page,state}=await setup(t);state.overrides['/api/changes']=route=>route.fulfill({status:500,json:{error:'fixture IO'}});await page.evaluate(()=>loadChangesAndProcs());assert.equal(await page.locator('#cntChanges').textContent(),'?');assert.equal(await page.locator('[data-undo]').count(),0);});
test('workspace RO is sent as a desired state, not a second toggle',async t=>{const{page,state}=await setup(t);const response=page.waitForResponse(r=>r.url().endsWith('/api/workspaces'));await page.locator('[data-ws-act=toggle_ro][data-alias=beta]').click();await response;assert.deepEqual(state.requests.find(x=>x[0]==='/api/workspaces')[1],{action:'toggle_ro',alias:'beta',readonly:true});});
test('an unprobed tunnel is not described as verified HTTPS',async t=>{const{page}=await setup(t);assert.match(await page.locator('#tunText').textContent(),/HTTPS не проверен/);});
