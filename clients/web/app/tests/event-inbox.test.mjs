import {test} from 'node:test';
import assert from 'node:assert/strict';
import {harnessEvent,recoverInbox,validateInbox} from '../event-inbox.js';
import {createPluginBroker} from '../plugins/broker.js';
import {MemoryDirectory} from '../memory-fs.js';

test('plugin effects begin after approval and remain readable after a confirmed write',async()=>{
    const root=new MemoryDirectory(),secure=Object.getOwnPropertyDescriptor(globalThis,'isSecureContext');
    const previous=Object.getOwnPropertyDescriptor(globalThis,'navigator');
    const browser={storage:{getDirectory:async()=>root}};
    try{
        Object.defineProperty(globalThis,'navigator',{configurable:true,value:browser});
        globalThis.isSecureContext=true;
        const descriptor={pluginId:'fixture',publicName:'test',permissions:{workspace:'read-write'}};
        const steps=[];
        const context={workspaceId:'default',effects:{},approve:async()=>false,pauseBudget(){},beforeEffect(){steps.push('ready');}};
        const broker=createPluginBroker({snapshot:{workspaceId:'default',tools:[descriptor]},descriptor,context});
        const args={path:'notes.txt',text:'confirmed'};
        assert.match((await broker({id:1,op:'fs.write',args})).error,/write denied/);
        assert.deepEqual(steps,[]);
        assert.deepEqual(context.effects,{});
        context.approve=async()=>{steps.push('approved');return true;};
        // Approval alone cannot authorize an unlocked write to persistent storage.
        assert.match((await broker({id:2,op:'fs.write',args})).error,/Web Locks/);
        const workspace=await root.getDirectoryHandle('workspace');
        await assert.rejects(workspace.getFileHandle(args.path),{name:'NotFoundError'});
        assert.deepEqual(context.effects,{});
        assert.deepEqual(steps,['approved','ready']);
        steps.length=0;
        browser.locks={async request(name,{mode},run){
            assert.equal(name,'harness:files:default');
            steps.push(mode);
            return run();
        }};
        assert.equal((await broker({id:3,op:'fs.write',args})).ok,true);
        assert.deepEqual(steps,['approved','ready','exclusive']);
        assert.deepEqual(context.effects,{started:true});
        assert.equal((await broker({id:4,op:'fs.read',args:{path:args.path}})).result.text,args.text);
        assert.equal((await broker({id:5,op:'fs.list',args:{path:'.'}})).result.entries[0].path,args.path);
        assert.deepEqual(steps.slice(3),['shared','shared']);
    }finally{
        if(secure)Object.defineProperty(globalThis,'isSecureContext',secure);else delete globalThis.isSecureContext;
        if(previous)Object.defineProperty(globalThis,'navigator',previous);else delete globalThis.navigator;
    }
});

test('a failed effect is never replayed by a plugin in the same invocation',async()=>{
    const descriptor={pluginId:'fixture',publicName:'test',permissions:{storage:true}};
    const context={workspaceId:'default',effects:{}};
    let writes=0;
    const broker=createPluginBroker({snapshot:{workspaceId:'default',tools:[descriptor]},descriptor,context,
        store:{kvPut:async()=>{writes++;throw new Error('interrupted write');}}});
    for(let id=1;id<=2;id++)assert.equal((await broker({id,op:'kv.put',args:{key:'task',value:'payload'}})).ok,false);
    assert.equal(writes,1);
    assert.equal(context.effects.unknown,true);
});

test('invalid plugin origins, permissions and stale host calls do not begin effects',async()=>{
    const descriptor={pluginId:'fixture',publicName:'test',permissions:{workspace:'read'}};
    const context={workspaceId:'default',effects:{}};
    const open=snapshot=>createPluginBroker({snapshot,descriptor,context});
    assert.throws(()=>open({workspaceId:'other'}),/binding/);
    assert.throws(()=>open({workspaceId:'default',tools:[]}),/authorized/);
    const broker=open({workspaceId:'default',tools:[descriptor]});
    assert.match((await broker({id:1,op:'fs.write'})).error,/denied/);
    assert.match((await broker({id:2,op:'fs.read',args:{}})).error,/arguments/);
    assert.match((await broker({id:3,op:'kv.put'})).error,/denied/);
    assert.match((await broker({id:4,op:'unsupported'})).error,/Unsupported/);
    assert.match((await broker({id:4})).error,/sequence/);
    context.isActive=()=>false;
    assert.match((await broker({id:6})).error,/active/);
    assert.deepEqual(context.effects,{});
});

test('prompt plugin storage changes remain gated, including reset in automatic mode',async()=>{
    const descriptor={pluginId:'builtin.prompts',publicName:'settings',permissions:{storage:true}};
    const writes=[],context={workspaceId:'default',mode:'auto',effects:{},approve:()=>false,pauseBudget(){}};
    const store={kvPut:async()=>writes.push('put'),kvDelete:async()=>writes.push('delete'),kvGet:async()=>'saved'};
    const broker=createPluginBroker({snapshot:{workspaceId:'default',tools:[descriptor]},descriptor,context,store});
    let id=0;
    const run=(op,args)=>broker({id:++id,op,args});
    assert.equal((await run('kv.put',{key:'bad',value:'text'})).ok,false);
    assert.equal((await run('kv.put',{key:'system',value:'text'})).ok,false);
    assert.equal((await run('kv.delete',{key:'system'})).ok,false);
    assert.deepEqual(writes,[]);
    context.approve=(_,options)=>options.force===true;
    assert.equal((await run('kv.get',{key:'system'})).result.value,'saved');
    assert.equal((await run('kv.put',{key:'system',value:'text'})).ok,true);
    assert.equal((await run('kv.delete',{key:'system'})).ok,true);
    assert.deepEqual(writes,['put','delete']);
});

test('a saved user history row outranks a stale queue receipt, never model or cross-event text',()=>{
    const record={id:'one',transcript:[]};
    const first=harnessEvent(record,'turn','user_steering',{text:'do not write'});
    const second=harnessEvent(record,'turn','question_answered',{text:'answer'});
    record.history=[
        {role:'user',_steering_id:first.event_id,content:'do not write'},
        {role:'assistant',_steering_id:second.event_id,content:'answer'},
        {role:'user',_steering_id:'other',content:'answer'},
    ];
    assert.equal(recoverInbox(record,text=>text),true);
    assert.match(record.transcript[0].text,/Included locally; no confirmed model response/);
    assert.doesNotMatch(record.transcript[0].text,/Delivery not confirmed/);
    assert.match(record.transcript[1].text,/Delivery not confirmed/);
    assert.equal(recoverInbox(record,()=>assert.fail('never replay')),false);
    assert.equal(record.pendingMessages,undefined);
    assert.deepEqual(record.liveInputs,{});
});

test('interrupted tool receipts distinguish unknown effects from unstarted calls and cannot replay',()=>{
    const record={id:'session',eventTurn:'active',mode:'auto',transcript:[],journal:{calls:[
        {id:'done',status:'finished'},{id:'unknown',status:'executing'},
        {id:'approval',status:'waiting_approval'},{id:'pending',status:'pending'},
        {id:'question',status:'waiting_user'},
    ]}};
    const previous=harnessEvent(record,'previous','tool_finished',{callId:'unknown'});
    assert.equal(recoverInbox(record,()=>assert.fail('no input')),true);
    assert.equal(record.eventInbox[0],previous);
    assert.deepEqual(record.eventInbox.slice(1).map(row=>[row.turn_id,row.kind,row.call_id]),[
        ['active','tool_unknown','unknown'],['active','approval_superseded','approval'],
        ['active','tool_skipped','approval'],['active','tool_skipped','pending'],
        ['active','tool_cancelled','question'],
    ]);
    assert.equal(record.recoveryApproval,true);
    assert.equal(record.queuePaused,true);
    assert.match(record.transcript[0].text,/unknown.*not replayed/i);
    assert.equal(recoverInbox(record,()=>assert.fail('no input')),false);
    assert.equal(record.eventInbox.length,6);
    assert.equal(record.pendingMessages,undefined);
    validateInbox(record);
});

test('event categories filter before taking the latest 20, and do not expose tool labels',async()=>{
    const {eventSummary}=await import('../event-inbox.js');
    const record={id:'hidden'};
    harnessEvent(record,'turn','tool_started',{callId:'secret',toolName:'internal'});
    harnessEvent(record,'turn','approval_superseded');
    harnessEvent(record,'turn','goal_paused');
    harnessEvent(record,'turn','question_answered',{questionId:'secret',text:'not public'});
    for(let i=0;i<30;i++)harnessEvent(record,'turn','network_restored');
    assert.equal(eventSummary(record,'tool'),'#1 tool_started');
    assert.equal(eventSummary(record,'tools'),'#1 tool_started');
    assert.equal(eventSummary(record,'approval'),'#2 approval_superseded');
    assert.equal(eventSummary(record,'approvals'),'#2 approval_superseded');
    assert.equal(eventSummary(record,'goal'),'#3 goal_paused');
    assert.equal(eventSummary(record,'question'),'#4 question_answered · queued');
    assert.equal(eventSummary(record,'network').split('\n').length,20);
    assert.throws(()=>eventSummary(record,'other'),/Usage/);
});

test('events is a bounded local status view, not an export of payloads or untrusted IDs',async()=>{
    const {eventSummary}=await import('../event-inbox.js');
    const record={id:'SECRET session'};
    assert.match(eventSummary(record),/No events/);
    for(let i=0;i<24;i++)harnessEvent(record,'SECRET turn','network_restored');
    harnessEvent(record,'SECRET turn','user_supplement',{text:'SECRET text'});
    harnessEvent(record,'SECRET turn','tool_unknown',{callId:'SECRET call'});
    const before=structuredClone(record),visible=eventSummary(record);
    assert.match(visible,/#25 .*user_supplement.*queued/);
    assert.match(visible,/#26 .*tool_unknown.*inspect/i);
    assert.doesNotMatch(visible,/SECRET|#1 /);
    assert.deepEqual(record,before);
    record.eventInbox[0].kind='SECRET fake';
    assert.throws(()=>eventSummary(record),/Invalid session event/);
});

test('one ordered session inbox retains live input through rollover; recovery never dispatches it',()=>{
    const record={id:'one',transcript:[]},goal={objective:'private details'};
    const event=harnessEvent(record,'turn','user_steering',{goal,text:'read only',interrupts:true});
    assert.equal(event.sequence,1);
    assert.equal(event.consumed,false);
    assert.ok(!JSON.stringify(event).includes('read only'));
    assert.deepEqual(record.liveInputs,{[event.event_id]:'read only'});
    goal.amendments=[{}];
    for(let i=0;i<520;i++)harnessEvent(record,'turn','tool_started',{goal,callId:'tool'});
    const included=harnessEvent(record,'turn','question_answered',{goal,questionId:'q',text:'redact this'});
    included.status='included';included.consumed=true;
    const copy=structuredClone(record);
    assert.equal(copy.eventInbox.length,512);
    assert.equal(copy.eventInbox[0].event_id,event.event_id);
    assert.equal(copy.eventInbox.at(-1).sequence,522);
    assert.equal(copy.eventInbox.at(-1).goal_id,event.goal_id);
    assert.equal(copy.eventInbox.at(-1).goal_revision,2);
    assert.ok(!JSON.stringify(copy.eventInbox).includes('private details'));
    validateInbox(copy);
    assert.equal(recoverInbox(copy,text=>text.replace('redact this','[redacted]')),true);
    assert.match(copy.transcript[0].text,/Delivery not confirmed.*Not replayed/);
    assert.match(copy.transcript[1].text,/Included locally/);
    assert.match(copy.transcript[1].text,/\[redacted\]/);
    assert.deepEqual(copy.liveInputs,{});
    assert.equal(copy.eventInbox[0].status,'review');
    assert.equal(copy.eventInbox[0].consumed,true);
    assert.equal(recoverInbox(copy,()=>assert.fail('duplicate')),false);
    validateInbox(copy);
});

test('malformed, cross-session or duplicate events cannot be used for recovery',()=>{
    const record={id:'a'};
    harnessEvent(record,'one','question_created',{questionId:'id',questionKind:'decision'});
    harnessEvent(record,'one','question_skipped',{text:'Skipped',interrupts:true,questionId:'id'});
    validateInbox(record);
    for(const patch of [{session_id:'other'},{kind:'forged'},{event_id:record.eventInbox[0].event_id},
        {sequence:1},{consumed:'true'},{interrupts:1},{question_kind:'sensitive'},{goal_id:'bad'},{call_id:4}]){
        const copy=structuredClone(record);
        Object.assign(copy.eventInbox[1],patch);
        assert.throws(()=>validateInbox(copy),/Invalid session event/);
    }
    assert.throws(()=>validateInbox({...record,liveInputs:{}}),/Invalid session event/);
    assert.throws(()=>validateInbox({...record,eventInbox:{}}),/Invalid event inbox/);
    assert.throws(()=>harnessEvent(record,'one','forged'),/Unsupported/);
    record.eventInbox.at(-1).sequence=Number.MAX_SAFE_INTEGER;
    assert.throws(()=>harnessEvent(record,'one','network_lost'),/sequence/);
    record.eventInbox=Array(512).fill({sequence:2,status:'queued'});
    assert.throws(()=>harnessEvent(record,'one','network_restored'),/unconfirmed/);
});
