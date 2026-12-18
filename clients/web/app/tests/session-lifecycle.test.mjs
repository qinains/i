import assert from 'node:assert/strict';
import {test} from 'node:test';
import {SessionController} from '../sessions.js';
import {Context} from '../plugins/vendor/cordis.js';
const record=id=>({id,workspaceId:'default',history:[{role:'system',content:'keep'}]});
test('lazy opens share a single read and refuse stale or closed session heads',async()=>{
  const context=new Context(),ready=Promise.withResolvers();let reads=0;
  const controller=new SessionController({validate_history(){}},{readSession:()=>{reads++;return ready.promise;}},{},context);
  const head={id:'cold',workspaceId:'default',revision:2,name:'cold',status:'idle'};
  const full={...head,...record(head.id),titleSource:'manual',connectionIdentity:'',connectionId:'',draft:'',transcript:[]};
  await controller.restore([],undefined,[head]);
  await assert.rejects(controller.save(head),/Invalid saved session/);
  const first=controller.openRecord(head.id),second=controller.openRecord(head.id);
  ready.resolve(full);
  assert.equal(await first,full);assert.equal(await second,full);assert.equal(reads,1);
  await controller.restore([],undefined,[{...head,revision:1}]);
  await assert.rejects(controller.openRecord(head.id),/another window/);
  await controller.restore([],undefined,[head]);
  const late=controller.openRecord(head.id);
  await controller.close(head.id);
  await assert.rejects(late,/closing/);
  assert.equal(controller.records.get(head.id),head);
  await context.fiber.dispose();
});
test('checkpoint absorbs a pending debounced transcript save',async()=>{
  const context=new Context();let writes=0;
  const controller=new SessionController({}, {commitSession:async()=>++writes},{},context);
  const session=record('stream');controller.records.set(session.id,session);
  controller.later(session);await controller.save(session);await controller.flush(session.id);
  assert.equal(writes,1);await context.fiber.dispose();
});

test('shutdown during lazy initialization closes the late adapter instead of publishing it', async () => {
  const ready = Promise.withResolvers(); const events = [];
  const entered=Promise.withResolvers(),context=new Context();
  const agent = {cancel(){},async close() { events.push('close'); }, free() { events.push('free'); }, import_history() { events.push('import'); }};
  const controller = new SessionController({create_workspace: () => {entered.resolve();return ready.promise;}}, {}, {},context);
  const record = {id: 'late', workspaceId: 'default', history: [{role: 'system', content: 'keep'}]};
  const starting = controller.agent(record);
  await entered.promise;
  const closing = controller.shutdown();
  await assert.rejects(controller.agent(record), /closing/u);
  ready.resolve(agent);
  await assert.rejects(starting, /closing/u); await closing;
  assert.deepEqual(events, ['close', 'free']); assert.equal(controller.agents.size, 0);
  await context.fiber.dispose();
});

test('session shutdown drains checkpoints and joins one close before freeing', async () => {
  const drain = Promise.withResolvers(), entered=Promise.withResolvers(),events = [],context=new Context();
  const controller = new SessionController({create_workspace:async()=>({import_history(){},cancel(){},async close() { events.push('close');entered.resolve(); await drain.promise; }, free() { events.push('free'); }})}, {}, {},context);
  await controller.agent(record('a'));
  const closing = controller.shutdown(); assert.equal(controller.shutdown(), closing);
  await entered.promise; assert.deepEqual(events, ['close']);
  drain.resolve(); const report = await closing;
  assert.deepEqual(report.errors, []); assert.deepEqual(events, ['close', 'free']);
  await context.fiber.dispose();
});

test('shutdown timeout reports retained adapter and does not free resources still in use', async () => {
  const release = Promise.withResolvers(); let freed = 0;
  const context=new Context(),controller = new SessionController({create_workspace:async()=>({import_history(){},cancel(){},close: () => release.promise, free() { freed++; }})}, {}, {},context);
  await controller.agent(record('blocked'));
  const report = await controller.shutdown({timeoutMs: 10});
  assert.equal(report.closed, false); assert.deepEqual(report.retained, ['blocked']); assert.equal(freed, 0);
  release.resolve(); await controller.close('blocked'); assert.equal(freed, 1);
  await context.fiber.dispose();
});

test('closing a never-activated session still flushes its deferred durable draft',async()=>{
  const context=new Context(),saved=[];
  const controller=new SessionController({create_workspace:async()=>{throw new Error('must not acquire');}},
    {async commitSession(record,revision){saved.push(record.draft);return revision+1;}},{},context);
  const session={...record('pending'),revision:0,draft:'keep this draft'};
  controller.records.set(session.id,session);controller.later(session);
  const starting=controller.agent(session);const closing=controller.close(session.id);
  await assert.rejects(starting,/closing/u);await closing;
  assert.deepEqual(saved,['keep this draft']);assert.equal(controller.timers.size,0);
  await context.fiber.dispose();
});
