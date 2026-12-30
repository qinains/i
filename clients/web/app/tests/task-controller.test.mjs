import {test} from 'node:test';
import assert from 'node:assert/strict';
import {TaskController} from '../task-controller.js';
import {connectionIdentity} from '../sessions.js';
import {goalCommand} from '../goal.js';
import {recoverInbox} from '../event-inbox.js';
import {canDeferSession,validateSession} from '../state/records.js';

function fixture(save=async()=>{},view={}){
    const record={id:'one',workspaceId:'default',mode:'ask',status:'idle',draft:'keep draft',composerBlocks:[],transcript:[]};
    const agent={cancel(){}};
    const config={base_url:'http://127.0.0.1:4173/mock/v1',protocol:'openai',model:'fixture',transport:'direct'};
    const sessions={conflicts:new Map(),save,flush:async()=>{},later(){},agent:async()=>agent,configure:async()=>agent};
    const tasks=new TaskController({sessions:()=>sessions,blocked:()=>false,changed(){},focus(){},append(){},report(){},refresh:async()=>{},
        online:()=>true,redact:text=>text,title(){},connection:()=>({id:'fixture',config}),plugins:async()=>({}),draftCleared(){assert.fail('no durable message was admitted');},...view},async(_id,fn)=>fn());
    return {tasks,record,sessions,config};
}

test('submit records only a conservative last delivery and never carries an old price',async()=>{
    for(const outcome of ['unverified','blocked','failed','unknown']){
        const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){}});
        record.resourceMeter={data:{requests:1,priced_responses:1,estimated_usd:5}};
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},cancel(){},async run(){
            tasks.requestStarted(record.id);
            tasks.activity(record.id,{type:'harness_tool',id:'read',kind:'tool_finished'});
            if(outcome==='unknown')tasks.cancel(record.id);
            if(outcome==='failed')throw Error('offline');
            if(outcome==='blocked')tasks.activity(record.id,{type:'harness_tool',id:'denied',kind:'tool_skipped'});
        }});
        await tasks.send(record,'fixture',[]);
        assert.deepEqual(record.lastDelivery,{model:'fixture',status:outcome,tools:1});
        assert.equal(record.resourceMeter,undefined);
    }
});

test('live commands belong to one admitted invocation; normal messages still queue',async()=>{
    const notices=[],calls=[];
    const {tasks,record,sessions,config}=fixture(undefined,{draftCleared(){},transcriptChanged(){},append:(_,message)=>notices.push(message)});
    const started=Promise.withResolvers(),finish=Promise.withResolvers();
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},cancel(){},
        inject_input(turn,text,interrupt){calls.push([turn,text,interrupt]);return turn===7&&text!=='late';},
        async run(){tasks.activity(record.id,{type:'live_input',turn:7,included:0});tasks.requestStarted(record.id);started.resolve();await finish.promise;}});
    await assert.rejects(tasks.submit(record,'/steer old'),/active/);
    const running=tasks.send(record,'task',[]);
    await started.promise;
    try{
        await assert.rejects(tasks.submit({...record},'/steer wrong'),/active/);
        await assert.rejects(tasks.submit(record,'/steer '),/text/);
        await assert.rejects(tasks.submit(record,'/supplement '+'x'.repeat(8193)),/text/);
        record.composerBlocks=[{}];
        await assert.rejects(tasks.submit(record,'/steer with-file'),/attachments/);
        record.composerBlocks=[];
        const answer=tasks.ask(record.id,{question:'Choose'});
        await assert.rejects(tasks.submit(record,'/steer go'),/active/);
        tasks.settleQuestion(record.id);await answer;
        const decision=tasks.approve(record.id,'Tool');
        await assert.rejects(tasks.submit(record,'/supplement yes'),/active/);
        tasks.settleApproval(false,tasks.pendingApproval);assert.equal(await decision,false);
        config.model='other';
        await assert.rejects(tasks.submit(record,'/steer unsafe'),/active/);
        config.model='fixture';
        record.draft='/steer late';
        await assert.rejects(tasks.submit(record,record.draft),/closed/);
        assert.equal(record.draft,'/steer late');
        assert.equal(await tasks.submit(record,'/steer do not write'),true);
        assert.equal(await tasks.submit(record,'/supplement first\nsecond'),true);
        assert.equal(record.draft,'');
        assert.deepEqual(calls,[[7,'late',true],[7,'do not write',true],[7,'first\nsecond',false]]);
        tasks.activity(record.id,{type:'live_input',turn:6,included:1});
        tasks.activity(record.id,{type:'live_input',turn:7,included:1});
        await tasks.submit(record,'normal message');
        assert.deepEqual(record.pendingMessages.map(item=>item.visible),['normal message']);
        tasks.cancel(record.id,{pause:true});
        await assert.rejects(tasks.submit(record,'/steer stale'),/active/);
    }finally{finish.resolve();}
    assert.equal(await running,false);
    assert.equal(notices.filter(line=>line.includes('not confirmed')).length,1);
    assert.equal(record.queuePaused,true);
    assert.deepEqual(record.pendingMessages.map(item=>item.visible),['normal message']);
});

test('live commands are unavailable in private runs and never transfer on failure',async()=>{
    for(const privateTask of [true,false]){
        const notices=[],calls=[];
        const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){},append:(_,message)=>notices.push(message)});
        const started=Promise.withResolvers(),finish=Promise.withResolvers();
        const run=async()=>{tasks.activity(record.id,{type:'live_input',turn:4,included:0});tasks.requestStarted(record.id);started.resolve();await finish.promise;throw new Error('failed');};
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},run,run_with_memory:run,
            inject_input(...args){calls.push(args);return true;}});
        const task=tasks.send(record,'test',[],null,privateTask?{take:()=>[{}]}:null);
        await started.promise;
        try{
            if(privateTask)await assert.rejects(tasks.submit(record,'/steer check'),/active/);
            else await tasks.submit(record,'/supplement check');
        }finally{finish.resolve();}
        assert.equal(await task,false);
        assert.equal(calls.length,privateTask?0:1);
        if(privateTask)assert.equal(record.eventInbox,undefined);
        assert.equal(notices.some(line=>line.includes('not confirmed')),!privateTask);
        assert.equal(record.pendingMessages,undefined);
        await assert.rejects(tasks.submit(record,'/steer late'),/active/);
    }
});

test('live input reserves a boundary before the durable receipt; a failed write cannot deliver it',async()=>{
    for(const failure of [false,true]){
        const errors=[],notices=[];
        const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){},report:e=>errors.push(e.message),
            append:(_,message)=>notices.push(message)});
        const started=Promise.withResolvers(),stop=Promise.withResolvers(),save=Promise.withResolvers();
        let receipt;
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},
            inject_input(turn,text,interrupt,persisted){receipt=persisted;return true;},
            async run(){tasks.activity(record.id,{type:'live_input',turn:8,included:0});tasks.requestStarted(record.id);
                started.resolve();await stop.promise;}});
        const running=tasks.send(record,'do work',[]);
        await started.promise;
        try{
            tasks.network(false);
            assert.match(tasks.jobs(record),/Offline \d+s.*duplicate charges/);
            tasks.network(true);
            assert.doesNotMatch(tasks.jobs(record),/Offline/);
            sessions.save=()=>save.promise;
            const submission=tasks.submit(record,'/steer do not write');
            assert.match(tasks.jobs(record),/1 live input pending/);
            assert.equal(await Promise.race([receipt,Promise.resolve('waiting')]),'waiting');
            const event=record.eventInbox.at(-1);
            assert.equal(event.kind,'user_steering');
            assert.equal(event.status,'queued');
            assert.equal(event.interrupts,true);
            assert.deepEqual(record.eventInbox.map(row=>row.kind),['user_message','network_lost','network_restored','user_steering']);
            assert.equal(record.liveInputs[event.event_id],'do not write');
            if(failure){
                save.reject(Error('disk full'));
                assert.equal(await submission,false);assert.equal(await receipt,null);
                assert.deepEqual(errors,['disk full']);assert.equal(record.queuePaused,true);
                assert.equal(record.draft,'/steer do not write');
            }else{
                save.resolve();
                assert.equal(await submission,true);assert.equal(await receipt,event.event_id);
                tasks.activity(record.id,{type:'live_input',turn:8,included:1});
                assert.equal(event.status,'included');
                tasks.activity(record.id,{type:'live_input',turn:7,responded:true});
                assert.equal(event.status,'included');
                tasks.activity(record.id,{type:'live_input',turn:8,responded:true});
                assert.equal(event.status,'responded');
                assert.match(notices.at(-1),/Model responded/);
            }
        }finally{sessions.save=async()=>{};stop.resolve();await running;}
        assert.deepEqual(record.liveInputs,{});
        assert.equal(record.eventInbox.at(-1).status,failure?'review':'responded');
    }
});

test('a plugin cannot mask an uncertain effect or start another one after steering',async()=>{
    const oldWorker=globalThis.Worker;
    try{
        const descriptor={pluginId:'test',publicName:'save',localName:'save',version:'1',digest:'abc',permissions:{storage:true}};
        const manager={loadModule:async()=>new Uint8Array(),withSnapshot:(workspaceId,run)=>run({workspaceId,tools:[descriptor]})};
        for(const mode of ['ok','lost','stop-before','stop-after','steer','revoke']){
            const writes=[];
            globalThis.Worker=class {
                terminate(){}
                postMessage({type,token}){
                    const event=mode==='stop-before'||mode==='stop-after'&&type==='resume'?{type:'error',error:'failed'}:
                        type==='resume'?{type:'done',output:'claimed success'}:
                        {type:'host_call',request:{id:1,op:'kv.put',args:{key:'note',value:'text'}}};
                    queueMicrotask(()=>this.onmessage({data:{...event,token,identity:'test\u00001\u0000abc'}}));
                }
            };
            const store={kvPut:async()=>{writes.push(1);if(mode==='lost')throw Error('ack lost');}};
            const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){},plugins:async()=>({manager,store})});
            let result,error;
            sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(_,callback){this.invoke=callback;},inject_input:()=>true,
                async run(){
                    tasks.activity(record.id,{type:'live_input',turn:1,included:0});tasks.requestStarted(record.id);
                    await assert.rejects(this.invoke('missing','{}'),/unavailable/);
                    if(mode==='steer')await tasks.submit(record,'/steer stop');
                    if(mode==='revoke'){
                        tasks.setMode(record,'auto');
                        assert.ok(await tasks.approve(record.id,'Plugin'));
                        sessions.flush=async()=>tasks.setMode(record,'ask');
                    }
                    try{result=await this.invoke('save','{}');}catch(reason){error=reason;}
                }});
            assert.equal(await tasks.send(record,'run',[]),true);
            assert.equal(writes.length,['stop-before','steer','revoke'].includes(mode)?0:1);
            if(mode==='lost'||mode==='stop-after')assert.equal(error.effectUnknown,true);
            else if(mode==='stop-before')assert.equal(error.effectUnknown,undefined);
            else assert.equal(result.output,'claimed success');
        }
    }finally{globalThis.Worker=oldWorker;}
});

test('an uncertain write blocks new work until the recovery journal has been reviewed',async()=>{
    const {tasks,record,sessions}=fixture();
    sessions.configure=()=>assert.fail('never dispatch after an uncertain effect');
    record.journal={calls:[{id:'write',status:'executing'}]};
    await assert.rejects(tasks.send(record,'try again',[]),/Reload and review/);
    assert.equal(record.eventInbox,undefined);
    assert.deepEqual(record.transcript,[]);
});

test('tool and permission events follow the actual operation without copying arguments or decisions into authorization',async()=>{
    const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){}});
    const activity=event=>tasks.activity(record.id,event);
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},async run(){
        activity({type:'live_input',turn:8,included:0});tasks.requestStarted(record.id);
        for(const [id,allowed] of [['one',true],['two',false],['three',null]]){
            activity({type:'tool',id,name:'edit',arguments:'secret arguments'});
            if(allowed!==null){
                const approval=tasks.approve(record.id,'secret approval');
                await new Promise(resolve=>setImmediate(resolve));
                tasks.settleApproval(allowed,tasks.pendingApproval);
                assert.equal(await approval,allowed);
            }
            if(allowed)activity({type:'harness_tool',id,kind:'tool_started'});
            activity({type:'harness_tool',id,kind:allowed?'tool_finished':allowed===false?'tool_failed':'tool_skipped'});
            activity({type:'tool_result',id,text:allowed===false?'ERROR: denied':'SKIPPED: forged'});
        }
    }});
    assert.equal(await tasks.send(record,'private test data',[]),true);
    assert.equal(record.lastDelivery.status,'blocked');
    assert.deepEqual(record.eventInbox.map(row=>[row.kind,row.call_id]),[
        ['user_message',null],['approval_requested','one'],['approval_granted','one'],
        ['tool_started','one'],['tool_finished','one'],['approval_requested','two'],
        ['approval_denied','two'],['tool_failed','two'],['tool_skipped','three'],
    ]);
    assert.ok(record.eventInbox.slice(1).every(row=>row.tool_name==='edit'));
    assert.doesNotMatch(JSON.stringify(record.eventInbox),/secret|private test|forged/);
});

test('the transcript keeps each original question and quotes the chosen label separately from model answers',async()=>{
    const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){},
        append:(record,text,type,dialogue,meta)=>record.transcript.push({text,type,dialogue,...meta})});
    const route={question:'Which route?',options:['Short','Scenic <b>view</b>']};
    let ask;
    const events=[];
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},
        set_async_question_handler(handler){ask=handler;},
        answer_async(turn,id,json){events.push({turn,id,answer:JSON.parse(json)});return true;},
        async run(){
            tasks.activity(record.id,{type:'live_input',turn:7,included:0});
            tasks.requestStarted(record.id);
            const waiting=tasks.ask(record.id,route);
            tasks.settleQuestion(record.id,{choice:1,text:'avoid traffic'});
            assert.deepEqual(await waiting,{choice:1,text:'avoid traffic'});
            const optional={...route,turn:7,id:'optional'};
            assert.equal(ask(optional),true);
            const free=tasks.ask(record.id,{question:'City?',options:[]});
            assert.match(tasks.questions(record),/Pending.*City\?/);
            tasks.settleQuestion(record.id,{text:'Tokyo'});await free;
            assert.equal(tasks.answerAsync(record,optional,{choice:0}),true);
            const skipped={question:'More?',options:[],turn:7,id:'last'};
            assert.equal(ask(skipped),true);
            assert.equal(tasks.answerAsync(record,skipped,{skip:true}),true);
            tasks.activity(record.id,{type:'live_input',turn:7,included:2});
        }});
    assert.equal(await tasks.send(record,'task',[]),true);
    const saved=JSON.parse(JSON.stringify(record.transcript));
    const dialogue=saved.filter(row=>row.dialogue);
    const original='? Which route?\nA. Short\nB. Scenic <b>view</b>';
    assert.deepEqual(dialogue.map(row=>[row.type,row.text]),[
        ['system',original],['user','↪ Re: Which route?\nScenic <b>view</b> · avoid traffic'],
        ['system',original],['system','? City?'],['user','↪ Re: City?\nTokyo'],
        ['user','↪ Re: Which route?\nShort'],['system','? More?'],['user','↪ Re: More?\nSkipped'],
    ]);
    assert.deepEqual(events,[{turn:7,id:'optional',answer:{choice:0}},{turn:7,id:'last',answer:{skip:true}}]);
    const restored=tasks.questions(structuredClone(record));
    assert.match(restored,/Skipped.*More\?/);
    assert.match(restored,/Answered.*City\?.*Tokyo/);
    assert.match(restored,/Answered.*Which route\?.*Short/);
    assert.match(restored,/Answered.*Which route\?.*Scenic/);
});

test('optional questions are scoped to a live invocation, independent of tools, drafts and approvals',async()=>{
    const calls=[],notices=[];
    const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){},append:(_,message)=>notices.push(message)});
    const started=Promise.withResolvers(),finish=Promise.withResolvers();
    let ask;
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},cancel(){},
        set_async_question_handler(callback){ask=callback;},
        answer_async(turn,id,json){calls.push([turn,id,JSON.parse(json)]);return id!=='closed';},
        async run(){
            tasks.activity(record.id,{type:'live_input',turn:7,included:0});
            tasks.requestStarted(record.id);started.resolve();await finish.promise;
        }});
    const running=tasks.send(record,'task',[]);
    await started.promise;
    const late=ask;
    const first={turn:7,id:'one',question:'Pick?',options:['A','B'],kind:'optional'},second={...first,id:'two',options:[]};
    try{
        record.draft='unsent';
        assert.equal(ask({...first,turn:5}),false);
        assert.equal(ask(first),true);
        assert.equal(ask({...first}),false);
        assert.equal(ask(second),true);
        assert.equal(ask({...first,id:'closed'}),true);
        assert.equal(ask({...first,id:'extra'}),false);
        assert.deepEqual(tasks.asyncQuestions({...record}),[]);
        assert.equal(tasks.asyncQuestions(record).length,3);
        assert.equal(tasks.pendingQuestion,undefined);
        assert.equal(tasks.composerBlocked(record.id),false);
        assert.equal(tasks.sessionActivity(record).phase,'running');
        assert.equal(tasks.answerAsync({...record},first,{choice:0}),false);
        assert.equal(tasks.answerAsync(record,{...first},{choice:0}),false);
        for(const answer of [{choice:2},{choice:-1},{text:' '},{text:'x'.repeat(2049)},{text:'a\nb'},{skip:true,text:'x'}])
            assert.equal(tasks.answerAsync(record,first,answer),false);
        assert.equal(tasks.answerAsync(record,second,{choice:0}),false);
        assert.deepEqual(calls,[]);
        const approval=tasks.approve(record.id,'Tool');
        await new Promise(resolve=>setImmediate(resolve));
        assert.equal(tasks.answerAsync(record,first,{choice:1,text:'details'}),true);
        assert.ok(tasks.pendingApproval);
        tasks.settleApproval(false,tasks.pendingApproval);assert.equal(await approval,false);
        assert.equal(tasks.answerAsync(record,first,{choice:1}),false);
        assert.equal(tasks.answerAsync(record,second,{skip:true}),true);
        assert.deepEqual(calls,[[7,'one',{choice:1,text:'details'}],[7,'two',{skip:true}]]);
        tasks.activity(record.id,{type:'live_input',turn:7,included:2});
        tasks.activity(record.id,{type:'await_answers',turn:7});
        assert.equal(tasks.waitingForAnswers(record),true);
        assert.match(tasks.jobs(record),/Waiting for your answer/);
        assert.equal(tasks.answerAsync(record,tasks.asyncQuestions(record)[0],{text:'expired'}),false);
        assert.equal(record.draft,'unsent');
        assert.equal(record.pendingMessages,undefined);
        tasks.cancel(record.id,{pause:true});
        assert.deepEqual(tasks.asyncQuestions(record),[]);
    }finally{finish.resolve();}
    assert.equal(await running,false);
    assert.equal(late(first),false);
    assert.equal(ask,undefined);
    assert.equal(notices.some(line=>line.includes('not confirmed')),false);
    assert.equal(record.draft,'unsent');
});

test('a live free-text reply wakes the host without becoming a queued task; private turns have no channel',async()=>{
    for(const privateTask of [false,true]){
        let ask,requests=0;
        const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){}});
        const run=async()=>{
            requests++;
            tasks.activity(record.id,{type:'live_input',turn:2,included:0});tasks.requestStarted(record.id);
            if(privateTask){assert.equal(ask,undefined);return;}
            assert.equal(ask({turn:2,id:'q',question:'Which?',options:[]}),true);
            tasks.activity(record.id,{type:'await_answers',turn:2});
            assert.equal(tasks.answerAsync(record,tasks.asyncQuestions(record)[0],{text:'src'}),true);
            assert.equal(tasks.waitingForAnswers(record),false);
            tasks.activity(record.id,{type:'live_input',turn:2,included:1});
            assert.deepEqual(tasks.asyncQuestions(record),[]);
            assert.doesNotMatch(tasks.jobs(record),/Waiting for your answer/);
        };
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},run,run_with_memory:run,
            set_async_question_handler(handler){ask=handler;},
            answer_async(turn,id,json){return turn===2&&id==='q'&&JSON.parse(json).text==='src';}});
        assert.equal(await tasks.send(record,'test',[],null,privateTask?{take:()=>[{}]}:null),true);
        assert.equal(requests,1);
        assert.equal(record.pendingMessages,undefined);
    }
});

test('a mode change leaves live questions and steering available but still checks the connection',async()=>{
    for(const mode of ['ask','auto']){
        const {tasks,record,sessions,config}=fixture(undefined,{draftCleared(){},transcriptChanged(){}});
        record.mode=mode;
        const calls=[];
        let ask;
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},set_async_question_handler(handler){ask=handler;},
            answer_async(turn,id,json){calls.push([turn,id,JSON.parse(json)]);return true;},
            inject_input(turn,text,interrupt){calls.push([turn,text,interrupt]);return true;},
            async run(){
                tasks.activity(record.id,{type:'live_input',turn:7,included:0});
                tasks.requestStarted(record.id);
                const pick={turn:7,id:'pick',kind:'blocking',question:'Pick?',options:['A']},skip={...pick,id:'skip'};
                assert.ok(ask(pick)&&ask(skip));
                tasks.activity(record.id,{type:'await_answers',turn:7});
                record.mode=mode==='ask'?'auto':'ask';
                config.model='different';
                assert.equal(tasks.answerAsync(record,pick,{choice:0}),false);
                await assert.rejects(tasks.submit(record,'/steer invalid'),/active/);
                config.model='fixture';
                assert.equal(tasks.answerAsync(record,pick,{choice:0}),true);
                assert.equal(tasks.answerAsync(record,skip,{skip:true}),true);
                assert.equal(tasks.waitingForAnswers(record),false);
                assert.equal(await tasks.submit(record,'/steer move'),true);
                assert.equal(await tasks.submit(record,'/supplement context'),true);
                tasks.activity(record.id,{type:'live_input',turn:7,included:4});
            }});
        const done=await tasks.send(record,'ask',[]);
        assert.deepEqual(calls,[[7,'pick',{choice:0}],[7,'skip',{skip:true}],[7,'move',true],[7,'context',false]]);
        assert.equal(done,true);
    }
});

test('switching approval modes reissues manual controls and rejects a grant superseded before execution',async()=>{
    const {tasks,record}=fixture();
    const finished=await tasks.run(record,async()=>{
        tasks.activity(record.id,{type:'tool',id:'manual',name:'write'});
        const consent=tasks.approve(record.id,'Write file');
        await new Promise(resolve=>setImmediate(resolve));
        const old=tasks.pendingApproval;
        tasks.setMode(record,'auto');
        const fresh=tasks.pendingApproval;
        assert.deepEqual(fresh,old);
        assert.notEqual(fresh,old);
        tasks.settleApproval(true,old);
        assert.equal(tasks.pendingApproval,fresh);
        tasks.settleApproval(true,fresh);
        assert.equal(await consent,true);
        tasks.setMode(record,'ask');
        tasks.setMode(record,'auto');
        const start=id=>tasks.activity(record.id,{type:'harness_tool',id,kind:'tool_started'});
        record.journal={calls:[{id:'other',status:'executing'},{id:'manual',status:'executing'}]};
        assert.throws(()=>start('manual'),/approval/i);
        assert.deepEqual(record.journal.calls.map(row=>row.status),['executing','pending']);
        record.journal=null;
        tasks.activity(record.id,{type:'tool',id:'next',name:'write'});
        assert.equal(await tasks.approve(record.id,'New write'),true);
        start('next');
    });
    assert.equal(finished,true);
    assert.deepEqual(record.eventInbox.filter(row=>row.kind==='tool_started').map(row=>row.call_id),['next']);
    assert.equal(record.eventInbox.filter(row=>row.kind==='approval_superseded').length,1);
});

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

test('a late approval callback cannot authorize or deny the next identical request',async()=>{
    const {tasks,record}=fixture();
    const active=tasks.run(record,async()=>{
        const first=tasks.approve(record.id,'Same write');
        await new Promise(resolve=>setImmediate(resolve));
        const previous=tasks.pendingApproval;
        tasks.settleApproval(true,record.id);
        assert.equal(record.status,'approval');
        tasks.settleApproval(false,previous);
        assert.equal(await first,false);
        const next=tasks.approve(record.id,'Same write');
        await new Promise(resolve=>setImmediate(resolve));
        const current=tasks.pendingApproval;
        assert.notEqual(current,previous);
        for(const stale of [previous,{...current},record.id,undefined]){
            for(const allowed of [true,false]){
                tasks.settleApproval(allowed,stale);
                assert.equal(tasks.pendingApproval,current);
            }
        }
        tasks.settleApproval(true,current);
        assert.equal(await next,true);
    });
    assert.equal(await active,true);
    assert.deepEqual(record.eventInbox.map(row=>row.kind),['approval_requested','approval_denied','approval_requested','approval_granted']);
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
    tasks.settleApproval(true,tasks.pendingApproval);assert.equal(await task,true);assert.equal(tasks.runningId,undefined);assert.equal(record.status,'idle');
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
    tasks.settleApproval(false,tasks.pendingApproval);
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

test('reload between message admission and the first model checkpoint restores attachments once, without dispatch',async()=>{
    for(const queued of [false,true]){
        let held,calls=0;
        const {tasks,record,sessions}=fixture(async row=>{
            if(row.transcript.length&&!held)held=structuredClone(row);
        },{draftCleared(){},transcriptChanged(){}});
        Object.assign(record,{name:'test',revision:2,history:[],connectionId:'fixture',connectionIdentity:'',titleSource:'manual',
            draft:'caption [Image #1] [paste]',composerBlocks:[
                {kind:'image',token:'[Image #1]',blob:new Blob(['mock-image'],{type:'image/png'})},
                {kind:'text',token:'[paste]',text:'same'},
            ]});
        const {draft,composerBlocks}=record;
        let entry;
        if(queued){
            await tasks.enqueue(record,draft);
            await tasks.enqueue(record,'next');
            entry=record.pendingMessages[0];
            record.draft='newer draft';
        }
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},async run_message(_text,_images,id){
            calls++;
            assert.equal(id,held.eventInbox.at(-1).event_id);
        }});
        assert.equal(await tasks.send(record,draft,composerBlocks,entry),true);
        assert.equal(calls,1);
        const event=held.eventInbox.at(-1);
        assert.equal(event.status,'admitting');
        assert.equal(event.consumed,false);
        assert.equal(canDeferSession({...held,status:'idle',draft:''}),false);
        validateSession(held);
        const confirmed=structuredClone(held);
        confirmed.history=[{role:'user',_i_admission_id:event.event_id,content:'same'}];
        assert.equal(recoverInbox(confirmed,String),true);
        assert.equal(confirmed.eventInbox.at(-1).status,'applied');
        assert.equal(confirmed.draft,queued?'newer draft':'');
        assert.deepEqual(confirmed.pendingMessages?.map(m=>m.visible)??[],queued?['next']:[]);
        assert.equal(confirmed.admission,undefined);
        held.history=[{role:'user',_i_admission_id:'different',content:draft},{role:'assistant',_i_admission_id:event.event_id}];
        assert.equal(recoverInbox(held,String),true);
        validateSession(held);
        assert.equal(held.admission,undefined);
        assert.equal(event.status,'review');
        assert.equal(held.queuePaused,true);
        if(queued){
            assert.deepEqual(held.pendingMessages.map(m=>m.visible),[draft,'next']);
            assert.equal(held.pendingMessages[0].id,entry.id);
            assert.equal(held.draft,'newer draft');
        }else assert.equal(held.draft,draft);
        const blocks=queued?held.pendingMessages[0].blocks:held.composerBlocks;
        assert.equal(await blocks[0].blob.text(),'mock-image');
        assert.equal(blocks[1].text,'same');
        assert.equal(recoverInbox(held,String),false);
        await tasks.drain(held);
        assert.equal(calls,1);
        assert.equal(record.admission,undefined);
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
        tasks.settleApproval(false,tasks.pendingApproval);await approval;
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
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},goal_snapshot(){},run,run_verified:run,run_with_memory:run});
    await tasks.send(record,'Private',[],null,{take:()=>['private note']});
    await tasks.send(record,'Verified',[],null,null,'{}');
    record.goal={objective:'Goal'};
    await tasks.send(record,'Goal',[],null,null,null,{goal:true});
    await tasks.run(record,run);
    assert.deepEqual(candidates,[undefined,undefined,undefined,undefined]);
});

test('live input invalidates automatic goal acceptance without replacing the objective',async()=>{
    const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){}});
    let runs=0;
    sessions.Agent={goal_prompt:text=>'goal:'+text};
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},goal_snapshot(){},
        inject_input:()=>true,goal_review(){assert.fail('stale proposal');},
        async run(){
            runs++;
            tasks.activity(record.id,{type:'live_input',turn:1,included:0});
            tasks.requestStarted(record.id);
            tasks.activity(record.id,{type:'resources',data:{requests:2}});
            await tasks.submit(record,'/supplement review only');
            tasks.activity(record.id,{type:'live_input',turn:1,included:1});
            assert.ok(tasks.liveGoal(record));
        }});
    record.goal={objective:'old',turn:1,turns:4,done:false};
    assert.equal(await tasks.send(record,'goal:old',[],null,null,null,{goal:true}),true);
    assert.equal(runs,1);
    assert.equal(record.goal.done,false);
    assert.equal(record.goal.objective,'old');
    assert.equal(record.goal.observed.requests,2);
    assert.match(record.goal.halt,/Live input/);
});

test('answering or skipping an optional goal question pauses automatic acceptance and explains how to continue',async()=>{
    for(const answer of [{choice:0},{skip:true}]){
        const notices=[];
        const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){},append:(_,message)=>notices.push(message)});
        let ask;
        sessions.Agent={goal_prompt:text=>'goal:'+text};
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},goal_snapshot(){},
            set_async_question_handler(handler){ask=handler;},answer_async:()=>true,
            goal_review(){assert.fail('stale proposal');},
            async run(){
                tasks.activity(record.id,{type:'live_input',turn:1,included:0});
                tasks.requestStarted(record.id);
                assert.equal(ask({turn:1,id:'a',question:'Which?',options:['A','B']}),true);
                assert.equal(tasks.answerAsync(record,tasks.asyncQuestions(record)[0],answer),true);
                tasks.activity(record.id,{type:'live_input',turn:1,included:1});
            }});
        record.goal={objective:'old',turn:1,turns:4,done:false};
        assert.equal(await tasks.send(record,'goal:old',[],null,null,null,{goal:true}),true);
        assert.equal(record.goal.done,false);
        assert.equal(record.goal.turn,1);
        assert.match(notices.at(-1),/Review \/goal before \/goal resume/);
    }
});

test('live append revokes the old plan and any approval before saving, even if the save fails',async()=>{
    for(const outcome of ['approval','question','disk','automatic','abort','multi','second-disk']){
        const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){}});
        const entered=Promise.withResolvers(),finish=Promise.withResolvers(),write=Promise.withResolvers();
        let runs=0,revocations=0;
        sessions.Agent={goal_prompt:text=>'goal:'+text};
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},goal_snapshot(){},cancel(){},
            async run(){
                runs++;tasks.activity(record.id,{type:'live_input',turn:5,included:0});
                tasks.requestStarted(record.id);entered.resolve();await finish.promise;
            },
            revise_goal(turn){revocations++;return turn===5;},
            goal_review(){assert.fail('never grade the obsolete objective');}});
        if(outcome==='automatic')record.mode='auto';
        record.goal={objective:'old',turn:2,turns:4,done:false,progress:{evidence:['proof'],review:['old review'],
            tasks:[{id:1,task:'old',status:'in_progress'}]}};
        const active=tasks.send(record,'goal:old',[],null,null,null,{goal:true});
        await entered.promise;
        const command=arg=>goalCommand(record,arg,{sessions,tasks});
        try{
            await assert.rejects(goalCommand({...record},'append new',{sessions,tasks}),/Finish/);
            record.journal={};
            const question=outcome==='question'&&tasks.ask(record.id,{question:'Proceed?'});
            const approval=outcome==='approval'&&tasks.approve(record.id,'Tool');
            await new Promise(resolve=>setImmediate(resolve));
            if(approval)assert.ok(tasks.pendingApproval);
            const save=sessions.save;sessions.save=()=>write.promise;
            const automatic=outcome==='automatic'&&tasks.approve(record.id,'Tool');
            const extending=command('append new');
            assert.equal(revocations,1);
            assert.ok(!tasks.pendingApproval&&!tasks.pendingQuestion);
            if(approval)assert.equal(await approval,false);
            if(question)assert.equal(await question,null);
            assert.equal(await tasks.approve(record.id,'Tool'),false);
            await assert.rejects(command('append second'),/Finish/);
            sessions.save=save;
            if(['multi','second-disk'].includes(outcome)){
                write.resolve();await extending;
                assert.match(await command('append new'),/Already appended/);
                if(outcome==='second-disk'){
                    sessions.save=async()=>{throw Error('second disk');};
                    await assert.rejects(command('append second'),/second disk/);
                    sessions.save=save;
                    await assert.rejects(command('append retry'),/Finish/);
                }else{
                    await command('append second');await command('append third');
                }
            }
            if(outcome==='abort')tasks.cancel(record.id);
            finish.resolve();await new Promise(resolve=>setTimeout(resolve,0));
            if(outcome.startsWith('disk')){
                write.reject(Error('disk full'));await assert.rejects(extending,/disk full/);
            }else{
                write.resolve();assert.match(await extending,/resume/);
            }
            if(automatic)assert.equal(await automatic,false);
        }finally{finish.resolve();write.resolve();await active;}
        assert.equal(runs,1);assert.equal(revocations,1);assert.equal(record.goal.turn,2);
        assert.equal(record.goal.objective,outcome.startsWith('disk')?'old':outcome==='multi'?'old\n\n+ new\n\n+ second\n\n+ third':'old\n\n+ new');
        assert.equal(record.goal.done,false);
        assert.equal(record.eventInbox.filter(row=>row.kind==='goal_amended').length,outcome==='multi'?3:outcome==='disk'?0:1);
        if(['approval','automatic'].includes(outcome))assert.ok(record.eventInbox.some(row=>row.kind==='approval_superseded'));
        assert.deepEqual(record.goal.progress.evidence,['proof']);
        assert.equal(record.goal.progress.tasks[0].status,'in_progress');
        if(outcome.endsWith('disk'))assert.match(record.goal.halt,/Amendment save failed/);
        if(!outcome.startsWith('disk')){
            assert.deepEqual(record.goal.amendments.map(v=>v.review),outcome==='multi'?[['old review'],[],[]]:[['old review']]);
            assert.deepEqual(record.goal.progress.review,[]);
            assert.equal(record.goal.progress.status,'stopped');
            assert.match(await command('history'),/Previous model review: old review/);
        }
    }
});

test('automatic goal checks the admitted configuration on both sides of the checkpoint',async()=>{
    for(const change of ['model','base_url','api_key','mode','budget','during-save','unavailable','unchanged']){
        const {tasks,record,sessions,config}=fixture(undefined,{draftCleared(){},transcriptChanged(){},
            connection(){
                if(change==='unavailable'&&runs)throw Error('private-fixture');
                return {id:'fixture',config:change==='unchanged'?structuredClone(config):config};
            }});
        let runs=0,stored;
        config.resources={max_requests:4};
        sessions.Agent={goal_prompt:(text,turn)=>`${text}:${turn}`};
        sessions.save=async row=>{
            if(change==='during-save'&&row.goal.turn===2)config.resources.max_requests=1;
            stored=structuredClone(row.goal);
        };
        sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},goal_snapshot(){},goal_limits(){},cancel(){},
            async run(){
                runs++;tasks.requestStarted(record.id);
                tasks.activity(record.id,{type:'resources',data:{requests:1}});
                if(change==='mode')record.mode='auto';
                if(change==='budget')config.resources.max_requests=1;
                if(['model','base_url','api_key'].includes(change))config[change]='private-fixture';
            },
            goal_review:()=>JSON.stringify({status:'progress',detail:'step',evidence:['proof']})});
        record.goal={objective:'test',turn:1,turns:2,done:false};
        assert.equal(await tasks.send(record,'test:1',[],null,null,null,{goal:true}),true,change);
        const turns=change==='unchanged'?2:1;
        assert.equal(runs,turns,change);assert.equal(stored.turn,turns);
        assert.equal(stored.observed.requests,turns);assert.deepEqual(stored.progress.evidence,['proof']);
        assert.match(stored.halt,turns===2?/turn limit/:/configuration/);
        assert.doesNotMatch(JSON.stringify(record),/private-fixture/);
    }
});

test('automatic approval rechecks restrictions after its asynchronous checkpoint',async()=>{
    for(const revoke of ['ask','recovery','cancel','failure','none','ask-auto']){
        const entered=Promise.withResolvers(),release=Promise.withResolvers();
        let pending=false,effects=0;
        const {tasks,record}=fixture(async()=>{
            if(!pending)return;
            pending=false;entered.resolve();await release.promise;
            if(revoke==='failure')throw Error('disk full');
        });
        record.mode='auto';
        const active=tasks.run(record,async()=>{
            pending=true;
            if(await tasks.approve(record.id,'write fixture'))effects++;
        });
        await entered.promise;
        if(revoke==='ask')record.mode='ask';
        if(revoke==='ask-auto'){tasks.setMode(record,'ask');tasks.setMode(record,'auto');}
        if(revoke==='recovery')record.recoveryApproval=true;
        if(revoke==='cancel')tasks.cancel(record.id);
        release.resolve();
        assert.equal(await active,!['cancel','failure'].includes(revoke));
        assert.equal(effects,Number(revoke==='none'),revoke);
        assert.equal(tasks.pendingApproval,undefined);
    }
});

test('queue rechecks pause, connection and cancellation before dispatch and restores unsent work',async()=>{
    for(const action of ['pause','before','late-edit','switch','during-save','cancel','offline','edit','conflict','resume-error','queued-error','ok']){
        let count=0,online=true,fail=false,stored;
        const {tasks,record,sessions,config}=fixture(async row=>{
            if(fail)throw Error('store failure');
            stored=structuredClone(row);
            if(row.transcript.length===1&&row.queuePaused===false){
                if(action==='during-save')row.queuePaused=true;
                if(action==='cancel')tasks.cancel(row.id,{pause:true});
            }
        },{online:()=>online,draftCleared(){},transcriptChanged(){}});
        sessions.configure=async()=>{
            assert.equal(tasks.queueSending.messageId,record.pendingMessages[0].id);
            if(action==='pause')await tasks.pause(record);
            if(action==='late-edit')record.pendingMessages[0].editDraft='changed';
            if(action==='switch')config.model='other';
            return {set_system_prompt(){},set_plugin_tools(){},async run(){count++;}};
        };
        await tasks.pause(record);
        await tasks.enqueue(record,'first');
        assert.equal(await tasks.submit(record,'second'),true);
        await assert.rejects(tasks.submit(record,'private',{}),/Private memory/);
        assert.equal(record.draft,'');
        if(action==='conflict')sessions.conflicts.set(record.id,true);
        if(action==='before')config.model='other';
        if(action==='offline')online=false;
        if(action==='edit')record.pendingMessages[0].editDraft='draft';
        if(action==='queued-error'||action==='resume-error'){
            fail=true;
            await assert.rejects(action==='queued-error'?tasks.enqueue(record,'third'):tasks.resume(record),/store failure/);
            assert.equal(record.queuePaused,true);assert.equal(count,0);continue;
        }
        await tasks.resume(record);
        assert.equal(count,action==='ok'?2:0,action);
        assert.equal(record.queuePaused,action!=='ok');
        assert.deepEqual(record.pendingMessages.map(m=>m.visible),action==='ok'?[]:['first','second']);
        assert.deepEqual(record.transcript.map(m=>m.text),action==='ok'?['> first','> second']:[]);
        assert.ok(tasks.queueSending==null);
        assert.deepEqual(stored.pendingMessages.map(m=>m.visible),record.pendingMessages.map(m=>m.visible));
    }
});

test('job activity is scoped, bounded and never claims reattachment',async()=>{
    const {tasks,record}=fixture();
    assert.match(tasks.jobs(record),/No live job/);
    const other={id:'other',status:'interrupted'};
    assert.equal(await tasks.run(record,async()=>{
        const emit=(type,extra={})=>tasks.activity(record.id,{type,...extra});
        tasks.activity(other.id,{type:'stream_start'});
        assert.match(tasks.jobs(record),/^Working/);
        emit('stream_start');assert.match(tasks.jobs(record),/^Waiting for model/);
        for(const type of ['assistant_delta','reasoning_delta']){
            emit(type);assert.match(tasks.jobs(record),/^Receiving model response/);
        }
        for(const args of [{description:'a\n b'},JSON.stringify({description:'a b'})]){
            emit('tool',{name:'shell',arguments:args});
            assert.match(tasks.jobs(record),/^Tool proposed: shell/);
            emit('harness_tool',{kind:'tool_started',id:'shell'});
            assert.match(tasks.jobs(record),/^Tool running: shell .* · a b$/);
            assert.match(tasks.jobs(other),/not reattached/);
        }
        emit('tool',{name:'shell',arguments:{description:'x'.repeat(121)}});
        assert.match(tasks.jobs(record),/ · x{120}$/);
        emit('tool',{name:'shell',arguments:'invalid'});
        assert.doesNotMatch(tasks.jobs(record),/invalid|xxx/);
        emit('tool_result');assert.match(tasks.jobs(record),/^Working/);
        emit('tool',{name:'read'});assert.match(tasks.jobs(record),/^Tool proposed: read/);
        for(const type of ['stream_end','stream_error']){
            emit('stream_start');emit(type);assert.match(tasks.jobs(record),/^Working/);
        }
    }),true);
});

test('composer routes commands locally and isolates running conversations',async()=>{
    const {tasks,record,sessions}=fixture(undefined,{draftCleared(){},transcriptChanged(){}});
    assert.equal(await tasks.submit(record,' /goal'),false);
    assert.equal(await tasks.submit(record,'!command'),false);
    assert.equal(tasks.ask(record.id,{}),null);
    await tasks.run(record,async()=>{
        assert.match(tasks.jobs(record),/Working/);
        assert.equal(tasks.composerBlocked(record.id),true);
        await assert.rejects(tasks.submit(record,'busy'),/Wait/);
        await assert.rejects(tasks.submit({id:'other'},'wrong'),/Another/);
        const answer=tasks.ask(record.id,{question:'Continue?'});
        assert.equal(tasks.ask(record.id,{}),null);
        tasks.settleQuestion(record.id,{text:'yes'});await answer;
    });
    assert.equal(record.transcript.length,0);
    let sent=0;
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},async run(){sent++;}});
    delete record.composerBlocks;
    assert.equal(await tasks.submit(record,'ordinary'),true);
    assert.equal(sent,1);assert.equal(record.transcript.length,1);
});

test('document connection rejection before admission preserves fresh tasks and the entire resume plan',async()=>{
    const rows=[],sent=[];
    let invalid=false;
    const {record,tasks,sessions,config}=fixture(async(_,opts)=>{
        if(opts?.goalRows)rows.push(...structuredClone(opts.goalRows));
    },{validateConnection(){if(invalid)throw Error('invalid settings');},draftCleared(){},transcriptChanged(){}});
    sessions.store={goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))};
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},async run(text){sent.push(text);}});
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    await command('--paused - [ ] base\n- [ ] other\n'+'a'.repeat(9000));
    Object.assign(record,{history:[{role:'user',content:'private'}],connectionId:'fixture',connectionIdentity:connectionIdentity(config)});
    const before=structuredClone({rows,record});
    const plan=`v1 --current --accept-files\n#1 ${'a'.repeat(64)} local\n#2 ${'b'.repeat(64)} other`;
    invalid=true;await assert.rejects(command('send-doc v1 #1 --current'),/invalid settings/);invalid=false;
    record.connectionId='deleted';await assert.rejects(command('send-doc --run '+plan),/deleted connection/);record.connectionId='fixture';
    for(const field of ['model','base_url','transport']){
        const old=config[field];config[field]=field==='base_url'?'https://other.invalid/v1':'other';
        await assert.rejects(command('send-doc --resume '+plan),/another connection\/model/);config[field]=old;
    }
    assert.deepEqual({rows,record},before);assert.equal(sent.length,0);
    await command('send-doc v1 #1 --current');assert.equal(sent.length,1);
});

test('document send binds a complete ready task to the original connection and checkpoints before admission',async()=>{
    const sent=[],rows=[],errors=[];
    const {record,tasks,sessions,config}=fixture(async(_,options)=>{
        if(options?.goalRows)rows.push(...structuredClone(options.goalRows));
    },{draftCleared(){},transcriptChanged(){},append:(_,message)=>errors.push(message)});
    record.history=[];
    sessions.store={goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))};
    sessions.configure=async()=>({set_system_prompt(){},set_plugin_tools(){},async run(text){
        assert.equal(rows.at(-1).review.kind,'attempt');sent.push(text);
    }});
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    const send=(v,id)=>command(`send-doc v${v} #${id} --current`);
    await assert.rejects(send(1,1));
    await command('--paused - [ ] base'+'x'.repeat(2200)+'tail\n- [ ] after:#1 hidden\n- [ ] '+'y'.repeat(20000));
    await assert.rejects(send(2,1),/version/);await assert.rejects(send(1,3),/Waiting/);
    await assert.rejects(send(1,2),/head/);await assert.rejects(send(1,4),/split/);
    for(const accepted of [{id:1,version:1},false,null]){
        rows[0].accepted=accepted;
        await assert.rejects(send(1,1),/Invalid acceptance record/);
        assert.equal(sent.length,0);assert.equal(record.goal.webDocument.version,1);
    }
    delete rows[0].accepted;
    const read=sessions.store.goalRows;
    sessions.store.goalRows=async(...args)=>{record.revision=7;return read(...args);};
    await assert.rejects(send(1,1),/changed before/);sessions.store.goalRows=read;
    const save=sessions.save;sessions.save=async()=>{throw new Error('IO');};
    await assert.rejects(send(1,1),/IO/);sessions.save=save;
    assert.equal(sent.length,0);assert.equal(record.goal.webDocument.version,1);
    await send(1,1);assert.equal(sent.length,1,errors.join());assert.match(sent[0],/base.*tail/);assert.doesNotMatch(sent[0],/hidden/);
    assert.match(await command('review --after 10'),/dispatch attempt/);
    await assert.rejects(send(1,1),/version/);assert.equal(record.goal.done,false);
    rows[0].accepted={id:1,version:2};
    await assert.rejects(send(3,1),/already accepted/);assert.equal(sent.length,1);
    delete rows[0].accepted;
    sessions.save=async(...args)=>{await save(...args);config.model='other';};
    await assert.rejects(send(3,1),/changed/);assert.equal(sent.length,1);
    let writes=0;sessions.save=async(...args)=>{await save(...args);if(++writes===3)config.model='switched';};
    assert.match(await command('review --attempts'),/v4 · not sent/);
    await send(5,1);assert.equal(sent.length,1);assert.match(errors.join(),/changed/);
    assert.match(await command('review --attempts'),/v6 · submission unknown/);
    assert.match(await command('review --after 10'),/#1 not sent: attempt v4/);
    sessions.save=async(...args)=>{await save(...args);record.workspaceId='another';};
    await assert.rejects(send(6,1),/changed/);
    assert.equal(rows.at(-1).review.kind,'attempt');assert.equal(sent.length,1);
});
