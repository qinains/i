import {test} from 'node:test';
import assert from 'node:assert/strict';
import {TaskController} from '../task-controller.js';
import {connectionIdentity} from '../sessions.js';
import {goalCommand} from '../goal.js';

function fixture(save=async()=>{},view={}){
    const record={id:'one',workspaceId:'default',mode:'ask',status:'idle',draft:'keep draft',composerBlocks:[],transcript:[]};
    const agent={cancel(){}};
    const config={base_url:'http://127.0.0.1:4173/mock/v1',protocol:'openai',model:'fixture',transport:'direct'};
    const sessions={conflicts:new Map(),save,flush:async()=>{},later(){},agent:async()=>agent,configure:async()=>agent};
    const tasks=new TaskController({sessions:()=>sessions,blocked:()=>false,changed(){},focus(){},append(){},report(){},refresh:async()=>{},
        online:()=>true,redact:text=>text,title(){},connection:()=>({id:'fixture',config}),plugins:async()=>({}),draftCleared(){assert.fail('no durable message was admitted');},...view},async(_id,fn)=>fn());
    return {tasks,record,sessions,config};
}

test('runtime decisions accept supplements, isolate sessions and cancel without approving',async()=>{
    const {tasks,record}=fixture();
    record.mode='auto';
    const replies=[];
    const done=await tasks.run(record,async()=>{
        assert.deepEqual(tasks.sessionActivity(record),{phase:'running',queued:0});
        const choice=tasks.ask(record.id,{question:'Route?',options:['Short','Scenic']});
        assert.deepEqual(tasks.sessionActivity(record),{phase:'question',queued:0});
        assert.deepEqual(tasks.sessionActivity({id:'other'}),{phase:'idle',queued:0});
        tasks.settleQuestion('other',{choice:0});
        tasks.settleQuestion(record.id,{choice:1,text:'x'.repeat(2049)});
        assert.ok(tasks.pendingQuestion);
        assert.equal(tasks.pendingApproval,undefined);
        tasks.settleQuestion(record.id,{choice:1,text:'quiet'});
        replies.push(await choice);
        const open=tasks.ask(record.id,{question:'Which city?'});
        tasks.settleQuestion(record.id,{choice:0});
        assert.ok(tasks.pendingQuestion);
        tasks.settleQuestion(record.id,{text:'Shanghai'});
        replies.push(await open);
        const last=tasks.ask(record.id,{question:'More?'});
        tasks.cancel(record.id);
        replies.push(await last);
    });
    assert.equal(done,false);
    assert.deepEqual(replies,[{choice:1,text:'quiet'},{text:'Shanghai'},null]);
});

test('auto mode cannot approve effects during interrupted recovery',async()=>{
    const {tasks,record}=fixture(),waiting=Promise.withResolvers();
    Object.assign(record,{mode:'auto',recoveryApproval:true});
    const task=tasks.run(record,async()=>{
        const answer=tasks.approve(record.id,'Write file');
        waiting.resolve();
        assert.equal(await answer,false);
    });
    await waiting.promise;
    assert.equal(record.status,'approval');
    tasks.cancel(record.id);
    assert.equal(await task,false);
    assert.equal(record.recoveryApproval,true);
    assert.equal(await tasks.run(record,async()=>{}),true);
    assert.equal(record.recoveryApproval,undefined);
    assert.equal(record.mode,'auto');
});

test('approval belongs to the admitted task and only its session can accept it',async()=>{
    const {tasks,record}=fixture(),waiting=Promise.withResolvers();
    const task=tasks.run(record,async()=>{
        const result=tasks.approve(record.id,'Write file');waiting.resolve();assert.equal(await result,true);
    });
    await waiting.promise;
    assert.equal(record.status,'approval');
    assert.deepEqual(tasks.pendingApproval,{id:'one',description:'Write file'});
    tasks.settleApproval(true,'other');assert.equal(record.status,'approval');
    await assert.rejects(tasks.run({...record,id:'other'},async()=>{}),/current task/);
    tasks.settleApproval(true,'one');assert.equal(await task,true);assert.equal(tasks.runningId,undefined);assert.equal(record.status,'idle');
});

test('mandatory host confirmation is not bypassed by auto mode',async()=>{
    const {tasks,record}=fixture();
    record.mode='auto';
    const waiting=Promise.withResolvers();
    const task=tasks.run(record,async()=>{
        assert.equal(await tasks.approve(record.id,'Ordinary write'),true);
        const approval=tasks.approve(record.id,'High-risk tool',{force:true});
        waiting.resolve();
        assert.equal(await approval,false);
    });
    await waiting.promise;
    await new Promise(resolve=>setImmediate(resolve));
    assert.equal(tasks.pendingApproval.description,'High-risk tool');
    tasks.settleApproval(false,record.id);
    await task;
});

test('cancelling during the approval checkpoint cannot show a late approval',async()=>{
    const checkpoint=Promise.withResolvers(),entered=Promise.withResolvers();
    const {record,tasks}=fixture(async r=>{if(r.status==='approval'){entered.resolve();await checkpoint.promise;}});
    const task=tasks.run(record,async()=>assert.equal(await tasks.approve(record.id,'Write file'),false));
    await entered.promise;tasks.cancel(record.id,{pause:true});checkpoint.resolve();
    assert.equal(await task,false);assert.equal(tasks.pendingApproval,undefined);assert.equal(record.queuePaused,true);
});

test('a failed admission save performs no task, even if the final save succeeds',async()=>{
    let writes=0,effects=0;const {tasks,record}=fixture(async()=>{if(++writes===1)throw new DOMException('write aborted','AbortError');});
    assert.equal(await tasks.run(record,async()=>{effects++;}),false);
    assert.equal(writes,2);assert.equal(effects,0);assert.equal(record.queuePaused,true);
});

test('a failed dispatch save retains the draft or queued item without starting a request',async()=>{
    for(const queued of [false,true]){
        let writes=0;
        const {tasks,record,sessions,config}=fixture(async()=>{if(++writes===2)throw new DOMException('write aborted','AbortError');});
        const entry={id:'queued',visible:'queued body',blocks:[],connectionId:'fixture',connectionIdentity:connectionIdentity(config)};
        if(queued)record.pendingMessages=[entry];
        let requests=0;
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},async run(){requests++;}});
        assert.equal(await tasks.send(record,queued?entry.visible:record.draft,[],queued?entry:null),false);
        assert.equal(record.draft,'keep draft');assert.deepEqual(record.transcript,[]);assert.equal(requests,0);
        if(queued)assert.deepEqual(record.pendingMessages,[entry]);
    }
});

test('adapter retirement during configuration or run disposal does not cancel the whole task',async()=>{
    const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){},title(){}});
    let requests=0;
    sessions.configure=async()=>{
        tasks.adapterCancelled(record.id);
        return {set_system_prompt(){},set_plugin_tools(){},async run(){requests++;tasks.adapterCancelled(record.id);}};
    };
    assert.equal(await tasks.send(record,record.draft,[]),true);
    assert.equal(requests,1);assert.equal(record.draft,'');assert.equal(record.queuePaused,false);
});

test('a typed local context refusal restores the unsent draft without keeping a duplicate transcript line',async()=>{
    let restored=0;
    const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},draftRestored(){restored++;},transcriptChanged(){}});
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},async run(){
        tasks.draftContextLimit('other');
        tasks.draftContextLimit(record.id);
        throw new Error('context budget exhausted');
    }});
    assert.equal(await tasks.send(record,record.draft,[]),false);
    assert.equal(record.draft,'keep draft');
    assert.deepEqual(record.transcript,[]);
    assert.equal(restored,1);
    assert.equal(record.queuePaused,true);
});

test('only an admitted running task can become a goal; save failure leaves it unmarked and pause cancels it',async()=>{
    const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){}});
    const entered=Promise.withResolvers(),finish=Promise.withResolvers();
    record.history=[{role:'user',content:'Older task'}];
    sessions.Agent={goal_from_message:json=>JSON.parse(json).content,goal_prompt:objective=>'Session goal: '+objective};
    const notices=[];
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},cancel(){},
        notify_goal(prompt){notices.push(prompt);return true;},
        async run(){entered.resolve();await finish.promise;}});
    const active=tasks.send(record,'Inspect [paste]',[{kind:'text',token:'[paste]',text:'this sample'}]);
    await entered.promise;
    const promote=()=>goalCommand(record,'',{tasks,sessions,promote:true});
    try{
        await assert.rejects(promote(),/Finish the task/);
        tasks.requestStarted(record.id);
        assert.equal(tasks.goalCandidate({...record}),undefined);
        const answer=tasks.ask(record.id,{question:'Choose'});
        await assert.rejects(promote(),/Finish the task/);
        tasks.settleQuestion(record.id);await answer;
        const approval=tasks.approve(record.id,'Tool');
        await assert.rejects(promote(),/Finish the task/);
        tasks.settleApproval(false,record.id);await approval;
        const save=sessions.save;
        sessions.save=async()=>{throw new Error('disk full');};
        await assert.rejects(promote(),/disk full/);
        assert.equal(record.goal,undefined);
        assert.deepEqual(notices,[]);
        assert.equal(tasks.goalRunning(record.id),false);
        sessions.save=save;
        record.journal={calls:[{status:'running'}]};
        await promote();
        assert.deepEqual(record.journal,{calls:[{status:'running'}]});
        assert.equal(record.goal.objective,'Inspect this sample');
        assert.deepEqual(notices,['Session goal: Inspect this sample']);
        assert.equal(tasks.goalRunning(record.id),true);
        await goalCommand(record,'pause',{tasks,sessions});
        assert.equal(tasks.goalCandidate(record),undefined);
        assert.equal(tasks.goalRunning(record.id),false);
        assert.equal(record.queuePaused,true);
    }finally{finish.resolve();}
    assert.equal(await active,false);
    assert.equal(record.goal.done,false);
});

test('private, verified, goal and non-message runs are not promotion candidates',async()=>{
    const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){}});
    const candidates=[];
    async function run(){
        tasks.requestStarted(record.id);
        candidates.push(tasks.goalCandidate(record));
    }
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},run,run_verified:run,run_with_memory:run});
    await tasks.send(record,'Private',[],null,{take:()=>['private note']});
    await tasks.send(record,'Verified',[],null,null,'{}');
    await tasks.send(record,'Goal',[],null,null,null,{goal:true});
    await tasks.run(record,run);
    assert.deepEqual(candidates,[undefined,undefined,undefined,undefined]);
});
