'use strict';
const assert=require('node:assert/strict');
const {Ledger}=require('./agent.cjs');
const ws='123',admin='101', cfg={model:'6.3 Astra',effort:'Max'};
let mem=4096, seq=2000;
const db=new Ledger(':memory:',Date.now,{freeMemory:()=>mem*1048576});
const cmd=(op,s={})=>db.dispatchCommand(ws,op,s);
function begin(){
  const j=db.take(ws,admin,cfg);
  assert(j);
  db.event(ws,'arm',j);
  const receipt={...j,thread:'sim',conversationId:j.conversationId||String(++seq),userMessageId:String(++seq)};
  db.event(ws,'started',receipt);
  return receipt;
}
function end(j,answer='ok'){
  db.event(ws,'done',{...j,answerMessageId:String(++seq),answer});
}
try {
  assert.throws(()=>cmd('pipeline',{steps:[{id:'a',prompt:'a',needs:['a']}]}));
  const pipeline=cmd('pipeline',{steps:[
    {id:'a',prompt:'analyze'},{id:'b',prompt:'research'},
    {id:'code',prompt:'implement',needs:['a','b']},
    {id:'qa',prompt:'check',needs:['code'],review:'code'},
    {id:'deliver',prompt:'deliver',needs:['qa']}]});
  const status=()=>cmd('pipeline',{pipeline_id:pipeline.pipeline_id});
  const a=begin(), b=begin();
  end(b,'research done');db.tickPipelines(ws);
  assert.equal(db.take(ws,admin,cfg),null);
  end(a,'analysis done');db.tickPipelines(ws);
  const c=begin();assert.match(c.prompt,/analysis done/);assert.match(c.prompt,/research done/);
  end(c,'prototype');db.tickPipelines(ws);
  const reviewer=begin();end(reviewer,'fix line 9\nREVISE');db.tickPipelines(ws);
  const retry=begin();assert.equal(retry.agentId,c.agentId);assert.match(retry.prompt,/fix line 9/);
  end(retry,'fixed');db.tickPipelines(ws);
  const qa=begin();assert.equal(qa.agentId,reviewer.agentId);assert.match(qa.prompt,/fixed/);
  end(qa,'PASS');db.tickPipelines(ws);
  end(begin(),'final');
  assert.equal(status().state,'completed');assert.equal(status().steps.at(-1).answer,'final');
  assert.equal(db.take(ws,admin,cfg),null);
  assert.throws(()=>db.dispatchCommand('777','pipeline',{pipeline_id:pipeline.pipeline_id}));
  assert.throws(()=>cmd('spawn_batch',{items:[{name:'dup',prompt:'a'},{name:'dup',prompt:'b'}]}));
  assert.equal(db.take(ws,admin,cfg),null);
  cmd('budget',{max_parallel:1,min_free_mib:3000,credit_limit:2,credits_per_run:2,auto_close:true,reset:true});
  const batch=cmd('spawn_batch',{items:[{name:'one',prompt:'a'},{name:'two',prompt:'b'}]});
  mem=2500;assert.equal(db.take(ws,admin,cfg),null);mem=4096;
  const first=begin();assert.equal(first.autoClose,true);
  assert.equal(db.take(ws,admin,cfg),null);
  db.event(ws,'fail',{...first,error:'lost session'});
  assert.deepEqual(cmd('recover',{run_id:first.id}).awaitingObservation,[first.id]);
  const [obs]=db.liveSnapshot(ws,{main:{chat:admin,editor:true,config:cfg},tabs:[],tracking:[]},admin);
  assert.equal(obs.userMessageId,first.userMessageId);assert(!obs.prompt);
  end(obs,'restored');
  assert.equal(db.take(ws,admin,cfg),null);
  assert(cmd('diagnostics').issues.includes('estimated_credit_limit'));
  cmd('budget',{reset:true,credit_limit:0});
  end(begin());
  assert.equal(cmd('wait_all',{run_ids:batch.runIds}).runs[0].answer,'restored');
  const child=cmd('delegate',{parent:a.agentId,max_depth:1,name:'child',prompt:'test'});
  assert.throws(()=>cmd('delegate',{parent:child.runs[0].agentId,max_depth:5,name:'grand',prompt:'test'}));
  end(begin());
  cmd('handoff',{run_id:first.id,agent:a.agentId,prompt:'inspect'});
  assert.match(begin().prompt,/restored/);
  console.log('PASS dispatcher: DAG, revision, dependencies, workspace, atomic batch, RAM, estimated credits, recovery, wait_all, depth, handoff');
} finally {db.close();}
