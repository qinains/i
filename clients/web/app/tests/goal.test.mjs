import test from 'node:test';
import assert from 'node:assert/strict';
import {goalCommand,reviewGoal} from '../goal.js';

const plan='{"checks":[{"kind":"file_exists","path":"result.txt"}]}';
const Agent={goal_prompt:(text,turn,turns)=>`Session goal: ${text}\n${turn}/${turns}`};

test('only a host-verified proposal for the latest goal attempt can finish',async()=>{
    const record={history:[]},calls=[];
    let checkpoint;
    const sessions={Agent,async save(r){checkpoint=structuredClone(r);}};
    const tasks={async send(r,prompt,images,entry,memory,criteria){
        assert.deepEqual(checkpoint,r);
        assert.equal(criteria,plan);
        calls.push(prompt);
    }};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    await command('verify '+plan+'\nWrite the result');
    await assert.rejects(command('edit Replace checks'),/without verification checks/);
    record.history=[{role:'user',content:calls[0]},{role:'assistant',content:'I passed.'}];
    await assert.rejects(command('done'),/not passed/);
    record.history.at(-1)._i_verification_status='passed';
    await command('resume');
    assert.notEqual(calls[0],calls[1]);
    await assert.rejects(command('done'),/not passed/);
    record.history.push({role:'user',content:calls[1]},{role:'user',_i_verification:true},
        {role:'assistant',_i_verification_status:'passed'});
    await command('done');
    assert.equal(checkpoint.goal.done,true);
    await assert.rejects(command('resume'),/No open goal/);
    await command('clear');
    assert.equal(checkpoint.goal,null);
    assert.equal(calls.length,2);
});

test('browser never sends unsupported goal modes or dispatches after save failure',async()=>{
    const record={},tasks={send:()=>assert.fail('unexpected request')};
    const sessions={save:async()=>{throw new Error('disk full');}};
    const command=arg=>goalCommand(record,arg,{tasks,sessions});
    await assert.rejects(command('budget 4 - - task'),/native/);
    for(const arg of ['auto','auto 0 task','auto 2','auto 13 task'])await assert.rejects(command(arg),/Usage/);
    await assert.rejects(command('verify {"checks":[{"kind":"command"}]}\ntask'),/file checks/);
    await assert.rejects(command('task'),/disk full/);
    assert.equal(record.goal,undefined);
    record.journal={};
    await assert.rejects(command('task'),/recovery/);
});

test('promotion takes only text from the latest user task, checkpoints and dispatches once',async()=>{
    const record={history:[
        {role:'user',content:'Older task'},
        {role:'user',content:[{type:'text',text:'verify sample'},{type:'image_url',toJSON(){assert.fail('serialized pixels');}}]},
        {role:'user',_i_tool_images:true},{role:'user',_i_verification:true},{role:'assistant',content:'Result'},
    ]};
    const calls=[];
    const sessions={Agent:{...Agent,goal_from_message(json,reply){
        assert.deepEqual(JSON.parse(reply),{role:'assistant',content:'Result'});
        assert.deepEqual(JSON.parse(json),{role:'user',content:[{type:'text',text:'verify sample'}]});
        return 'verify sample';
    }},async save(r){calls.push(structuredClone(r.goal));}};
    const tasks={async send(r,text,images,entry,memory,plan,options){
        assert.deepEqual(calls.at(-1),r.goal);
        assert.deepEqual([images,entry,memory,plan,options],[[],null,null,null,{goal:true}]);
        calls.push(text);
    }};
    const promote=text=>goalCommand(record,text,{tasks,sessions,promote:true});
    await promote('');
    assert.deepEqual(calls[0],{objective:'verify sample',plan:null,done:false});
    assert.match(calls[1],/^Session goal: verify sample\n/);
    await assert.rejects(promote('clear'),/Open goal exists/);
    assert.equal(calls.length,2);
    for(const text of ['clear','done','status','pause','resume','auto 2 task','budget 4 - - task']){
        record.goal.done=true;
        await promote(text);
        assert.deepEqual(record.goal,{objective:text,plan:null,done:false});
    }
});

test('promotion never falls back to older tasks when busy or ineligible',async()=>{
    const record={history:[{role:'user',content:'Older task'}]};
    const sessions={Agent:{goal_from_message(json){
        assert.deepEqual(JSON.parse(json),{role:'user',content:[]});
    }},async save(){assert.fail('unexpected save');}};
    const tasks={goalCandidate(){},send(){assert.fail('unexpected request');}};
    const promote=()=>goalCommand(record,'',{tasks,sessions,promote:true});
    tasks.runningId='current';
    await assert.rejects(promote(),/Finish the task/);
    delete tasks.runningId;
    for(const flags of [{_i_private_context_used:true},{_i_shared_input:true},{_steering_id:'entry'}]){
        record.history.push({role:'user',content:'Ineligible task',...flags});
        await assert.rejects(promote(),/\/goal TEXT/);
    }
    record.history.push({role:'user',content:[{type:'image_url'}]});
    await assert.rejects(promote(),/\/goal TEXT/);
    record.history=[];
    await assert.rejects(promote(),/\/goal TEXT/);
});

test('resume starts a fresh explicit series, editing returns to single-turn without dispatch',async()=>{
    const calls=[],record={history:[]};
    const sessions={Agent,save:async()=>{}},tasks={send:async(r,text)=>calls.push(text),goalRunning:()=>false};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    await assert.rejects(command('edit nothing'),/Only open/);
    await command('auto 4 task');
    record.goal.turn=3;
    record.goal.progress={status:'blocked',detail:'Need input',evidence:['previous step'],observations:['one']};
    assert.match(await command('status'),/Auto turn: 3\/4\nLast progress: previous step\nBlocked: Need input/);
    await command('resume');
    assert.equal(record.goal.progress,undefined);
    assert.deepEqual(calls,['Session goal: task\n1/4','Session goal: task\n1/4']);
    await command('edit auto 5 literal');
    assert.deepEqual(record.goal,{objective:'auto 5 literal',plan:null,done:false});
    assert.equal(calls.length,2);
    await command('done');
    await assert.rejects(command('edit after completion'),/Only open/);
});

function bounded(){
    const controller=new AbortController(),limits=[],requests=[];
    const record={goal:{objective:'test',done:false,turns:3,turn:1}};
    const usage={requests:2,priced_responses:2,estimated_usd:.25};
    const agent={goal_limits:(...args)=>limits.push(args),goal_review(expected,json){
        const {evidence=[],observations=[]}=JSON.parse(json);
        assert.equal(expected,Agent.goal_prompt('test',evidence.length+1,3));
        return JSON.stringify({status:'progress',detail:'progress',evidence:[...evidence,expected],observations:[...observations,expected]});
    }};
    const task={agent,goalPrompt:Agent.goal_prompt('test',1,3),resources:usage};
    const options={task,record,sessions:{Agent,save:async()=>{}},config:{resources:{max_requests:6,max_estimated_usd:1}},
        signal:controller.signal,canContinue:()=>true,run:async text=>{requests.push(text);task.resources=usage;}};
    return {options,record,controller,limits,requests};
}

test('auto turns consume one cumulative allowance, clear adapter limits and stop at the bound',async()=>{
    const {options,record,limits,requests}=bounded();
    await reviewGoal(options);
    assert.deepEqual(limits,[[4,.75],[],[2,.5],[]]);
    assert.equal(requests.length,2);
    assert.equal(record.goal.turn,3);
    assert.match(record.goal.halt,/turn limit/);
    const failed=bounded();
    failed.options.run=async()=>{throw new Error('model failure');};
    await assert.rejects(reviewGoal(failed.options),/model failure/);
    assert.deepEqual(failed.limits,[[4,.75],[]]);
});

test('no continuation after incomplete usage, exhausted allowance, user intervention or save failure',async()=>{
    for(const usage of [{requests:6},{requests:2,priced_responses:1,estimated_usd:.5},
        {requests:2,priced_responses:2,estimated_usd:1},null]){
        const {options,requests,record}=bounded();
        options.task.resources=usage;
        await reviewGoal(options);
        assert.equal(requests.length,0);
        assert.match(record.goal.halt,/limit|pricing|count/);
    }
    for(const event of ['queued','pause','error']){
        const {options,requests,record,controller}=bounded();
        let queued=false;
        options.canContinue=()=>!queued;
        options.sessions.save=async()=>{
            if(event==='error')throw new Error('disk full');
            if(event==='queued')queued=true;
            if(event==='pause')controller.abort();
        };
        if(event==='error')await assert.rejects(reviewGoal(options),/disk full/);
        else await reviewGoal(options);
        assert.equal(requests.length,0);
        assert.equal(record.goal.turn,1);
    }
});
