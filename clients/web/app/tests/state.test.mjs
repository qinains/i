import test from 'node:test';
import assert from 'node:assert/strict';
import {SessionRevisionConflict} from '../state/store.js';
import {legacyWorkspace} from '../state/migration.js';
import {validateSession} from '../state/records.js';
import {SessionController} from '../sessions.js';
import {TaskController} from '../task-controller.js';
import {goalCommand} from '../goal.js';

test('remote commits advance inactive revisions without reading history or media',async()=>{
    const head={id:'a',workspaceId:'default',connectionId:'',connectionIdentity:'',revision:1,status:'idle'};
    const next={...head,revision:2,deferable:true};
    const controller=new SessionController(null,{readSessionHead:async()=>next,readSession:()=>assert.fail('hydration')},{},new Context());
    await controller.restore([],undefined,[head]);
    next.deferable=false;
    assert.equal(await controller.refreshCommitted('a',2),undefined);
    assert.equal(controller.records.get('a'),head);
    next.deferable=true;
    assert.equal(await controller.refreshCommitted('a',2),next);
    assert.ok(controller.deferred.has(next));
    assert.equal(controller.records.get('a').revision,2);
});

test('focus rejects stale or unfinished checkpoints and rechecks drafts after preparing attachments',async()=>{
    const active={id:'a',workspaceId:'default',connectionId:'',connectionIdentity:'',name:'Draft',
        titleSource:'manual',draft:'',revision:1,history:[],transcript:[],status:'idle'};
    const ready={...active,revision:2,history:[{role:'system',content:'policy'}],
        pendingMessages:[{id:'one',visible:'inspect',blocks:[],connectionId:'',connectionIdentity:''}]};
    let remote,intervene;
    const context=new Context(),checks=[],errors=[];
    const controller=new SessionController({validate_history:text=>checks.push(JSON.parse(text))},{
        readWorkingSession:async()=>remote,
        prepareSession:async record=>{intervene?.();return {record};},
    },{error:error=>errors.push(error.message)},context);
    controller.records.set(active.id,active);
    controller.scopes.set(active.id,{close:async()=>{throw Error('close failed');}});
    for(const invalid of [{id:'b'},{workspaceId:'other'},{revision:1},{status:'approval'},{journal:{}}]){
        remote={...ready,...invalid};
        assert.equal(await controller.refreshCommitted('a',2),undefined);
    }
    assert.deepEqual(checks,[]);
    remote=ready;
    intervene=()=>{active.draft='typed';};
    assert.equal(await controller.refreshCommitted('a',2),undefined);
    assert.equal(controller.records.get('a').draft,'typed');
    active.draft='';
    intervene=()=>{active.revision=2;};
    assert.equal(await controller.refreshCommitted('a',2),undefined);
    assert.equal(controller.records.get('a'),active);
    intervene=null;
    remote={...ready,revision:3};
    assert.equal(await controller.refreshCommitted('a',3),remote);
    assert.equal(remote.queuePaused,true);
    assert.equal(controller.scopes.size,0);
    assert.deepEqual(errors,['close failed']);
    assert.deepEqual(checks,[ready.history,ready.history,ready.history]);
    await context.fiber.dispose();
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

test('a changed mode or connection during tab handoff requires review without hydration or replay',async()=>{
    for(const change of [{mode:'auto'},{connectionId:'other'},{connectionIdentity:'private'}]){
        const head={workspaceId:'default',connectionId:'',connectionIdentity:'',mode:'ask',revision:1};
        const local={...head,id:'a',name:'Draft',draft:'',titleSource:'manual',history:[],transcript:[],status:'idle'};
        const remote={...local,...change,revision:2},errors=[];
        const context=new Context();
        const controller=new SessionController(null,{readSession:async()=>remote,
            prepareSession:()=>assert.fail('automatic handoff'),commitSession:()=>assert.fail('automatic save')},
            {error:e=>errors.push(e.message)},context);
        controller.remote.set(local.id,head);
        await controller.watchOwner(local.id,head);
        assert.equal(controller.records.size,0);
        assert.match(errors[0],/review.*reload/i);
        assert.doesNotMatch(errors[0],/private/);
        controller.records.set(local.id,local);
        for(let i=0;i<2;i++)assert.equal(await controller.refreshCommitted(local.id,2),undefined);
        assert.equal(errors.length,2,'warn each observer once, not on every focus');
        assert.equal(controller.records.get(local.id),local);
        await context.fiber.dispose();
    }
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

test('tab handoff re-reads the owner checkpoint and pauses pending work after normal close or interruption',async t=>{
    const navigatorDescriptor=Object.getOwnPropertyDescriptor(globalThis,'navigator');
    t.after(()=>{
        if(navigatorDescriptor)Object.defineProperty(globalThis,'navigator',navigatorDescriptor);
        else delete globalThis.navigator;
    });
    for(const outcome of ['closed','interrupted','changed','unavailable']){
        const lease=Promise.withResolvers(),notify=Promise.withResolvers(),messages=[],saved=[];
        const locks={async request(_id,{ifAvailable},fn){
            if(ifAvailable)return fn(null);
            await lease.promise;
            return fn({});
        }};
        Object.defineProperty(globalThis,'navigator',{configurable:true,value:{locks}});
        const record={id:'a',workspaceId:'default',connectionId:'',connectionIdentity:'',name:'Draft',
            titleSource:'manual',draft:'',revision:1,history:[],transcript:[],status:'running',mode:'ask'};
        const latest={...record,step:'[step 4]',revision:2,status:'idle',
            pendingMessages:[{id:'one',visible:'review this',blocks:[],connectionId:'',connectionIdentity:''}]};
        if(outcome==='interrupted')Object.assign(latest,{status:'running',eventTurn:'active',
            transcript:[{type:'assistant',text:'partial',pending:true}],
            journal:{calls:[{id:'write',status:'executing'},{id:'q',status:'waiting_user'}],
                assistant:{tool_calls:[{id:'q',function:{name:'ask_user',arguments:JSON.stringify({question:'Pick one'})}}]}}});
        if(outcome==='changed')latest.mode='auto';
        const context=new Context();
        const controller=new SessionController({recover_history:()=>'[]'},
            {readSession:async()=>{
                if(outcome==='unavailable')throw Error('unable to read');
                return structuredClone(latest);
            },commitSession:async(row,rev)=>{saved.push(row);return rev+1;}},
            {error:e=>{messages.push(e.message);notify.resolve();}},context);
        controller.observeCommits(result=>notify.resolve(result));
        await controller.restore([record]);
        assert.ok(controller.remote.has(record.id));
        assert.equal(controller.records.size,0);
        for(const hint of [{id:1,revision:2},{id:'a',revision:'2'},{id:'a',revision:1}]){
            controller.channel.onmessage({data:hint});
            assert.equal(controller.hints.size,0);
        }
        controller.channel.onmessage({data:{id:'a',revision:2,mode:'auto'}});
        lease.resolve();
        const result=await notify.promise;
        if(outcome==='unavailable'){
            assert.deepEqual(messages,['unable to read']);
            assert.equal(controller.records.size,0);
        }else if(outcome==='changed'){
            assert.match(messages[0],/review.*reload/i);
            assert.equal(controller.records.size,0);
        }else{
            assert.deepEqual(messages,[]);
            assert.equal(controller.remote.size,0);
            assert.equal(result.mode,'ask');
            assert.equal(result.step,4);
            assert.equal(result.queuePaused,true);
            assert.equal(result.pendingMessages[0].visible,'review this');
            if(outcome==='interrupted'){
                assert.equal(result.status,'interrupted');
                assert.equal(result.journal,null);
                assert.equal(result.recoveryApproval,true);
                assert.match(result.transcript[0].text,/interrupted/);
                assert.ok(result.transcript.some(row=>row.dialogue==='question'&&row.text.includes('Pick one')));
                assert.deepEqual(result.eventInbox.map(row=>row.kind),['tool_unknown','tool_cancelled']);
            }
        }
        assert.equal(saved.length,Number(outcome==='interrupted'));
        await context.fiber.dispose();
    }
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
    await controller.flush();
    assert.equal(writes,3);assert.equal(record.revision,2);assert.equal(controller.failed.has(record.id),false);
    await context.fiber.dispose();
});

test('a late owner release or attachment preparation cannot restore a retired session',async()=>{
    const context=new Context(),errors=[];
    const record={id:'a',workspaceId:'default',connectionId:'',connectionIdentity:'',name:'Draft',
        titleSource:'manual',draft:'',revision:1,history:[],transcript:[],status:'idle'};
    const controller=new SessionController(null,{
        readSession:()=>assert.fail('stale lease must not read the conversation'),
        prepareSession:async row=>{controller.closingSessions.add(row.id);return {record:row,bytes:0};},
    },{error:error=>errors.push(error)},context);
    controller.remote.set(record.id,record);
    await controller.watchOwner(record.id,{...record});
    await controller.restore([record]);
    assert.equal(controller.records.size,0);
    assert.deepEqual(errors,[]);
    await context.fiber.dispose();
});

test('focus never hydrates private or actively saving sessions; failed storage reads are reported',async()=>{
    let attempts=0;
    const context=new Context(),errors=[];
    const controller=new SessionController(null,{readSessionHead:async()=>{attempts++;throw Error('disk');}},
        {error:error=>errors.push(error.message)},context);
    controller.records.set('private',{workspaceId:'temp-'+crypto.randomUUID()});
    controller.records.set('busy',{workspaceId:'default'});
    controller.writes.add('busy');
    await controller.checkHeads();
    assert.equal(attempts,0);
    controller.writes.delete('busy');
    await controller.checkHeads();
    assert.equal(attempts,1);
    assert.deepEqual(errors,['disk']);
    await context.fiber.dispose();
    await controller.checkHeads();
    assert.equal(attempts,1);
});
test('a session fork after handoff pins the revision and does not reuse approvals or queue entries, and previews images as labels',async()=>{
    const context=new Context(),calls=[];
    const source={id:'old',workspaceId:'default',name:'Review',revision:4,mode:'auto',contextFolds:{},
        connectionId:'fixture',connectionIdentity:'configured',history:[],taskCard:{label:'draft'},
        pendingMessages:[{visible:'stale'}],recoveryApproval:true};
    const branch={outputs:['output'],folds:{},history:[
        {role:'system',content:'policy'},{role:'user',content:'inspect'},
        {role:'assistant',content:[{type:'text',text:'redact'},{type:'image_url',image_url:'data:SECRET'}]},
        {role:'user',content:'hidden',_i_verification:true}]};
    const controller=new SessionController({fork_history:()=>JSON.stringify(branch)},
        {commitSession:async(record,revision,{fork})=>{
            calls.push([record.id,revision,fork]);
            if(calls.length===1)throw new SessionRevisionConflict();
            return 1;
        }},{},context);
    controller.records.set(source.id,source);
    await assert.rejects(controller.fork(source,2),SessionRevisionConflict);
    assert.deepEqual([...controller.records.keys()],[source.id]);
    assert.equal(controller.conflicts.size,0);
    const result=await controller.fork(source,2,text=>text.replace('redact','[removed]'));
    assert.deepEqual(calls.at(-1),[result.id,0,{id:'old',revision:4,outputs:['output']}]);
    assert.equal(result.mode,'ask');
    assert.equal(result.recoveryApproval,undefined);
    assert.equal(result.pendingMessages,undefined);
    assert.deepEqual(result.transcript.slice(0,2).map(row=>row.text),['inspect','[removed] [Image]']);
    assert.match(result.transcript.at(-1).text,/no tools or approvals/);
    result.taskCard.label='new';
    assert.equal(source.taskCard.label,'draft');
    await context.fiber.dispose();
});

function queuedDocument(t){
    const context=new Context(),writes=[],reads=[],sent=[];
    const gate=Promise.withResolvers(),started=Promise.withResolvers();
    const record={id:'one',workspaceId:'default',revision:7,history:[],status:'idle',mode:'ask',draft:'/goal history',
        goal:{objective:'Local document',done:false,webDocument:{count:1,version:1,taskCount:1}}};
    const config={base_url:'http://127.0.0.1:4173/mock/v1',protocol:'openai',model:'fixture',transport:'direct'};
    let head=record.revision;
    const sessions=new SessionController(null,{
        async commitSession(row,revision,{goalRows}){
            writes.push([revision,row.draft,goalRows?.[0]?.review?.kind]);
            if(writes.length===1){started.resolve();await gate.promise;}
            if(revision!==head)throw new SessionRevisionConflict();
            return ++head;
        },
        async goalRows(id,start,end,revision){
            reads.push(revision);
            if(revision!==head)throw new SessionRevisionConflict();
            return [{index:0,version:1,task:{id:1,priority:1},text:'- [ ] P1 inspect once\n'}];
        },
    },{},context);
    sessions.records.set(record.id,record);
    const tasks=new TaskController({sessions:()=>sessions,online:()=>true,connection:()=>({id:'local',config})});
    tasks.send=async(_,prompt)=>{sent.push(prompt);return true;};
    t.after(async()=>{gate.resolve();await context.fiber.dispose();});
    return {record,sessions,config,reads,writes,sent,started,gate,
        run:(arg,options)=>goalCommand(record,arg,{sessions,tasks,...options})};
}

test('document commands drain a pending draft before pinning the local revision',async t=>{
    const {record,sessions,reads,writes,sent,gate,run}=queuedDocument(t);
    sessions.later(record);
    const pending=run('history');
    assert.equal(sessions.timers.has(record.id),false);
    assert.deepEqual(reads,[]);
    await assert.rejects(run('clear'),/Wait for the goal document save/);
    gate.resolve();
    assert.match(await pending,/v1 #1: - \[ \] P1 inspect once/);
    assert.deepEqual(reads,[8]);
    assert.deepEqual(writes,[[7,'/goal history',undefined]]);
    assert.deepEqual(sent,[]);
});

test('document dispatch waits for an in-flight save and checkpoints exactly one attempt',async t=>{
    const {record,sessions,started,reads,writes,sent,gate,run}=queuedDocument(t);
    record.draft='/goal send-doc v1 #1 --current';
    const saving=sessions.save(record);await started.promise;
    const pending=run('send-doc v1 #1 --current');
    gate.resolve();await saving;await pending;
    assert.deepEqual(reads,[8]);
    assert.deepEqual(writes.map(([rev,,kind])=>[rev,kind]),[[7,undefined],[8,'attempt'],[9,'returned']]);
    assert.equal(sent.length,1);assert.match(sent[0],/inspect once/);
});

for(const change of ['conflict','model','draft','tab'])test(`document dispatch stops on ${change} during draft save`,async t=>{
    const {record,sessions,config,started,reads,writes,sent,gate,run}=queuedDocument(t);
    const goal=record.goal;
    record.draft='/goal send-doc v1 #1 --current';
    const saving=sessions.save(record);await started.promise;
    let current=true;
    const pending=run('send-doc v1 #1 --current',{isCurrent:()=>current});
    if(change==='model')config.model='other';
    if(change==='draft')record.draft='unsent edit';
    if(change==='tab')current=false;
    if(change==='conflict'){
        gate.reject(new SessionRevisionConflict());
        await assert.rejects(saving,SessionRevisionConflict);
        await assert.rejects(pending,SessionRevisionConflict);
        await assert.rejects(run('history'),SessionRevisionConflict);
        assert.equal(record.revision,7);
    }else{
        gate.resolve();await saving;
        await assert.rejects(pending,/changed/i);
    }
    assert.equal(record.goal,goal);assert.equal(writes.length,1);
    assert.deepEqual(reads,[]);assert.deepEqual(sent,[]);
    if(change==='draft')assert.equal(record.draft,'unsent edit');
});

test('a large paused goal waits for its own composer write before indexing',async t=>{
    const {record,sessions,gate,started,writes,sent,run}=queuedDocument(t);
    const command='--paused - [ ] P1 new\n'+'x'.repeat(8192);
    record.goal=null;record.draft='/goal '+command;
    const saving=sessions.save(record);await started.promise;
    const pending=run(command);
    gate.resolve();await saving;
    assert.match(await pending,/saved and paused/);
    assert.equal(record.goal.webDocument.taskCount,1);
    assert.deepEqual(writes.map(([revision])=>revision),[7,8]);
    assert.deepEqual(sent,[]);
});

test('a batch cannot adopt a new model while waiting for the composer save',async t=>{
    const {record,sessions,config,reads,writes,sent,gate,run}=queuedDocument(t);
    const command=`send-doc --run v1 --current --accept-files\n#1 ${'a'.repeat(64)} result.txt`;
    record.draft='/goal '+command;sessions.later(record);
    const pending=run(command,{fileScope:()=>assert.fail('unexpected file check')});
    config.model='different';gate.resolve();
    await assert.rejects(pending,/sending conditions changed/);
    assert.equal(writes.length,1);assert.deepEqual(reads,[]);assert.deepEqual(sent,[]);
});

test('restore opens the picker synchronously and rejects a tab switch during the save',async t=>{
    const {record,sessions,gate,started,run,writes,sent}=queuedDocument(t);
    record.goal=null;record.draft='/goal restore-doc --readonly';
    sessions.later(record);
    let picked=false,current=true;
    sessions.store.withGoalImport=()=>assert.fail('unexpected staging');
    const pending=run('restore-doc --readonly',{isCurrent:()=>current,pickVolumes(){picked=true;return [{}];}});
    assert.ok(picked);await started.promise;
    current=false;gate.resolve();
    await assert.rejects(pending,/idle persistent session/);
    assert.equal(record.goal,null);assert.equal(writes.length,1);assert.deepEqual(sent,[]);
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
