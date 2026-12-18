import test from 'node:test';
import assert from 'node:assert/strict';
import {SessionRevisionConflict} from '../state/store.js';
import {legacyWorkspace} from '../state/migration.js';
import {validateSession} from '../state/records.js';
import {SessionController} from '../sessions.js';

test('remote commits advance inactive revisions without reading history or media',async()=>{
    const head={id:'a',workspaceId:'default',connectionId:'',connectionIdentity:'',revision:1,status:'idle'};
    const next={...head,revision:2,deferable:true};
    const controller=new SessionController(null,{readSessionHead:async()=>next,readSession:()=>assert.fail('hydration')},{},new Context());
    await controller.restore([],undefined,[head]);
    assert.equal(await controller.refreshCommitted('a',2),next);
    assert.ok(controller.deferred.has(next));
    assert.equal(controller.records.get('a').revision,2);
});

test('focus reconciles missed commits and postpones hydration until the draft is clear',async()=>{
    const record={id:'a',workspaceId:'default',name:'Draft',titleSource:'manual',connectionId:'',connectionIdentity:'',draft:'local',revision:1,history:[],transcript:[],status:'idle'};
    const newer={...record,revision:2,draft:''};
    let reads=0;
    const controller=new SessionController(null,{readSessionHead:async()=>newer,readSession:async()=>{reads++;return newer;}},{},new Context());
    controller.records.set('a',record);
    await controller.checkHeads();
    assert.equal(reads,0);
    assert.equal(controller.hints.get('a'),2);
    record.draft='';
    clearTimeout(controller.syncTimer);
    await controller.drainHints();
    assert.equal(reads,1);
    assert.equal(controller.records.get('a'),newer);
});

test('a remote commit cannot replace a draft typed during hydration',async()=>{
    const record={id:'a',workspaceId:'default',name:'Draft',titleSource:'manual',connectionId:'',connectionIdentity:'',draft:'',revision:1,history:[],transcript:[],status:'idle'};
    const newer={...record,revision:2};
    const controller=new SessionController(null,{readSession:async()=>newer},{},new Context());
    controller.records.set(record.id,record);
    const pending=controller.refreshCommitted('a',2);
    record.draft='unsaved';
    assert.equal(await pending,undefined);
    assert.equal(controller.records.get('a'),record);
    record.draft='';
    newer.mode='auto';
    assert.equal(await controller.refreshCommitted('a',2),undefined);
    newer.mode='ask';
    assert.equal(await controller.refreshCommitted('a',2),newer);
    await assert.rejects(controller.save(record),SessionRevisionConflict);
});
import {Context} from '../plugins/vendor/cordis.js';
test('overlapping directory refreshes reuse a single agent initialization',async()=>{
    let release,created=0;const gate=new Promise(resolve=>release=resolve),instances=[];
    const Agent={create_workspace:async()=>{created++;await gate;const agent={import_history(){},cancel(){},async close(){},free(){}};instances.push(agent);return agent;}};
    const record={id:'init',workspaceId:'default',history:[{role:'system',content:'system'}]};
    const context=new Context(),controller=new SessionController(Agent,{},{},context),first=controller.agent(record),second=controller.agent(record);
    release();const [a,b]=await Promise.all([first,second]);assert.equal(created,1);assert.equal(a,b);assert.equal(controller.agents.get(record.id),a);
    await controller.shutdown();await context.fiber.dispose();
});
test('a saved new conversation restores before its lazy model history is initialized',async()=>{
    const errors=[],record={id:'a',workspaceId:'default',name:'Draft',titleSource:'manual',connectionId:'',connectionIdentity:'',draft:'keep draft',revision:1,history:[],transcript:[{type:'system',text:'keep display'}],status:'idle'};
    const controller=new SessionController({validate_history:json=>{assert.notEqual(json,'[]','WASM requires a system message, unlike an uninitialized conversation');}}, {}, {error:error=>errors.push(error)},new Context());
    await controller.restore([record]);assert.equal(controller.records.get('a'),record);assert.deepEqual(errors,[]);
});
test('invalid nonempty model history is retained but not opened and reports only its failure stage',async()=>{
    const errors=[],record={id:'a',workspaceId:'default',name:'Draft',titleSource:'manual',connectionId:'',connectionIdentity:'',draft:'',revision:1,history:[{role:'user',content:'PRIVATE'}],transcript:[],status:'idle'};
    const original=structuredClone(record);
    const controller=new SessionController({validate_history:()=>{throw new Error('PRIVATE');}}, {}, {error:error=>errors.push(error)},new Context());
    await controller.restore([record]);assert.equal(controller.records.size,0);assert.deepEqual(record,original);
    assert.match(errors[0].message,/stage: history/);assert.ok(!errors[0].message.includes('PRIVATE'));
});
test('legacy labels map to one default directory without pretending files are isolated',()=>{
    const values={i_workspaces:JSON.stringify({A:{},B:{}}),i_current_workspace:'B'};
    assert.deepEqual(legacyWorkspace({getItem:key=>values[key]}),{source:'i_workspaces',version:1,name:'B',labels:['A','B']});
});
test('corrupt transcript data is rejected before rendering',()=>{
    assert.throws(()=>validateSession({id:'a',workspaceId:'default',name:'a',connectionId:'',connectionIdentity:'',draft:'',revision:1,history:[],transcript:[null],status:'idle'}),/Invalid/);
});
test('old sessions default to ask while unknown persisted execution modes are rejected',()=>{
    const record={id:'a',workspaceId:'default',name:'a',connectionId:'',connectionIdentity:'',draft:'',revision:1,history:[],transcript:[],status:'idle'};
    assert.equal(validateSession(record).mode??'ask','ask');assert.equal(validateSession({...record,mode:'auto'}).mode,'auto');assert.throws(()=>validateSession({...record,mode:'unsafe'}),/Invalid/);
});
test('a transient write error retains the draft and does not poison the next save',async()=>{
    const context=new Context();let writes=0;
    const controller=new SessionController(null,{commitSession:async(record,revision)=>{
        if(++writes===2)throw new DOMException('temporary abort','AbortError');
        if(writes===3)assert.equal(record.draft,'retained');
        return revision+1;
    }},{},context);
    const record=await controller.create('default','Draft');record.draft='retained';
    await assert.rejects(controller.save(record),{name:'AbortError'});
    assert.equal(record.revision,1);assert.equal(controller.failed.has(record.id),true);
    await controller.flush(record.id);
    assert.equal(writes,3);assert.equal(record.revision,2);assert.equal(controller.failed.has(record.id),false);
    await context.fiber.dispose();
});
test('a revision conflict blocks queued and later saves without overwriting newer state',async()=>{
    const context=new Context();let writes=0;
    const controller=new SessionController(null,{commitSession:async(_,revision)=>{
        if(++writes===2)throw new SessionRevisionConflict();return revision+1;
    }},{},context);
    const record=await controller.create('default','Draft');
    const results=await Promise.allSettled([controller.save(record),controller.save(record)]);
    assert.ok(results.every(result=>result.status==='rejected'&&result.reason instanceof SessionRevisionConflict));
    await assert.rejects(controller.flush(record.id),SessionRevisionConflict);
    assert.equal(writes,2);assert.equal(record.revision,1);
    await context.fiber.dispose();
});
