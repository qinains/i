import test from 'node:test';
import assert from 'node:assert/strict';
import {amendmentIntent,goalCommand,reviewGoal} from '../goal.js';

const plan='{"checks":[{"kind":"file_exists","path":"result.txt"}]}';
const Agent={goal_prompt:(text,turn,turns)=>`Session goal: ${text}\n${turn}/${turns}`};

test('only a host-verified proposal for the latest goal attempt can finish',async()=>{
    const record={history:[]},calls=[];
    let checkpoint;
    const sessions={Agent,async save(r){checkpoint=structuredClone(r);}};
    const tasks={goalRunning:()=>false,async send(r,prompt,images,entry,memory,criteria){
        assert.deepEqual(checkpoint,r);
        assert.equal(criteria,plan);
        calls.push(prompt);
    }};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    await command('verify '+plan+'\nWrite the result');
    await assert.rejects(command('edit Replace checks'),/without verification checks/);
    record.history=[{role:'user',content:calls[0]},{role:'assistant',content:'I passed.'}];
    const review=()=>reviewGoal({record,task:{goalPrompt:calls.at(-1),agent:{goal_review:()=>JSON.stringify({status:'complete'})}},
        sessions,signal:new AbortController().signal,config:{}});
    await review();assert.equal(checkpoint.goal.done,false);
    record.history.at(-1)._i_verification_status='passed';
    await command('resume');
    assert.notEqual(calls[0],calls[1]);
    await review();assert.equal(checkpoint.goal.done,false);
    const input={role:'user',content:calls[1]};
    record.history.push(input,{role:'user',_i_verification:true},
        {role:'assistant',_i_verification_status:'passed'});
    for(const key of ['_i_shared_input','_i_private_context_used']){
        input[key]=null;
        assert.match(await command('status'),/Host verification: not yet passed/);
        await review();assert.equal(checkpoint.goal.done,false);
        input[key]=false;
    }
    await review();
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

test('promotion never offers restricted or unfinished replies as a plan',async()=>{
    const user={role:'user',content:'还有哪些需要优化？'};
    const record={history:[user]},calls=[];
    const sessions={Agent:{...Agent,goal_from_message(message,reply){
        assert.deepEqual(JSON.parse(message),user);
        assert.equal(reply,undefined);
        return user.content==='Inspect tests'?user.content:undefined;
    }},save:async()=>calls.push('saved')};
    const tasks={send:async()=>calls.push('sent')};
    const promote=()=>goalCommand(record,'',{tasks,sessions,promote:true});
    for(const flags of [{_i_private_context_used:true},{_i_shared_input:true},
        {_i_private_context_used:null},{_i_shared_input:0},
        {function_call:{name:'read'}},{tool_calls:[{}]}]){
        record.history[1]={role:'assistant',content:'建议修复超时',...flags};
        await assert.rejects(promote(),/\/goal TEXT/);
        assert.equal(record.goal,undefined);
        assert.deepEqual(calls,[]);
    }
    user.content='Inspect tests';
    await promote();
    assert.equal(record.goal.objective,user.content);
    assert.deepEqual(calls,['saved','sent']);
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
    for(const flags of [{_i_private_context_used:true},{_i_shared_input:true},
        {_i_private_context_used:0},{_i_shared_input:''},{_steering_id:'entry'}]){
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
    await assert.rejects(command('done'),/automatically/);
    record.goal.done=true;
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

test('inspection and unsupported native actions never dispatch or save, even without an open goal',async()=>{
    const record={history:[]};
    const deny=()=>assert.fail('unexpected write or request');
    const command=arg=>goalCommand(record,arg,{sessions:{Agent,save:deny},tasks:{send:deny,goalRunning:()=>false}});
    for(const arg of ['tasks','progress','review','requirements','history'])assert.match(await command(arg),/No goal/);
    for(const arg of ['draft','status 1','current extra','resume now','pause 1','clear 2','done now','tasks 3','progress 0','review 0','plan split 0','archive restore','evidence host','append-doc private','requirements 2','history 1','append more','--paused budget 1 1 - inspect'])
        await assert.rejects(command(arg),/native console/);
    assert.equal(record.goal,undefined);
});

test('reopened Web checkpoint preserves task IDs, dependencies, evidence and independent work',async()=>{
    const progress={status:'blocked',detail:'needs review',evidence:['tested'],review:['checked'],tasks:[
        {id:1,status:'done',task:'first'}, {id:2,status:'blocked',task:'second',note:'offline'},
        {id:3,status:'todo',task:'third',depends_on:[1,2]}, {id:4,status:'in_progress',task:'last',depends_on:[1]}]};
    const record=JSON.parse(JSON.stringify({goal:{objective:'test',done:false,progress},journal:{}}));
    const before=structuredClone(record);
    const calls=[];
    const tasks={send:r=>calls.push(structuredClone(r.goal)),goalRunning:()=>true};
    const command=arg=>goalCommand(record,arg,{sessions:{Agent,save:async()=>{}},tasks});
    assert.match(await command('tasks'),/#2 \[blocked\] second · offline\n#3 \[todo\] third · waiting for #2/);
    const summary=await command('progress');
    assert.match(summary,/Tasks: 1\/4/);
    assert.match(summary,/Ready: #4/);
    assert.doesNotMatch(summary,/third/);
    assert.match(await command('review'),/tested[\s\S]*checked/);
    assert.deepEqual(record,before);
    assert.equal(calls.length,0);
    await assert.rejects(command('resume'),/recovery/);
    delete record.journal;
    await command('resume');
    assert.deepEqual(calls[0].progress.tasks,progress.tasks);
    assert.deepEqual(calls[0].progress.evidence,['tested']);
});

test('native archive windows and linked tasks fail closed before Web resume',async()=>{
    for(const tasks of [{archive:{high:50},active:[]},[{id:1,task:'a',status:'todo',requirement_id:1}]]){
        const record={goal:{objective:'old',progress:{tasks}}};
        const deny=()=>assert.fail('must not erase progress or send');
        await assert.rejects(goalCommand(record,'resume',{sessions:{save:deny},tasks:{send:deny}}),/native console/);
        assert.equal(record.goal.progress.tasks,tasks);
    }
});

test('native budget and verification cannot be stripped by editing or resuming in Web',async()=>{
    const deny=()=>assert.fail('native settings lost');
    for(const field of ['budget','verification','documents','checklist','document_version']){
        const record={goal:{objective:'test',[field]:1}};
        for(const arg of ['edit different','resume'])
            await assert.rejects(goalCommand(record,arg,{sessions:{Agent,save:deny},tasks:{send:deny}}),/native console/);
        assert.equal(record.goal[field],1);
    }
});

test('inspection during verification, pause and live promotion remain distinct',async()=>{
    const record={id:'a',history:[],goal:{objective:'test',plan,attempt:'unique'}};
    const actions=[];
    const tasks={runningId:'a',goalRunning:id=>tasks.runningId===id,cancel:(...args)=>actions.push(args),
        goalCandidate:()=>({text:'tasks',commit:p=>actions.push(p)}),send:()=>assert.fail('unexpected request')};
    const command=(arg,promote=false)=>goalCommand(record,arg,{sessions:{Agent:{...Agent,goal_from_message:row=>JSON.parse(row).content},save:async()=>actions.push('saved')},tasks,promote});
    assert.match(await command('review'),/Host verification: not yet passed/);
    assert.deepEqual(actions,[]);
    assert.match(await command('pause'),/Goal paused/);
    assert.deepEqual(actions,[['a',{pause:true}]]);
    tasks.runningId=null;
    assert.equal(await command('pause'),'No goal running');
    tasks.runningId='a';
    delete record.goal;
    assert.match(await command('',true),/Current task saved/);
    assert.deepEqual(actions.slice(1),['saved',Agent.goal_prompt('tasks',1,0)]);
});

test('legacy review checkpoints still display pending review without dispatch',async()=>{
    const record={goal:{objective:'legacy',progress:{status:'review',detail:'pending',evidence:['attempt']}}};
    const before=structuredClone(record);
    const result=await goalCommand(record,'status',{tasks:{goalRunning:()=>false}});
    assert.match(result,/Awaiting user review: pending/);
    assert.deepEqual(record,before);
});

test('idle append checkpoints the extended objective without authorizing another turn',async()=>{
    const progress={status:'blocked',detail:'old',review:['old approval'],evidence:['proof'],recent:['seen'],tasks:[{id:1,status:'done',task:'first'}]};
    const goal={objective:'base',done:false,turn:2,turns:3,progress};
    const record={goal},writes=[],runs=[];
    const sessions={Agent,save:async r=>writes.push(structuredClone(r.goal))};
    const tasks={send:async(r,text)=>runs.push(text),goalRunning:()=>false};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    for(const invalid of [{done:true},{plan},{budget:{}},{documents:{}},{objective:'x'.repeat(8190)}]){
        record.goal={...goal,...invalid};
        await assert.rejects(command('append 新要求'),/open goal|native console|8192/);
    }
    record.goal=goal;
    await assert.rejects(command('append'),/Usage/);
    tasks.runningId='busy';
    await assert.rejects(command('append more'),/Finish/);
    tasks.runningId=null;
    assert.deepEqual(writes,[]);
    await assert.rejects(goalCommand(record,'append more',{sessions:{save:async()=>{throw Error('disk');}},tasks}),/disk/);
    assert.equal(record.goal,goal);
    assert.match(await command('append  新要求'),/resume/);
    assert.match(await command('status'),/Revision: 2.*1 amendment/);
    assert.match(await command('append 新要求'),/Already/);
    assert.equal(writes.length,1);
    assert.deepEqual(writes[0].progress,{...progress,status:'stopped',detail:'Objective extended',review:[]});
    assert.equal(writes[0].turn,2);
    assert.match(await command('review'),/proof/);
    assert.doesNotMatch(await command('review'),/old approval/);
    assert.deepEqual(runs,[]);
    await command('resume');
    assert.deepEqual(runs,['Session goal: base\n\n+ 新要求\n1/3']);
    assert.deepEqual(record.goal.progress.recent,['seen']);
    record.goal={objective:'base'};
    await command('append clear');
    assert.equal(record.goal.objective,'base\n\n+ clear');
    assert.equal(runs.length,1);
});

test('append preserves prior reviews outside active acceptance and exposes read-only versions',async()=>{
    const record={goal:{objective:'原始🎯',progress:{status:'review',detail:'pending',review:['old approval'],evidence:['proof'],tasks:[]}}};
    const writes=[],runs=[];
    const sessions={Agent,save:async r=>writes.push(structuredClone(r.goal))};
    const tasks={send:async(r,text)=>runs.push(text),goalRunning:()=>false};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    await command('append 一');
    await command('resume');
    assert.deepEqual(record.goal.progress.evidence,['proof']);
    assert.deepEqual(record.goal.progress.review,[]);
    record.goal.progress.review=['second review'];
    await command('append two');
    record.goal=structuredClone(writes.at(-1));
    record.journal={};
    const before=structuredClone(record);
    const history=await command('history');
    assert.match(history,/v0: 原始🎯\nPrevious model review: old approval\nv1: 一\nPrevious model review: second review\nv2: two$/);
    assert.doesNotMatch(await command('review'),/old approval|second review/);
    assert.deepEqual(record,before);
    assert.equal(writes.length,3);
    assert.equal(runs.length,1);
    delete record.journal;
    record.goal.amendments[0].end=999;
    for(const arg of ['history','requirements','append more','resume'])await assert.rejects(command(arg),/Invalid goal history/);
    assert.equal(writes.length,3);
    assert.equal(runs.length,1);
});

test('requirements uses saved boundaries, never version notes or task status, even during recovery',async()=>{
    const base='原始🎯\n\n+ literal';
    const record={journal:{},goal:{objective:base+'\n\n+ clear\nsecond line',
        amendments:[{end:base.length,review:['old approval']}],progress:{tasks:[],review:['new approval']}}};
    const deny=()=>assert.fail('unexpected write, cancellation or request');
    const command=()=>goalCommand(record,'requirements',{blocked:true,
        sessions:{Agent,save:deny},tasks:{runningId:'busy',cancel:deny,send:deny}});
    const before=structuredClone(record);
    assert.equal(await command(),`Goal requirements (local, not verification):\n#1: ${base}\n#2: clear\nsecond line`);
    assert.deepEqual(record,before);
    record.goal={objective:'single'};
    assert.match(await command(),/\n#1: single$/);
    record.goal.documents={};
    await assert.rejects(command(),/native console/);
});

test('append deduplicates only a complete last amendment, not literal suffixes or joined versions',async()=>{
    const base='原始🎯\n\n+ literal';
    const record={goal:{objective:base,turn:5,progress:{tasks:[],evidence:['proof'],review:['old']}}};
    const writes=[];
    const sessions={Agent,save:async r=>writes.push(structuredClone(r.goal))};
    const tasks={send:()=>assert.fail('append must not dispatch'),goalRunning:()=>false};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    const parts=['literal','first\n\n+ second','second','first\n\n+ second\n\n+ second'];
    for(const [index,text] of parts.entries()){
        assert.match(await command('append '+text),/resume/);
        assert.equal(writes.length,index+1);
        record.goal=structuredClone(writes.at(-1));
        assert.match(await command('append '+text),/Already/);
        assert.equal(writes.length,index+1);
        assert.deepEqual(record.goal,writes.at(-1));
    }
    assert.equal(record.goal.turn,5);
    assert.deepEqual(record.goal.progress.evidence,['proof']);
    assert.deepEqual(record.goal.amendments[0].review,['old']);
    assert.equal(record.goal.objective,[base,...parts].join('\n\n+ '));
    assert.match(await command('requirements'),/#5: first\n\n\+ second\n\n\+ second$/);
});

test('amendment intent only proposes review for targeted natural language',()=>{
    for(const text of ['请将以下要求追加到当前已有的 /goal','把测试加到原来的长期目标','追加目标需求：x',
        'append to my goal','UPDATE our long-term goal','include test in /goal','追加到目标'])assert.equal(amendmentIntent(text),true,text);
    for(const text of ['', '更新文档','帮我转成/goal处理',' /goal append add to my goal','!add to my goal',
        'append to src/goal.rs','update /goals','add to my goalkeeper','go to my goal'])assert.equal(amendmentIntent(text),false,text);
});

test('read-only Web goal pages preserve Unicode boundaries and keep reviews on the correct version',async()=>{
    const record={goal:{objective:'base🎯'}};
    for(let i=1;i<=20;i++){
        record.goal.progress={review:['note'+i]};
        await goalCommand(record,`append 内容${i}\n\n+ literal`,{sessions:{save:async()=>{}},tasks:{}});
    }
    record.journal={};
    const before=structuredClone(record);
    const deny=()=>assert.fail('page must not write, run or cancel');
    const show=arg=>goalCommand(record,arg,{sessions:{save:deny},tasks:{runningId:'busy',send:deny,cancel:deny},blocked:true});
    for(const kind of ['requirements','history']){
        let command=kind;
        for(const offset of [0,10,20]){
            const page=await show(command);
            const ids=[...page.matchAll(/^(?:#|v)(\d+): /gm)].map(m=>Number(m[1]));
            assert.deepEqual(ids,Array.from({length:offset===20?1:10},(_,i)=>offset+i+Number(kind==='requirements')));
            if(!offset)assert.match(page,/base🎯/);
            else assert.ok(page.includes(`内容${offset}\n\n+ literal`));
            const notes=[...page.matchAll(/^Previous model review: note(\d+)$/gm)].map(m=>Number(m[1]));
            assert.deepEqual(notes,kind==='history'&&offset<20?ids.map(i=>i+1):[]);
            command=page.match(/Next: \/goal (.+)$/)?.[1];
            assert.equal(command,offset===20?undefined:`${kind} --after ${offset+10}`);
        }
        for(const bad of ['21','9007199254740993','-1','1.5','8 extra','08'])
            await assert.rejects(show(`${kind} --after ${bad}`),/page|native console/);
    }
    assert.deepEqual(record,before);
    record.goal.amendments.at(-1).end=0;
    await assert.rejects(show('requirements'),/Invalid goal history/);
});

test('automatic goal turns honor stricter adapter ceilings, never refill and reject invalid meters',async()=>{
    for(const meter of [{request_limit:2},{price_limit_usd:.25},{request_limit:1.5},{price_limit_usd:NaN},
        {request_limit:0},{price_limit_usd:-1},{request_limit:1000001},{price_limit_usd:'2'}]){
        const {options,requests,limits,record}=bounded();
        options.config={};
        Object.assign(options.task.resources,meter);
        await reviewGoal(options);
        assert.deepEqual(requests,[],JSON.stringify(meter));
        assert.deepEqual(limits,[]);
        assert.equal(record.goal.turn,1);
        assert.match(record.goal.halt,/limit/i);
        assert.equal(record.goal.progress.evidence.length,1);
    }
    const {options,limits}=bounded();
    Object.assign(options.task.resources,{request_limit:5,price_limit_usd:.75});
    options.run=async()=>{options.task.resources={request_limit:50,requests:2,price_limit_usd:10,estimated_usd:.25,priced_responses:2};};
    await reviewGoal(options);
    assert.deepEqual(limits,[[3,.5],[],[1,.25],[]]);
});

test('decimal exhaustion leaves no phantom execution; materially positive remainder still runs',async()=>{
    for(const scale of [1,1e-8])for(const extra of [0,1e-5]){
        const {options,requests,limits,record}=bounded();
        options.config.resources.max_estimated_usd=(.8+extra)*scale;
        options.task.resources.estimated_usd=.6*scale;
        options.run=async text=>{requests.push(text);options.task.resources={requests:1,priced_responses:1,estimated_usd:.2*scale};};
        await reviewGoal(options);
        assert.equal(requests.length,extra?2:1);
        assert.equal(limits.length,requests.length*2);
        assert.match(record.goal.halt,extra?/turn limit/:/cost limit/);
    }
});

test('task and review pages keep cross-page dependencies and do not write or dispatch',async()=>{
    const list=Array.from({length:20},(_,i)=>({id:i+31,task:`item-${i}`,status:i===0?'done':'todo'}));
    list[10].depends_on=[31,32];
    const progress={status:'blocked',detail:'wait',tasks:list,evidence:list.slice(0,9).map(t=>t.task),review:['one','two']};
    const record={goal:{objective:'test',progress},journal:{}};
    const before=structuredClone(record);
    const command=arg=>goalCommand(record,arg,{sessions:{},tasks:{goalRunning:()=>true}});
    const first=await command('tasks');
    assert.match(first,/Tasks: 1\/20[\s\S]*#40 .*Next: \/goal tasks --after 10/s);
    assert.doesNotMatch(first,/#41/);
    const last=await command('tasks --after 10');
    assert.match(last,/#41 \[todo\] item-10 · waiting for #32\n/);
    assert.doesNotMatch(last,/#40|Next:/);
    assert.match(await command('review'),/item-8\none\nNext: \/goal review --after 10/);
    const notes=await command('review --after 10');
    assert.match(notes,/not independent verification.*\ntwo\n/);
    assert.doesNotMatch(notes,/item-|Next:/);
    for(const arg of ['tasks --after 20','review --after 11','tasks --after 99999999999999999999'])
        await assert.rejects(command(arg),/Invalid goal page/);
    for(const arg of ['tasks --after -1','review --after 01'])await assert.rejects(command(arg),/native console/);
    assert.deepEqual(record,before);
    delete record.goal.progress;
    assert.match(await command('tasks'),/Goal \(open\)/);
    await assert.rejects(command('review --after 1'),/Invalid goal page/);
});

test('resume keeps duplicate-work protection even before the first checklist item',async()=>{
    const progress={status:'stopped',detail:'no progress',tasks:[],evidence:['proof'],recent:['seen'],review:[]};
    const record={goal:{objective:'test',done:false,turn:2,turns:3,progress}};
    const sessions={Agent,save:async()=>{}};
    const sent=[];
    const tasks={send:async(_,text)=>sent.push(text),goalRunning:()=>false};
    const resume=()=>goalCommand(record,'resume',{sessions,tasks});
    const before=structuredClone(record);
    sessions.save=async()=>{throw Error('disk full');};
    await assert.rejects(resume(),/disk full/);
    assert.deepEqual(record,before);assert.deepEqual(sent,[]);
    sessions.save=async()=>{};
    await resume();
    assert.equal(record.goal.turn,1);
    assert.deepEqual(record.goal.progress.recent,['seen']);
    assert.match(await goalCommand(record,'review',{sessions,tasks}),/proof/);
    const agent={goal_review(expected,json){
        assert.equal(expected,sent[0]);
        assert.deepEqual(JSON.parse(json),{evidence:['proof'],recent:['seen'],tasks:[]});
        return JSON.stringify(progress);
    }};
    await reviewGoal({record,task:{agent,goalPrompt:sent[0]},sessions,config:{},signal:new AbortController().signal,
        canContinue:()=>true,run:()=>assert.fail('duplicate work must stop')});
    assert.equal(sent.length,1);assert.deepEqual(record.goal.progress,progress);
});

test('native constraints and unknown checkpoint fields survive all Web replacement paths',async()=>{
    const actions=[];
    const sessions={Agent,save:async()=>actions.push('save')};
    const tasks={send:async()=>actions.push('send'),goalRunning:()=>false};
    for(const fields of [{constraints:['stay offline']},{continuous:{usage:{requests:3}}},{elapsed_ms:0},
        {evidence:['proof']},{future_limit:0},{budget:{requests:1}},{progress:{tasks:[{id:1,requirement_id:2}]}}]){
        for(const [arg,done,promote] of [['resume'],['append more'],['edit other'],['clear'],['new goal',true],['literal',true,true]]){
            const record={goal:{objective:'original',done:!!done,...fields}};
            const before=structuredClone(record);
            await assert.rejects(goalCommand(record,arg,{sessions,tasks,promote}),/native console/);
            assert.deepEqual(record,before);assert.deepEqual(actions,[]);
        }
    }
});

test('reviewed usage spans automatic turns, extensions and explicit resume without changing limits',async()=>{
    const {options,record,limits}=bounded();
    const tasks={goalRunning:()=>false,send:async()=>{}};
    const command=arg=>goalCommand(record,arg,{sessions:options.sessions,tasks});
    await reviewGoal(options);
    assert.deepEqual(limits,[[4,.75],[],[2,.5],[]]);
    assert.match(await command('progress'),/Reviewed turns: 3 · measured requests: 6 · priced: 6\/6 · known reference USD: 0.750000/);
    const before=structuredClone(record.goal.observed);
    await command('append more');await command('resume');
    assert.deepEqual(record.goal.observed,before);
    options.task.goalPrompt=Agent.goal_prompt(record.goal.objective,1,3);
    options.task.agent.goal_review=()=>JSON.stringify({status:'blocked',detail:'wait'});
    options.task.resources={requests:3,priced_responses:1,estimated_usd:.125};
    options.sessions.save=async()=>{throw Error('quota');};
    await assert.rejects(reviewGoal(options),/quota/);
    assert.deepEqual(record.goal.observed,before);
    options.sessions.save=async()=>{};
    await reviewGoal(options);
    assert.match(await command('progress'),/Reviewed turns: 4 · measured requests: 9 · priced: 7\/9 · known reference USD: 0.875000/);
    assert.doesNotMatch(await command('tasks'),/measured requests/);
});

test('missing or inconsistent pricing never masquerades as free work',async()=>{
    const {options,record}=bounded();
    options.task.agent.goal_review=()=>JSON.stringify({status:'stopped',detail:'stop'});
    for(const frame of [null,{requests:0},{requests:2,priced_responses:3,estimated_usd:1},
        {requests:1,priced_responses:1,estimated_usd:-1},{requests:2,priced_responses:0,estimated_usd:0}]){
        options.task.resources=frame;await reviewGoal(options);
    }
    const view=()=>goalCommand(record,'progress',{tasks:{goalRunning:()=>false}});
    assert.match(await view(),/Reviewed turns: 5 · measured requests: 5 · priced: 0\/5 · known reference USD: — · missing meters: 2/);
    record.goal.observed.priced=6;
    await assert.rejects(view(),/Invalid observed usage/);
    await assert.rejects(reviewGoal(options),/Invalid observed usage/);
});

test('numbered inline requirements paginate independently of append versions without rewriting history',async()=>{
    const record={goal:{objective:''}};
    const show=arg=>goalCommand(record,arg,{blocked:true,sessions:{Agent},tasks:{goalRunning:()=>false}});
    for(const text of ['1.0 release; 2.0 release','①a；③b','①a；2、b','1. a; 2. ','1) a; 2)b',
        '①；②b','②a：①b；②c','x:①a；②b','：①a；②b','①a；②b；④c','1. a; 2) b','①a；②b\nextra']){
        record.goal.objective=text;
        assert.ok((await show('requirements')).endsWith('#1: '+text));
    }
    for(const [first,last] of [['阶段：①a。','②b'],['Steps: 1、a;', ' 2、b'],['（1）a；','（2）b'],['1) a;',' 2) b']]){
        record.goal.objective=first+last;
        assert.ok((await show('requirements')).endsWith(`#1: ${first}\n#2: ${last}`));
    }
    const base='计划🎯：'+Array.from({length:11},(_,i)=>`${i+1}. work`).join('; ');
    record.goal={objective:base+'\n\n+ ①检查；②交付',amendments:[{end:base.length,review:['old']}]};
    const before=structuredClone(record);
    assert.match(await show('requirements'),/#10:  10\. work;\nNext: \/goal requirements --after 10$/);
    assert.match(await show('requirements --after 10'),/#11:  11\. work\n#12: ①检查；\n#13: ②交付$/);
    assert.ok((await show('history')).endsWith(`v0: ${base}\nPrevious model review: old\nv1: ①检查；②交付`));
    assert.deepEqual(record,before);
});

test('automatic turns stop on missing meters or malformed local caps even before clamping',async()=>{
    for(const config of [{},{max_steps:NaN},{max_steps:'5'},{max_steps:4.5},{max_steps:0},{max_steps:33},
        {max_steps:4,resources:{max_requests:Infinity}},{resources:{max_requests:1000001}},
        {resources:{max_estimated_usd:'1'}},{resources:{max_estimated_usd:NaN}},
        {resources:{max_estimated_usd:Infinity}},{resources:{max_estimated_usd:0}}]){
        const {options,record,limits,requests}=bounded();
        options.config=config;
        const missing=!Object.keys(config).length;
        options.task.resources=missing?null:{...options.task.resources,request_limit:4,price_limit_usd:1};
        let saved;
        options.sessions.save=async row=>{saved=structuredClone(row.goal);};
        await reviewGoal(options);
        assert.deepEqual(requests,[]);assert.deepEqual(limits,[]);
        assert.deepEqual(record.goal,saved);assert.equal(saved.turn,1);
        assert.match(saved.halt,missing?/Missing request count/:/Invalid .*limit/);
        assert.equal(saved.progress.evidence.length,1);
        assert.equal(saved.observed.missing,Number(missing));
    }
    const stepped=bounded();stepped.options.config={max_steps:4};
    await reviewGoal(stepped.options);
    assert.deepEqual(stepped.limits,[[2,undefined],[]]);
    assert.match(stepped.record.goal.halt,/Request limit reached/);
    const {options,limits}=bounded();options.config={};
    await reviewGoal(options);
    assert.deepEqual(limits,[[undefined,undefined],[],[undefined,undefined],[]]);
});

test('progress distinguishes direct blockers, waiting chains and independent ready tasks across pages',async()=>{
    const list=Array.from({length:12},(_,i)=>({id:i+1,task:`task${i+1}`,status:'done'}));
    Object.assign(list[0],{status:'blocked',note:'missing approval'});
    Object.assign(list[1],{status:'todo',depends_on:[1,3]});
    Object.assign(list[10],{status:'todo',depends_on:[2]});
    Object.assign(list[11],{status:'in_progress',depends_on:[4]});
    const record={journal:{},goal:{objective:'inspect',progress:{status:'progress',detail:'checked',tasks:list}}};
    const before=structuredClone(record);
    const show=arg=>goalCommand(record,arg,{sessions:{},tasks:{goalRunning:()=>false},blocked:true});
    const output=await show('progress');
    assert.match(output,/Ready: #12\nBlocked tasks: #1\nWaiting tasks: #2, #11\n/);
    assert.doesNotMatch(output,/missing approval|task12/);
    assert.match(await show('tasks --after 10'),/waiting for #2/);
    assert.deepEqual(record,before);
    list[0].status='done';list[1].status='done';
    const cleared=await show('progress');
    assert.match(cleared,/Ready: #11, #12/);
    assert.doesNotMatch(cleared,/Blocked tasks|Waiting tasks/);
});

test('whole multiline lists paginate without interpreting mixed prose or changing amendment offsets',async()=>{
    const record={goal:{objective:''}};
    const show=arg=>goalCommand(record,arg,{blocked:true,sessions:{Agent},tasks:{goalRunning:()=>false}});
    for(const text of ['1.0 release\n2.0 release','①a\n③b','①a\n2、b','1. a\n2. ','1) a\n2)b',
        '①\n②b','②a\n③b','intro\n①a\n②b','①a\n②b\nextra','```\n1. a\n2. b\n```','①a\n\n②b']){
        record.goal.objective=text;
        assert.ok((await show('requirements')).endsWith('#1: '+text));
    }
    for(const sep of ['\n','\r\n','\r']){
        const base=Array.from({length:11},(_,i)=>`${i+1}. inspect`).join(sep);
        record.goal={objective:base+'\n\n+ ①检查\n②交付',amendments:[{end:base.length,review:[]}]};
        const before=structuredClone(record);
        assert.match(await show('requirements'),/#10: 10\. inspect\nNext: \/goal requirements --after 10$/);
        assert.match(await show('requirements --after 10'),/#11: 11\. inspect\n#12: ①检查\n#13: ②交付$/);
        assert.ok((await show('history')).endsWith(`v0: ${base}\nv1: ①检查\n②交付`));
        assert.deepEqual(record,before);
    }
});

test('edit cannot discard amendments, tasks, evidence or reviews; a plain edit retains usage',async()=>{
    const record={},writes=[],calls=[];
    const observed={turns:2,requests:5,priced:4,usd:0.02,missing:0};
    const sessions={Agent,save:async row=>writes.push(structuredClone(row.goal))};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{send:async()=>calls.push(arg)}});
    for(const fields of [{objective:'a\n\n+ b',amendments:[{end:1,review:[]}]},
        {progress:{tasks:[{id:1}]}},{progress:{evidence:['proof']}},{progress:{review:['decision']}},
        {progress:{recent:['work']}}]){
        record.goal={objective:'old',observed,...fields};
        const before=structuredClone(record);
        await assert.rejects(command('edit new'),/goal append/);
        assert.deepEqual(record,before);assert.deepEqual(writes,[]);
    }
    record.goal={objective:'old',observed,progress:{tasks:[],evidence:[],recent:[],review:[]}};
    const before=structuredClone(record),save=sessions.save;
    sessions.save=async()=>{throw Error('disk');};
    await assert.rejects(command('edit new'),/disk/);assert.deepEqual(record,before);
    sessions.save=save;await command('edit new');
    assert.deepEqual(writes,[{objective:'new',done:false,plan:null,observed}]);
    assert.deepEqual(record.goal,writes[0]);assert.deepEqual(calls,[]);
});

test('paused creation checkpoints without issuing a request or a verification attempt',async()=>{
    const record={history:[]},calls=[],writes=[];
    const sessions={Agent,save:async row=>writes.push(structuredClone(row.goal))};
    const tasks={send:async(row,text)=>calls.push(text),goalRunning:()=>false};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    for(const text of ['--paused','--paused  ','--paused=oops','--paused --paused text','--paused budget 3 12000 - task','--paused auto 13 text','--paused verify {}\ntask','--paused auto 3 '+'🎯'.repeat(2049)])
        await assert.rejects(command(text));
    assert.deepEqual(writes,[]);assert.deepEqual(calls,[]);
    const save=sessions.save;sessions.save=async()=>{throw Error('disk');};
    await assert.rejects(command('--paused test'),/disk/);assert.equal(record.goal,undefined);
    sessions.save=save;
    assert.match(await command('--paused auto 3 inspect'),/saved.*paused/i);
    assert.match(await command('status'),/Auto turn: 1\/3[\s\S]*goal resume/);
    await assert.rejects(command('--paused overwrite'),/Open goal/);
    assert.deepEqual(writes,[record.goal]);assert.deepEqual(calls,[]);
    await command('resume');assert.deepEqual(calls,['Session goal: inspect\n1/3']);
    await command('clear');await command('--paused verify '+plan+'\nverify result');
    assert.equal(record.goal.plan,plan);assert.equal(record.goal.attempt,undefined);
    record.history=[{role:'user',content:'Session goal: verify result\n1/0\nHost verification attempt: undefined'},
        {role:'assistant',_i_verification_status:'passed'}];
    assert.match(await command('status'),/Host verification: not yet passed/);
    assert.equal(calls.length,1);await command('resume');
    assert.ok(record.goal.attempt);assert.ok(calls[1].endsWith(record.goal.attempt));
});

test('paused long documents keep only the head in the goal and read ten segments at a time',async()=>{
    const record={id:'one',revision:7,workspaceId:'default'},rows=[],reads=[];
    const sessions={Agent,save:async(_,options)=>rows.push(...options.goalRows),store:{goalRows:async(id,start,end,revision)=>{
        reads.push([id,start,end,revision]);return rows.slice(start,end);
    }}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')}});
    const text='🎯'.repeat(25000)+'\nlast';
    const saving=command('--paused '+text);
    await assert.rejects(command('clear'),/Wait/);await saving;
    await assert.rejects(command('append-doc '+('x\n'.repeat(4100))),/4096/);
    await assert.rejects(command('append-doc \ud800'),/UTF-8/);
    const head=record.goal.webDocument;
    record.goal.webDocument={...head,count:0};await assert.rejects(command('status'),/Invalid document/);
    record.goal.webDocument={...head,count:Number.MAX_SAFE_INTEGER};await assert.rejects(command('append-doc more'),/Invalid segment/);
    record.goal.webDocument=head;
    record.journal={};await assert.rejects(command('clear'),/Cannot change/);delete record.journal;
    assert.ok(JSON.stringify(record.goal).length<500);
    assert.equal(rows.map(r=>r.text).join(''),text);
    assert.ok(rows.every(r=>Buffer.byteLength(r.text)<=8192));
    const count=rows.length;
    await command('append-doc extra');assert.equal(rows.length,count+1);
    assert.match(await command('append-doc extra'),/Already/);
    assert.match(await command('requirements'),/Next: \/goal requirements --after 10/);
    assert.deepEqual(reads.at(-1),['one',0,10,7]);
    assert.match(await command('history --after 10'),/v2.*extra/s);
    assert.match(await command('status'),/segments/);
    for(const arg of ['resume','edit bad','append bad','--paused bad','history --after 999','append-doc','append-doc '+'x'.repeat(1048577)])await assert.rejects(command(arg));
    const before=structuredClone(record);sessions.save=async()=>{throw Error('disk');};
    await assert.rejects(command('append-doc failed'),/disk/);assert.deepEqual(record,before);
    rows.pop();await assert.rejects(command('history --after 10'),/missing/);
    sessions.save=async row=>assert.equal(row.goal,null);
    assert.equal(await command('clear'),'Goal cleared');
    const temp={workspaceId:'temp-00000000-0000-4000-8000-000000000000'};
    await assert.rejects(goalCommand(temp,'--paused '+text,{sessions,tasks:{}}),/persistent/);
});

test('document checklist indexes explicit tasks, not prose, continuations or claimed approvals',async()=>{
    const record={id:'doc',workspaceId:'default'},rows=[];
    const sessions={Agent,save:async(_,options)=>rows.push(...options.goalRows),store:{goalRows:async(_,a,b)=>rows.slice(a,b)}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')}});
    const text='intro\n- [ ] P0 first\n- [x] approved\n- [ ]   \n'+'🎯'.repeat(2047)+'- [ ] fake\n- [ ] P3 '+ 'a'.repeat(8400);
    await command('--paused '+text);
    assert.equal(rows.map(r=>r.text).join(''),text);
    assert.equal(record.goal.webDocument.taskCount,3);
    assert.equal(rows[1].task.priority,0);
    assert.equal(rows[5].task,undefined);
    const page=await command('tasks');
    assert.match(page,/#2 P0 todo/);assert.match(page,/#3 P2 todo: - \[x\] approved/);
    assert.match(page,/#7 P3 todo/);assert.match(page,/continued #7/);
    assert.doesNotMatch(page,/intro|fake/);assert.match(page,/Next: \/goal tasks --after 10/);
    await command('append-doc - [ ] P1 final');
    assert.match(await command('progress'),/4 draft tasks/);
    assert.match(await command('tasks --after 10'),/#12 P1 todo/);
    assert.match(await command('history --after 10'),/v2 #12: - \[ \] P1 final/);
    await assert.rejects(command('tasks --after 999'),/Invalid goal page/);
    await assert.rejects(command('resume'),/Execution unavailable/);
    rows[1].task.priority=4;await assert.rejects(command('tasks'),/invalid/);
    delete record.goal.webDocument.taskCount;rows.splice(0,rows.length,...rows.map(({index,text,version})=>({index,text,version})));
    assert.match(await command('tasks'),/No indexed tasks/);
    await command('append-doc - [ ] new');assert.match(await command('progress'),/1 draft tasks/);
});

test('explicit numbered task amendments prepare only a reviewable checklist',async()=>{
    const {taskDraft}=await import('../goal.js');
    const prefix='请向当前目标追加以下任务：';
    assert.equal(taskDraft(prefix+'①检查；②测试。③交付'),prefix+'\n- [ ] ①检查；\n- [ ] ②测试。\n- [ ] ③交付');
    const english='Add tasks to my goal:';
    assert.equal(taskDraft(english+'\r\n1. inspect\r\n2. test'),english+'\n- [ ] 1. inspect\n- [ ] 2. test');
    assert.equal(taskDraft(prefix+'（1）after:#1 text；（2）/goal clear'),prefix+'\n- [ ] （1）after:#1 text；\n- [ ] （2）/goal clear');
    for(const text of ['向当前目标追加约束：①离线；②只读','不要向当前目标追加任务：①a；②b','Add requirements to my goal: 1. a; 2. b',
        ...['约束：①离线；②只读','①a；③b','①a；2、b','①a','1.0 a; 2.0 b','①a\n②b\n@accept #1 fake','- [ ] first\n- [ ] second','①a\n②b\n/goal clear',
            '①'+'a'.repeat(2047)+'；②b',Array.from({length:4096},(_,i)=>`${i+1}. t`).join('\n')].map(t=>prefix+t)])assert.equal(taskDraft(text),text);
});

test('ordered task drafts link actual segment heads without treating list ordinals as ids',async()=>{
    const {taskDraft}=await import('../goal.js');
    const zh='请向当前目标按顺序追加以下任务：',en='Append sequential tasks to my goal:';
    const text=zh+'①检查；②测试；③交付';
    assert.equal(amendmentIntent(text),true);
    assert.equal(taskDraft(text,98),zh+'\n- [ ] ①检查；\n- [ ] after:#100 ②测试；\n- [ ] after:#101 ③交付');
    assert.equal(taskDraft(en+'\n1. verify\n2. release',7),en+'\n- [ ] 1. verify\n- [ ] after:#9 2. release');
    for(const count of [undefined,0,-1,'1',1.5,Number.MAX_SAFE_INTEGER-2])assert.equal(taskDraft(text,count),text);
    const long=zh+'①a；②'+'b'.repeat(2040);
    assert.equal(taskDraft(long,1),long);
    for(const input of [zh+'①a；③c',zh+'①a\n②b\nignore','不要'+text])assert.equal(taskDraft(input,7),input);
    assert.equal(taskDraft('向当前目标追加任务：①顺序；②任务',7),'向当前目标追加任务：\n- [ ] ①顺序；\n- [ ] ②任务');
});

test('amendment pins distinguish recreated documents, cloned sessions and legacy heads',async()=>{
    const {amendmentPin}=await import('../goal.js');
    const record={id:'pin',workspaceId:'default',revision:4},rows=[];
    const sessions={Agent,save:async(_,options)=>options?.goalRows?rows.push(...options.goalRows):rows.splice(0)};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')}});
    const initial='--paused '+'a'.repeat(9000);
    await command(initial);
    const pin=await amendmentPin(record),draft=`append-doc --at ${pin} first`;
    assert.match(pin,/^v1:[a-f0-9]{64}$/);
    const before=structuredClone(record);
    record.id='clone';await assert.rejects(command(draft),/Document identity changed/);
    record.id='pin';record.workspaceId='other';await assert.rejects(command(draft),/Document identity changed/);
    record.workspaceId='default';assert.deepEqual(record,before);
    await command('clear');await command(initial);
    assert.notEqual(await amendmentPin(record),pin);
    const snapshot=structuredClone({record,rows});
    await assert.rejects(command(draft),/Document identity changed/);
    await assert.rejects(command('append-doc --at v1:bad next'),/Expected/);
    assert.deepEqual({record,rows},snapshot);
    delete record.goal.webDocument.instance;
    const legacy=await amendmentPin(record);
    assert.equal(await amendmentPin(structuredClone(record)),legacy);
    await command(`append-doc --at ${legacy} upgraded`);
    const instance=record.goal.webDocument.instance;assert.ok(instance);
    const next=await amendmentPin(record);
    const pending=command(`append-doc --at ${next} conflict`);record.revision++;
    await assert.rejects(pending,/changed/);assert.equal(rows.at(-1).text,'upgraded');
    await command(`append-doc --at ${next} success`);
    assert.equal(record.goal.webDocument.instance,instance);assert.equal(rows.at(-1).text,'success');
});

test('version-bound amendments never silently rebase or become literal prose',async()=>{
    const record={id:'pin',workspaceId:'default',revision:4},rows=[];
    const sessions={Agent,save:async(_,options)=>rows.push(...options.goalRows),store:{goalRows:async(_,a,b)=>rows.slice(a,b)}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')}});
    await command('--paused - [ ] base\n'+'a'.repeat(9000));
    const draft='append-doc --at v1 - [ ] after:#1 next\n@accept #7 test';
    await command('append-doc - [ ] unrelated');
    const before=structuredClone({record,rows});
    for(const arg of [draft,'append-doc --at v3 future','append-doc --at v02 bad','append-doc --at','append-doc --at v2','append-doc --at v2   ']){
        await assert.rejects(command(arg),/version changed|Expected/);
        assert.deepEqual({record,rows},before);
    }
    await command('append-doc --at v2 - [ ] after:#1 next\n@accept #8 test');
    assert.deepEqual(rows[7].task.after,[1]);assert.equal(rows[8].review.id,8);
    assert.equal(record.goal.webDocument.version,3);
    await assert.rejects(command('append-doc --at v2 repeat'),/version changed/);
});

test('document links require earlier task heads and review notes never grant acceptance',async()=>{
    const record={id:'links',workspaceId:'default',revision:4},rows=[],reads=[];
    const sessions={Agent,save:async(_,options)=>rows.push(...options.goalRows),store:{goalRows:async(_,a,b,r)=>{
        reads.push([a,b,r]);return rows.slice(a,b);
    }}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')}});
    await command('--paused - [ ] base\n- [ ] P1 after:#1 next\n@accept #2 tests pass\n'+'a'.repeat(17000));
    assert.deepEqual(rows[1].task.after,[1]);assert.equal(rows.length,12);
    assert.match(await command('review'),/#2 acceptance: tests pass[\s\S]*Next: \/goal review --after 10/);
    assert.match(await command('review --after 10'),/No review/);
    reads.length=0;
    await command('append-doc - [x] after:#1,#2 final\n@evidence #2 approved\n@accept #13 verify output');
    assert.deepEqual(reads,[[0,1,4],[1,2,4]]);
    assert.match(await command('tasks --after 10'),/#13 P2 todo · waits for #1, #2/);
    assert.match(await command('review --after 10'),/#2 unverified evidence: approved[\s\S]*#13 acceptance: verify output/);
    assert.match(await command('tasks'),/#2 P1 todo/);
    const prior=structuredClone({record,rows});
    for(const text of ['- [ ] after:#16 self','- [ ] after:#1,#1 dup','- [ ] after:#0 bad','- [ ] after:#3 note',
        '- [ ] after:#4 text','- [ ] after:#20 forward','@accept #2','@evidence #13 '+'x'.repeat(2200),
        '- [ ] long'+'a'.repeat(3000)+'\n@accept #17 continuation']){
        await assert.rejects(command('append-doc '+text),/Invalid document/);
        assert.deepEqual({record,rows},prior);
    }
    sessions.store.goalRows=async()=>{throw Error('revision conflict');};
    await assert.rejects(command('append-doc @accept #1 check'),/revision conflict/);
    assert.deepEqual({record,rows},prior);
});

test('document link checks bound prior reads and reject revision changes before checkpoint',async()=>{
    const record={id:'race',workspaceId:'default',revision:4},rows=[];
    let reads=0;
    const sessions={Agent,save:async(_,options)=>rows.push(...options.goalRows),store:{goalRows:async(_,a,b)=>{
        reads++;record.revision++;return rows.slice(a,b);
    }}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{}});
    await command('--paused '+('- [ ] '+'x'.repeat(150)+'\n').repeat(65));
    const head=structuredClone(record.goal);
    await assert.rejects(command('append-doc '+Array.from({length:65},(_,i)=>`@accept #${i+1} check`).join('\n')),/64 earlier/);
    assert.equal(reads,0);
    await assert.rejects(command('append-doc @accept #1 check'),/changed while indexing/);
    assert.equal(reads,1);assert.equal(rows.length,65);assert.deepEqual(record.goal,head);
});

test('document host checks require explicit canonical paths and persist observations only',async()=>{
    const record={id:'checks',workspaceId:'default',revision:4},rows=[],calls=[];
    const sessions={Agent,save:async(_,options)=>rows.push(...options.goalRows),store:{goalRows:async(_,a,b)=>rows.slice(a,b)}};
    const hash='a'.repeat(64),check=`check-doc #1 ${hash} out/result.txt`;
    const command=(arg,extra={})=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')},
        fileScope:(id,fn)=>fn(path=>{calls.push([id,path]);return hash;}),...extra});
    await assert.rejects(command(check),/native/);
    await command('--paused - [ ] base\n@evidence #1 host passed\n'+'a'.repeat(9000));
    const before=structuredClone(record);
    for(const arg of ['check-doc',check.replace('#1','#2'),check.replace(hash,'bad'),...['/tmp/x','../x','x//y','./x','x\ny'].map(path=>check.replace('out/result.txt',path))])await assert.rejects(command(arg));
    await assert.rejects(command(check,{blocked:true}));
    assert.deepEqual(calls,[]);assert.deepEqual(record,before);
    assert.match(await command(check),/SHA-256 match/);
    assert.deepEqual(calls,[['default','out/result.txt']]);
    assert.equal(record.goal.webDocument.digest,before.goal.webDocument.digest);
    await command(check,{fileScope:(_,fn)=>fn(async()=>null)});await command(check,{fileScope:(_,fn)=>fn(async()=>'b'.repeat(64))});
    assert.match(await command('review'),/unverified evidence: host passed[\s\S]*SHA-256 match[\s\S]*SHA-256 missing[\s\S]*SHA-256 mismatch/);
    assert.match(await command('tasks'),/#1 P2 todo/);assert.equal(record.goal.done,false);
    const prior=structuredClone(record.goal),count=rows.length;
    await assert.rejects(command(check,{fileScope:(_,fn)=>fn(async()=>{throw Error('denied');})}),/denied/);
    await assert.rejects(command(check,{fileScope:(_,fn)=>fn(async()=>{record.revision++;return hash;})}),/changed/);
    sessions.save=async()=>{throw Error('disk');};await assert.rejects(command(check),/disk/);
    assert.deepEqual(record.goal,prior);assert.equal(rows.length,count);
});

test('document file groups validate before reads and checkpoint all observations together',async()=>{
    const record={id:'group',workspaceId:'default',revision:4},rows=[],calls=[];
    const sessions={Agent,save:async(_,options)=>rows.push(...options.goalRows),store:{goalRows:async(_,a,b)=>rows.slice(a,b)}};
    const hash='a'.repeat(64),check=`check-doc #1 ${hash} first.txt`,group=check+`\n${hash} second.txt`;
    const command=(arg,extra={})=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')},
        fileScope:async(id,fn)=>{assert.equal(id,'default');return fn(async path=>{calls.push(path);return hash;});},...extra});
    await command('--paused - [ ] base\n'+'a'.repeat(9000));
    const before=structuredClone(record),length=rows.length;
    for(const text of [group.replace('second','first'),group.replace('second','../second'),group+'\n/goal clear',
        check+Array.from({length:8},(_,i)=>`\n${hash} file${i}`).join('')])await assert.rejects(command(text));
    assert.deepEqual(calls,[]);
    await assert.rejects(command(group,{fileScope:(_,fn)=>fn(async path=>{if(path==='second.txt')throw Error('denied');return hash;})}),/denied/);
    await assert.rejects(command(group,{fileScope:(_,fn)=>fn(async path=>{
        assert.equal(path,'first.txt');record.pendingMessages=[{}];return hash;
    })}),/changed/);
    delete record.pendingMessages;
    assert.deepEqual(record,before);assert.equal(rows.length,length);
    assert.match(await command(group),/Group v2: 2\/2 matched/);
    assert.deepEqual(calls,['first.txt','second.txt']);assert.equal(rows.length,length+2);
    assert.deepEqual(rows.slice(-2).map(row=>row.version),[2,2]);
    assert.match(await command(group,{fileScope:(_,fn)=>fn(async path=>path==='first.txt'?hash:null)}),/Group v3: 1\/2 matched/);
    assert.match(await command('review'),/Group v3: 1\/2 matched[\s\S]*SHA-256 missing/);
    assert.equal(record.goal.done,false);
});

test('explicit document acceptance requires current version, accepted parents and all files',async()=>{
    const record={id:'gate',workspaceId:'default',revision:4},rows=[],hash='a'.repeat(64);
    const sessions={Agent,save:async(_,options)=>{
        rows.push(...options.goalRows);
        if(options.acceptTask)rows[options.acceptTask.id-1].accepted=options.acceptTask;
    },store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    let reads=0;
    const command=(arg,extra={})=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')},
        fileScope:(_,fn)=>fn(async path=>{reads++;return path==='bad'?null:hash;}),...extra});
    const accept=(id,v)=>`check-doc --accept v${v} #${id} ${hash} good`;
    await command('--paused - [x] base\n- [ ] after:#1 next\n@evidence #1 approved\n'+'a'.repeat(9000));
    const before=structuredClone(record);
    await assert.rejects(command(accept(2,1)),/Waiting/);
    await assert.rejects(command(accept(1,2)),/version/);
    assert.equal(reads,0);assert.deepEqual(record,before);
    await command(accept(1,1)+`\n${hash} bad`);assert.equal(rows[0].accepted,undefined);
    await assert.rejects(command(accept(2,2)),/Waiting/);
    await command(accept(1,2));assert.match(await command('tasks'),/#1 P2 accepted v3[\s\S]*#2 P2 todo · ready/);
    await assert.rejects(command(accept(1,3)),/already accepted/);
    await command(accept(2,3));assert.match(await command('review --after 10'),/#2 accepted v4/);
    await assert.rejects(command('append-doc @accept #1 changed'),/accepted/);
    rows[1].task.after=[2];await assert.rejects(command('tasks'),/dependencies/);
    assert.equal(record.goal.done,false);
});

test('ready queue walks stable priority passes, skipping blocked tasks without reading unrelated pages',async()=>{
    const record={id:'ready',workspaceId:'default',revision:4},rows=[],reads=[];
    const sessions={Agent,save:async(_,options)=>rows.push(...options.goalRows),store:{goalRows:async(_,a,b)=>{
        reads.push([a,b]);return structuredClone(rows.slice(a,b));
    }}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')}});
    await command('--paused - [ ] P3 base\n- [ ] P0 after:#1 blocked\n- [ ] P0 after:#1 blocked too\n- [ ] P1 middle\n'+'note\n'.repeat(6)+'- [ ] P0 urgent\n- [ ] P0 independent\n- [ ] long'+'a'.repeat(9000));
    const before=structuredClone(record);
    let page=await command('tasks --ready');
    assert.match(page,/No ready tasks[\s\S]*Next: \/goal tasks --ready v1 P0 --after 10/);
    assert.deepEqual(reads,[[0,10]]);
    const ids=[];
    for(let i=0;i<8;i++){
        ids.push(...Array.from(page.matchAll(/^#(\d+) P\d ready/gm),m=>Number(m[1])));
        const next=page.match(/^Next: \/goal (.*)$/m);if(!next)break;
        page=await command(next[1]);
    }
    assert.deepEqual(ids,[11,12,4,13,1]);assert.doesNotMatch(page,/Next:/);assert.deepEqual(record,before);
    await command('append-doc - [ ] P0 new');
    await assert.rejects(command('tasks --ready v1 P0 --after 10'),/version/);
    await assert.rejects(command('tasks --ready v2 P0 --after 999'),/Invalid goal page/);
    await command('append-doc - [ ] P0 after:#1 later\n- [ ] P0 after:#1 another');
    reads.length=0;
    assert.match(await command('tasks --ready v3 P0 --after 10'),/#18 P0 ready/);
    assert.deepEqual(reads,[[10,20],[0,1]]);
    sessions.store.goalRows=async()=>{record.revision++;return rows.slice(0,10);};
    await assert.rejects(command('tasks --ready'),/changed/);
});

test('corrupt parent acceptance cannot unlock a task or authorize file reads',async()=>{
    const record={id:'gate',revision:1,workspaceId:'default'},rows=[];
    const sessions={Agent,save:async(_,opts)=>rows.push(...opts.goalRows),store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{},fileScope:()=>assert.fail('read')});
    await command('--paused - [ ] P1 base\n- [ ] P0 after:#1 next\n'+'a'.repeat(9000));
    await command('append-doc note');
    const before=structuredClone(record);
    for(const version of [undefined,0,1,1.5,'2',3]){
        rows[0].accepted={id:1,version};
        assert.doesNotMatch(await command('tasks --resumable'),/#2 P0 ready/);
        await assert.rejects(command(`check-doc --accept v2 #2 ${'a'.repeat(64)} local`),/Waiting for #1/);
        assert.match(await command(`review --resume v2\n#2 ${'a'.repeat(64)} local`),/No dispatchable tasks/);
    }
    rows[0].accepted={id:1,version:2};
    for(const after of [null,[1,1],[2],['1']]){
        rows[1].task.after=after;
        await assert.rejects(command('tasks --resumable'),/Invalid document dependencies/);
    }
    rows[1].task.after=[1];
    record.goal.webDocument.version='2';
    await assert.rejects(command('tasks --resumable'),/Invalid document head/);
    record.goal.webDocument.version=2;
    assert.match(await command('tasks --resumable'),/#2 P0 ready/);
    assert.deepEqual(record,before);
});

test('resumable queue pins each page and only includes fresh unaccepted ready heads',async()=>{
    const record={id:'resumable',workspaceId:'default',revision:4},rows=[],reads=[];
    const sessions={Agent,save:async(_,opts)=>rows.push(...opts.goalRows),store:{goalRows:async(_,a,b)=>{
        reads.push([a,b]);return structuredClone(rows.slice(a,b));
    }}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{}});
    await command('--paused - [ ] P0 previous\n- [ ] P0 legacy\n- [ ] P0 checked\n- [ ] P0 after:#1 blocked\n- [ ] P0 malformed\n'+'note\n'.repeat(5)+'- [ ] P0 after:#3 first\n- [ ] P2 second\n- [ ] P3 long'+'a'.repeat(9000));
    rows[0].fresh=false;delete rows[1].fresh;rows[2].accepted={id:3,version:2};rows[4].fresh='true';
    await command('append-doc note');
    const before=structuredClone({record,rows});
    assert.match(await command('progress'),/tasks --resumable/);
    let page=await command('tasks --resumable');
    assert.match(page,/No resumable tasks on this page.[\s\S]*Next: \/goal tasks --resumable v2 P0 --after 10/);
    assert.deepEqual(reads,[[0,10]]);
    const ids=[];
    for(let i=0;i<8;i++){
        ids.push(...Array.from(page.matchAll(/^#(\d+) P\d ready/gm),m=>Number(m[1])));
        const next=page.match(/^Next: \/goal (tasks --resumable .*)$/m);if(!next)break;
        page=await command(next[1]);
    }
    assert.deepEqual(ids,[11,12,13]);assert.doesNotMatch(page,/Next:/);
    assert.match(await command('tasks --ready'),/#1 P0 ready: .*previous/);
    assert.deepEqual({record,rows},before);
    await command('append-doc - [ ] P0 added');
    await assert.rejects(command('tasks --resumable v2 P0 --after 10'),/Restart \/goal tasks --resumable/);
});

test('local check run schedules authorized tasks only and preserves each checkpoint on failure',async()=>{
    const record={id:'seq',workspaceId:'default',revision:4},rows=[],hash='a'.repeat(64),reads=[];
    const sessions={Agent,save:async(_,options)=>{
        rows.push(...options.goalRows);record.revision++;
        if(options.acceptTask)rows[options.acceptTask.id-1].accepted=options.acceptTask;
    },store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{send:()=>assert.fail('dispatch')},
        fileScope:(_,fn)=>fn(async path=>{reads.push(path);if(path==='fail')throw new Error('IO');return path==='bad'?null:hash;})});
    await command('--paused - [ ] P2 base\n- [ ] P0 after:#1 next\n- [ ] P1 other\n- [ ] P0 after:#3 child\n'+'a'.repeat(9000));
    const run=(v,...lines)=>command(`check-doc --run v${v}\n`+lines.map(([id,path])=>`#${id} ${hash} ${path}`).join('\n'));
    for(const lines of [[],[[1,'ok'],[1,'other']],[[1,'ok'],[2,'../bad']],[[1,'ok'],[5,'no']],Array(9).fill([1,'x'])])
        await assert.rejects(run(1,...lines));
    await assert.rejects(run(2,[1,'ok']),/version/);assert.deepEqual(reads,[]);
    const result=await run(1,[2,'next'],[4,'child'],[1,'base'],[3,'bad']);
    assert.deepEqual(reads,['bad','base','next']);assert.match(result,/#3 SHA-256 missing[\s\S]*#2 accepted v4[\s\S]*#4 waiting for #3/);
    await assert.rejects(run(4,[1,'base']),/already accepted/);
    await assert.rejects(run(4,[3,'other'],[4,'fail']),/IO/);
    assert.equal(record.goal.webDocument.version,5);assert.equal(rows[2].accepted.version,5);assert.equal(rows[3].accepted,undefined);
    const read=sessions.store.goalRows;
    sessions.store.goalRows=async(...args)=>{record.revision++;return read(...args);};
    await assert.rejects(run(5,[4,'child']),/changed before/);
    sessions.store.goalRows=read;
    const save=sessions.save;
    sessions.save=async(...args)=>{await save(...args);record.workspaceId='another';};
    await assert.rejects(run(5,[4,'child']),/changed during/);
    assert.equal(rows[3].accepted.version,6);
    assert.deepEqual(reads,['bad','base','next','other','fail','child']);
    record.workspaceId='default';reads.length=0;
    await command('append-doc - [ ] P1 after:#4 last');
    const id=rows.length;rows.at(-1).fresh=false;
    const resume=v=>`check-doc --resume v${v}\n#${id} ${hash} last\n#4 ${hash} child\n#1 ${hash} base`;
    await assert.rejects(command(resume(6)),/version/);
    await assert.rejects(command(resume(7).replace('child','../bad')),/path/i);
    const accepted=rows[0].accepted;rows[0].accepted={id:1,version:8};
    await assert.rejects(command(resume(7)),/Invalid acceptance/);
    assert.deepEqual(reads,[]);rows[0].accepted=accepted;
    await assert.rejects(command(resume(7).replace(' last',' fail')),/IO/);
    assert.equal(record.goal.webDocument.version,7);
    assert.match(await command(resume(7)),/#4 skipped · accepted v6[\s\S]*#1 skipped · accepted v3[\s\S]*accepted v8/);
    assert.deepEqual(reads,['fail','last']);reads.length=0;
    assert.match(await command(resume(8)),/skipped · accepted v8/);
    assert.deepEqual(reads,[]);assert.equal(record.goal.webDocument.version,8);
});

test('document context is explicitly scoped to linked constraints and acceptance criteria',async()=>{
    const record={id:'ctx',workspaceId:'default',revision:4},rows=[],sent=[];
    const sessions={Agent,save:async(_,options)=>rows.push(...structuredClone(options.goalRows)),
        store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    const tasks={documentGuard:()=>()=>{},send:async(_,text)=>sent.push(text)};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    await command('--paused - [ ] base\n- [ ] other\n@constraint #1 no uploads\n@accept #1 local test\n@evidence #1 secret\n@constraint #2 unrelated\n'+'a'.repeat(9000));
    const send=(v,ids)=>command(`send-doc v${v} #1 --context ${ids} --current`);
    for(const ids of ['#3,#3','#5','#6','#2','#999','#7','#3,#4,#5,#6,#7,#8,#9,#10,#11'])await assert.rejects(send(1,ids));
    assert.equal(record.goal.webDocument.version,1);assert.deepEqual(sent,[]);
    await send(1,'#3,#4');assert.match(sent[0],/no uploads[\s\S]*local test/);assert.doesNotMatch(sent[0],/secret|unrelated/);
    assert.match(rows.at(-1).review.body,/context #3,#4/);assert.doesNotMatch(rows.at(-1).review.body,/uploads/);
    await command('append-doc @constraint #1 '+ '🎯'.repeat(1500)+'\n@accept #1 '+'🎯'.repeat(1500));
    await assert.rejects(send(3,'#13,#14'),/split/);assert.equal(sent.length,1);
    rows[2].review.body='corrupt';await assert.rejects(send(3,'#3'),/context/);
    await assert.rejects(command('append-doc @constraint #2'),/review note/);
    rows[0].accepted={id:1,version:3};await assert.rejects(command('append-doc @constraint #1 changed'),/accepted/);
});

test('document dispatch validates local acceptance before sending and checks only after clean completion',async()=>{
    const record={id:'verify',workspaceId:'default',revision:4},rows=[],sent=[],reads=[],hash='a'.repeat(64);
    const sessions={Agent,save:async(_,options)=>{
        rows.push(...structuredClone(options.goalRows));
        if(options.acceptTask)rows[options.acceptTask.id-1].accepted=options.acceptTask;
    },store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    let outcome=false;
    const tasks={documentGuard:()=>()=>{if(record.queuePaused)throw new Error('paused');},send:async(_,text)=>{
        sent.push(text);if(outcome==='pause')record.queuePaused=true;return outcome!==false;
    }};
    const fileScope=(_,fn)=>fn(async path=>{reads.push(path);if(path==='fail')throw new Error('IO');return path==='bad'?null:hash;});
    const command=arg=>goalCommand(record,arg,{sessions,tasks,fileScope});
    await command('--paused - [ ] base\n- [ ] after:#1 next\n@constraint #1 offline\n'+'a'.repeat(9000));
    const send=(v,checks)=>command(`send-doc v${v} #1 --context #3 --current --accept-files\n${checks}`);
    for(const input of ['bad',`${hash} ../escape`,`${hash} ok\n${hash} ok`,Array.from({length:9},(_,i)=>`${hash} ${i}`).join('\n')])
        await assert.rejects(send(1,input));
    assert.deepEqual(sent,[]);assert.equal(record.goal.webDocument.version,1);
    await send(1,`${hash} good`);assert.equal(record.goal.webDocument.version,2);assert.deepEqual(reads,[]);
    outcome='pause';await assert.rejects(send(2,`${hash} good`),/paused/);assert.deepEqual(reads,[]);
    record.queuePaused=false;outcome=true;
    await assert.rejects(send(3,`${hash} fail`),/IO/);assert.equal(record.goal.webDocument.version,4);
    await assert.rejects(send(3,`${hash} fail`),/version/);assert.equal(sent.length,3);
    assert.match(await send(4,`${hash} good\n${hash} bad`),/1\/2 matched/);assert.equal(rows[0].accepted,undefined);
    const interrupted=(_,fn)=>fn(async()=>{record.queuePaused=true;return hash;});
    await assert.rejects(goalCommand(record,`send-doc v6 #1 --context #3 --current --accept-files\n${hash} good`,
        {sessions,tasks,fileScope:interrupted}),/paused/);
    assert.equal(rows[0].accepted,undefined);assert.equal(record.goal.webDocument.version,7);
    record.queuePaused=false;
    assert.match(await send(7,`${hash} good\n${hash} other`),/accepted v9/);
    assert.match(await command('tasks'),/#2 P2 todo · ready/);
    assert.equal(sent.length,6);for(const text of sent){assert.match(text,/offline/);assert.ok(!text.includes(hash));}
});

test('local resume preview shares dispatch validation without authorization or side effects',async()=>{
    const record={id:'preview',revision:4,workspaceId:'default'},rows=[],hash='a'.repeat(64);
    const sessions={Agent,save:async(_,opts)=>rows.push(...opts.goalRows),store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    await goalCommand(record,'--paused - [ ] base\n- [ ] P0 after:#1 next\n- [ ] P1 other\n@constraint #1 SECRET\n'+'a'.repeat(9000),{sessions,tasks:{}});
    const preview=(line=`#1 --context #4 ${hash} private`,v=1)=>goalCommand(record,`review --resume v${v}\n#2 ${hash} b\n${line}\n#3 ${hash} c`,{sessions,tasks:{}});
    const before=structuredClone({record,rows});
    const report=await preview();assert.match(report,/#3 P1 ready now[\s\S]*#1 P2 ready now · context #4[\s\S]*#2 waiting for #1/);
    assert.doesNotMatch(report,/SECRET|private|aaaaaa/);
    await assert.rejects(preview(undefined,2),/version/);await assert.rejects(preview(`#1 ${hash} ../a`));
    await assert.rejects(preview(`#1 --context #2 ${hash} a`),/linked/);
    assert.deepEqual({record,rows},before);
    rows[0].fresh=false;rows[2].accepted={version:1};
    assert.match(await preview(),/#3 skipped · invalid acceptance/);
    await goalCommand(record,'append-doc note',{sessions,tasks:{}});
    rows[2].accepted={id:3,version:2};
    assert.match(await preview(undefined,2),/#1 skipped · prior attempt or legacy task[\s\S]*#3 skipped · accepted[\s\S]*#2 waiting for #1/);
});

test('resume forecasts priority changes, transitive waits and the maximum task count without dispatch',async()=>{
    const record={id:'forecast',revision:1,workspaceId:'default'},rows=[];
    const sessions={Agent,save:async(_,opts)=>rows.push(...opts.goalRows),store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    await goalCommand(record,'--paused - [ ] P1 base\n- [ ] P0 after:#1 next\n- [ ] P3 independent\n- [ ] P0 after:#2 final\n- [ ] P1 after:#4 extra\n'+'a'.repeat(9000),{sessions,tasks:{}});
    const preview=(...ids)=>goalCommand(record,'review --resume v1\n'+ids.map(id=>`#${id} ${'a'.repeat(64)} local`).join('\n'),{sessions,tasks:{}});
    const before=structuredClone({record,rows});
    assert.match(await preview(5,4,3,2,1),/If all checks pass · up to 5 tasks: #1 → #2 → #4 → #5 → #3/);
    assert.match(await preview(1,3,4,5),/up to 2 tasks: #1 → #3\nStill blocked: #4, #5/);
    assert.match(await preview(5,4),/No dispatchable tasks\nStill blocked: #4, #5/);
    assert.deepEqual({record,rows},before);
    rows[0].fresh=false;
    assert.match(await preview(1,2),/No dispatchable tasks\nStill blocked: #2/);
    assert.doesNotMatch(await preview(1),/Still blocked/);
});

test('explicit document chain stops on uncertain sends, connection drift or new drafts',async()=>{
    const hash='a'.repeat(64);
    for(const mode of ['ok','unknown','draft','switch','invalid']){
        const rows=[],sent=[],record={id:'chain',revision:1,workspaceId:'default',draft:'command'};
        let connection=1;
        const sessions={Agent,save:async(_,options)=>{
            rows.push(...structuredClone(options.goalRows));
            const event=options.goalRows[0].review;
            if(event?.kind==='attempt')rows[event.id-1].fresh=false;
            if(options.acceptTask)rows[options.acceptTask.id-1].accepted=options.acceptTask;
        },store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
        const tasks={documentGuard:()=>{const initial=connection;return ()=>{if(connection!==initial)throw new Error('switch');};},
            send:async(_,prompt)=>{sent.push(prompt.match(/task #(\d+)/)[1]);record.draft=mode==='draft'?'keep':'';return mode!=='unknown';}};
        const fileScope=(_,fn)=>fn(async path=>{if(mode==='switch')connection++;return path==='bad'?null:hash;});
        const command=arg=>goalCommand(record,arg,{sessions,tasks,fileScope});
        await command('--paused - [ ] base\n- [ ] P0 after:#1 next\n- [ ] P1 other\n- [ ] after:#3 waiting\n'+'a'.repeat(9000));
        const run=()=>command(`send-doc --run v1 --current --accept-files\n#2 ${hash} b\n#1 ${hash} a\n#3 ${hash} bad\n#4 ${hash} ${mode==='invalid'?'../escape':'d'}`);
        if(mode==='ok'){
            assert.match(await run(),/#4 waiting for #3/);assert.deepEqual(sent,['3','1','2']);
            assert.equal(rows[1].accepted.version,7);assert.equal(rows[2].accepted,undefined);
            await assert.rejects(run(),/version/);assert.equal(sent.length,3);
        }else{
            await assert.rejects(run());assert.deepEqual(sent,mode==='invalid'?[]:['3']);
            assert.equal(rows[0].accepted,undefined);if(mode==='draft')assert.equal(record.draft,'keep');
            if(mode==='unknown'){
                await assert.rejects(command(`send-doc --resume v2 --current --accept-files\n#${rows.length} ${hash} a`),/task head/);
                delete rows[1].fresh; // legacy index
                const resume=()=>command(`send-doc --resume v2 --current --accept-files\n#1 ${hash} a\n#2 ${hash} b\n#3 ${hash} bad`);
                await assert.rejects(resume(),/Review attempts/);
                assert.deepEqual(sent,['3','1']);
            }
        }
    }
});

test('chain preflights every linked context before dispatch, including blocked tasks',async()=>{
    const record={id:'refs',revision:4,workspaceId:'default'},rows=[],sent=[],hash='b'.repeat(64);
    const sessions={Agent,save:async(_,options)=>{
        rows.push(...structuredClone(options.goalRows));
        if(options.acceptTask)rows[options.acceptTask.id-1].accepted=options.acceptTask;
    },store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    const tasks={documentGuard:()=>()=>{},send:async(_,text)=>{sent.push(text);return true;}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks,fileScope:(_,fn)=>fn(async()=>hash)});
    await command('--paused - [ ] base\n- [ ] after:#1 next\n@constraint #1 first-rule\n@accept #2 second-check\n@evidence #2 secret\n@constraint #2 second-rule\n'+'a'.repeat(9000));
    const run=refs=>command(`send-doc --run v1 --current --accept-files\n#1 --context #3 ${hash} a\n#2 --context ${refs} ${hash} b`);
    await assert.rejects(command(`check-doc --run v1\n#1 --context #3 ${hash} a`),/explicit model/);
    for(const bad of ['#3','#5','#4,#4','#99','#4,#6,#6,#6,#6,#6,#6,#6,#6'])await assert.rejects(run(bad));
    assert.deepEqual(sent,[]);assert.equal(record.goal.webDocument.version,1);
    assert.match(await run('#4,#6'),/#2 accepted v5/);
    assert.equal(sent.length,2);assert.match(sent[0],/first-rule/);assert.doesNotMatch(sent[0],/second/);
    assert.match(sent[1],/second-check[\s\S]*second-rule/);assert.doesNotMatch(sent[1],/first-rule|secret/);
    assert.match(rows.at(-2).review.body,/context #4,#6/);
});

test('attempt review scans backwards, pins pages and never infers submission from local checks',async()=>{
    const record={id:'recover',revision:4,workspaceId:'default'},rows=[],hash='b'.repeat(64),reads=[];
    const sessions={Agent,save:async(_,options)=>rows.push(...structuredClone(options.goalRows)),
        store:{goalRows:async(_,a,b)=>{reads.push([a,b]);return structuredClone(rows.slice(a,b));}}};
    let completed=false,sends=0;
    const tasks={documentGuard:()=>()=>{},send:async()=>{sends++;return completed;}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks,fileScope:(_,fn)=>fn(async()=>null)});
    await command('--paused - [ ] base\n'+'note\n'.repeat(9)+'a'.repeat(9000));
    await command('send-doc v1 #1 --current');await command(`check-doc #1 ${hash} a`);
    completed=true;await command(`send-doc v3 #1 --current --accept-files\n${hash} a`);
    await command('append-doc '+'note\n'.repeat(9));
    const before=structuredClone(record);reads.length=0;
    const first=await command('review --attempts');assert.match(first,/No attempts/);
    const next=first.split('Next: /goal ')[1];const second=await command(next);
    assert.match(second,/#1 attempt v4 · task returned · not accepted[\s\S]*#1 attempt v2 · submission unknown/);
    assert.ok(reads.every(([a,b])=>b-a<=10));assert.deepEqual(record,before);assert.equal(sends,2);
    await assert.rejects(command('review --attempts v6 --before 999'),/cursor/);
    const last=rows.pop();await assert.rejects(command('review --attempts'),/missing/);rows.push(last);
    await command('append-doc change');await assert.rejects(command(next),/version/);
});

test('standalone document returns require a durable receipt and never accept or replay',async()=>{
    const record={id:'return',workspaceId:'default',revision:4},rows=[];
    let fail=true,sends=0;
    const sessions={Agent,save:async(_,options)=>{
        if(fail&&options.goalRows[0].review?.kind==='returned')throw new Error('receipt failed');
        rows.push(...structuredClone(options.goalRows));
    },store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    const tasks={documentGuard:()=>()=>{},send:async()=>{sends++;return true;}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    await command('--paused - [ ] base\n- [ ] after:#1 next\n'+'a'.repeat(9000));
    await assert.rejects(command('send-doc v1 #1 --current'),/receipt failed/);
    assert.equal(record.goal.webDocument.version,2);assert.equal(sends,1);
    assert.match(await command('review --attempts'),/v2 · submission unknown/);
    fail=false;await command('send-doc v2 #1 --current');
    assert.match(await command('review --attempts'),/v3 · task returned · no verification/);
    assert.match(await command('review --after 9'),/#1 task returned: attempt v3/);
    assert.match(await command('tasks'),/waits for #1/);assert.equal(record.goal.webDocument.version,4);
    rows.at(-1).review.attempt=2;assert.doesNotMatch(await command('review --attempts'),/task returned/);
    assert.equal(sends,2);
});

test('document backup pins the read, bounds each volume and excludes session state',async()=>{
    const rows=Array.from({length:101},(_,index)=>({index,version:index===100?2:1,text:`段 ${index}\n`,extra:'SECRET'}));
    Object.assign(rows[0],{task:{id:1,priority:2},fresh:false});
    rows[100].review={kind:'attempt',id:1};
    const record={id:'a',revision:4,draft:'SECRET',goal:{webDocument:{count:101,version:2,taskCount:1}}};
    const files=[],reads=[];
    const sessions={store:{goalRows:async(id,a,b,r)=>{reads.push([a,b,r]);return rows.slice(a,b);}}};
    const cmd=(arg='backup-doc v2 --plaintext')=>goalCommand(record,arg,{sessions,tasks:{},download:(blob,name)=>files.push({blob,name})});
    assert.match(await cmd(),/backup-doc v2 --plaintext --after 100/);
    assert.equal(reads.length,10);assert.deepEqual(reads.at(-1),[90,100,4]);
    assert.match(await cmd('backup-doc v2 --plaintext --after 100'),/last volume/);
    for(const {blob,name} of files){
        const raw=await blob.text();assert.doesNotMatch(raw,/SECRET|fresh/);
        const {payload,sha256}=JSON.parse(raw);
        const {createHash}=await import('node:crypto');
        assert.equal(createHash('sha256').update(JSON.stringify(payload)).digest('hex'),sha256);
        assert.equal(name,`goal-v2-${payload.start+1}-${payload.end}.json`);
        assert.equal(payload.rows[0].text,rows[payload.start].text);
    }
    assert.equal(JSON.parse(await files[1].blob.text()).payload.rows[0].review.kind,'attempt');
    for(const arg of ['backup-doc v2','backup-doc v1 --plaintext','backup-doc v2 --plaintext --after 101'])await assert.rejects(cmd(arg));
    rows[99].index=0;await assert.rejects(cmd(),/damaged/);rows[99].index=99;
    sessions.store.goalRows=async()=>[];await assert.rejects(cmd(),/damaged/);
    sessions.store.goalRows=async(_,a,b)=>{record.revision++;return rows.slice(a,b);};
    await assert.rejects(cmd(),/changed/);assert.equal(files.length,2);
    delete record.goal;await assert.rejects(cmd(),/native console/);
});

test('recreated documents cannot mix backup volumes or continue a stale plaintext export',async()=>{
    const record={id:'same',workspaceId:'default',revision:4},rows=[],files=[],reads=[];
    const sessions={Agent,save:async(_,opts)=>opts?.goalRows?rows.push(...opts.goalRows):rows.splice(0),
        store:{goalRows:async(_,a,b)=>{reads.push(a);return rows.slice(a,b);}}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{},download:(b,n)=>files.push(new File([b],n)),pickVolumes:async()=>files});
    const create=async char=>{
        await command('--paused '+(char.repeat(90)+'\n').repeat(100));
        await command('append-doc identical tail');
    };
    await create('A');
    const first='backup-doc v2 --plaintext',next=(await command(first)).split('next: /goal ')[1];
    await command('clear');await create('B');
    await command(first+' --after 100');
    await assert.rejects(command('verify-backup'),/Invalid or incomplete/);
    const staged=[],discarded=[],target={id:'restore',workspaceId:'default',revision:1,status:'idle'};
    await assert.rejects(goalCommand(target,'restore-doc --readonly',{tasks:{},isCurrent:()=>true,pickVolumes:async()=>files,
        sessions:{save:()=>assert.fail('mixed archive published'),store:{
            withGoalImport:(_,rev,run)=>run('temporary'),stageGoal:(_,key,rev,page)=>staged.push(page.length),
            discardGoal:(_,key)=>discarded.push(key)}}}),/Invalid or incomplete/);
    assert.deepEqual(staged,[100]);assert.deepEqual(discarded,['temporary']);assert.equal(target.goal,undefined);
    assert.match(next,/--after 100 --source [a-f0-9]{64}$/);
    reads.length=0;
    for(const stale of [next,next+'x',next.replace('100','0')])await assert.rejects(command(stale),/source|boundary/);
    assert.equal(files.length,2);assert.deepEqual(reads,[]);
    files.length=0;
    const fresh=(await command(first)).split('next: /goal ')[1];
    assert.match(await command(fresh),/last volume/);
    assert.match(await command('verify-backup'),/Verified 2 volumes/);
    assert.ok(!(await files[0].text()).includes(record.goal.webDocument.instance));
});

test('verify-backup streams unordered volumes without restoring permissions or mutating a goal',async()=>{
    const record={id:'verify',revision:4,goal:{webDocument:{version:2,count:101}}};
    const raw=[],reads=[];
    const sessions={store:{goalRows:async(_,a,b)=>Array.from({length:b-a},(_,i)=>({index:a+i,version:a+i<100?1:2,text:'内容'}))}};
    for(const suffix of ['', ' --after 100'])await goalCommand(record,'backup-doc v2 --plaintext'+suffix,{tasks:{},sessions,download:(blob,name)=>raw.push(new File([blob],name))});
    const [first,last]=raw;
    const check=(files,arg='verify-backup')=>goalCommand(record,arg,{tasks:{},sessions,pickVolumes:async()=>files});
    const before=structuredClone(record);
    for(const f of raw)f.arrayBuffer=async()=>{reads.push(f.name);return Blob.prototype.arrayBuffer.call(f);};
    assert.match(await check([last,first]),/Verified 2 volumes · v2 · 101 segments/);
    assert.deepEqual(reads,[first.name,last.name]);assert.deepEqual(record,before);
    const rewrite=async(patch)=>{
        const {payload}=JSON.parse(await last.text());patch(payload);
        const sha256=Buffer.from(await crypto.subtle.digest('SHA-256',new TextEncoder().encode(JSON.stringify(payload)))).toString('hex');
        return new File([JSON.stringify({payload,sha256})],last.name);
    };
    for(const patch of [p=>p.source='b'.repeat(64),p=>p.count++,p=>p.start--,p=>p.rows[0].index--,p=>p.rows[0].version--,p=>p.rows[0].text=null,p=>p.rows=[],p=>p.format='other'])
        await assert.rejects(check([first,await rewrite(patch)]));
    assert.match(await check([]),/cancelled/);
    for(const files of [[new File([new Uint8Array([255])],first.name)],[first],[last],[first,first],[{name:'bad'}],[{name:first.name,size:99999999}],
        [new File(['{'],first.name)],[new File([(await first.text()).replace('内容','changed')],first.name)]])await assert.rejects(check(files));
    await assert.rejects(check(raw,'verify-backup now'));assert.deepEqual(record,before);
});

test('restore-doc publishes only complete read-only text, never imported permissions',async()=>{
    const record={id:'copy',workspaceId:'default',revision:7,status:'idle'},files=[],pages=[],tasks={};
    const source={id:'source',goal:{webDocument:{version:2,count:101}}};
    const store={goalRows:async(_,a,b)=>Array.from({length:b-a},(_,i)=>({index:a+i,version:a+i<100?1:2,text:`line ${i}`,task:{id:1},accepted:{id:1},review:{kind:'attempt'}}))};
    for(const suffix of ['', ' --after 100'])await goalCommand(source,'backup-doc v2 --plaintext'+suffix,{tasks,sessions:{store},download:(b,n)=>files.push(new File([b],n))});
    let saves=0,discard=0,fail=false,active=true,leases=0,held=false;
    store.withGoalImport=async(id,revision,fn)=>{
        assert.equal(id,'copy');assert.equal(revision,7);assert.equal(held,false);leases++;held=true;
        try{return await fn('managed:key');}finally{held=false;}
    };
    store.stageGoal=async(id,key,revision,rows)=>{assert.equal(held,true);assert.equal(key,'managed:key');assert.equal(id,'copy');assert.equal(revision,7);assert.equal(record.goal,undefined);pages.push(...rows);};
    store.discardGoal=async()=>{assert.equal(held,true);discard++;pages.length=0;};
    const sessions={store,save:async(r,opt)=>{saves++;if(fail)throw Error('quota');if(r.goal)assert.equal(opt.archive,r.goal.webDocument.archive);}};
    const run=(arg='restore-doc --readonly',pickVolumes=async()=>files)=>goalCommand(record,arg,{sessions,tasks,pickVolumes,isCurrent:()=>active});
    await assert.rejects(run('restore-doc'));tasks.runningId='busy';await assert.rejects(run());delete tasks.runningId;
    assert.match(await run(undefined,async()=>[]),/cancelled/);assert.equal(leases,0);
    assert.match(await run('restore-doc --cleanup'),/staging cleared/);assert.equal(leases,1);assert.equal(saves,0);
    await assert.rejects(run(undefined,async()=>[files[0]]));assert.equal(pages.length,0);assert.equal(saves,0);
    await assert.rejects(run(undefined,async()=>{active=false;return files;}));active=true;
    const stage=store.stageGoal;
    store.stageGoal=async(...args)=>{await stage(...args);if(pages.length===101)record.revision++;};
    await assert.rejects(run(),/changed during import/);assert.equal(pages.length,0);assert.equal(saves,0);
    record.revision=7;store.stageGoal=stage;
    await assert.rejects(goalCommand(record,'restore-doc --readonly',{tasks,sessions,blocked:true}),/Wait/);
    fail=true;await assert.rejects(run(),/quota/);assert.equal(record.goal,undefined);assert.equal(pages.length,0);assert.ok(discard>=2);
    fail=false;assert.match(await run(),/Read-only archive · v2 · 101 segments/);
    assert.equal(held,false);assert.equal(record.goal.webDocument.archive,'managed:key');
    assert.equal(pages.length,101);assert.deepEqual(pages[0],{index:0,version:1,text:'line 0'});
    assert.match(await run('progress'),/Read-only archive/);
    for(const cmd of ['restore-doc --readonly','resume','send-doc v2 #1 --current','append-doc test','tasks'])await assert.rejects(run(cmd));
    assert.equal(saves,2);await run('clear');assert.equal(record.goal,null);
});

test('fork-doc copies only a confirmed standalone task into one new paused session',async()=>{
    const {SessionController}=await import('../sessions.js');
    const source={id:'old',workspaceId:'default',revision:7,status:'idle',connectionId:'private',mode:'allow-all',goal:{webDocument:{archive:'a',version:2,count:3}}};
    const original=structuredClone(source),commits=[],opened=[];
    const rows=['first\n','- [ ] P1 task\n','@constraint #2 sample'].map((text,index)=>({index,text,version:2,accepted:true,fresh:true}));
    let fail=false;
    const sessions=new SessionController({}, {goalRows:async(id,a,b,rev,key)=>{assert.deepEqual([id,rev,key],['old',7,'a']);return rows.slice(a,b);},
        commitSession:async(r,rev,opts)=>{if(fail)throw Error('quota');commits.push([r,rev,opts.goalRows]);return 1;}},{},{effect(){}});
    const run=(cmd='fork-doc v2 #2',extra={})=>goalCommand(source,cmd,{sessions,tasks:{},isCurrent:()=>true,confirmFork:()=>true,openFork:id=>opened.push(id),...extra});
    for(const cmd of ['fork-doc','fork-doc v1 #2','fork-doc v2 #4','fork-doc v2 #3'])await assert.rejects(run(cmd));
    for(const text of ['- [x] done','- [ ] after:#1 dep','- [ ] P2 after:#1 dep','- [ ] a\nb','- [ ] hide\u202e','- [ ] split']){
        rows[1].text=text;await assert.rejects(run());
    }
    rows[1].text='- [ ] P1 task\n';rows[0].text='split';await assert.rejects(run());rows[0].text='first\n';
    await assert.rejects(run(undefined,{blocked:true}));
    assert.match(await run(undefined,{confirmFork:()=>false}),/cancelled/);
    await assert.rejects(run(undefined,{confirmFork:()=>{source.revision++;return true;}}));source.revision--;
    fail=true;await assert.rejects(run(),/quota/);assert.equal(sessions.records.size,0);fail=false;
    assert.match(await run(),/paused/);assert.deepEqual(source,original);assert.equal(commits.length,1);
    const [[r,rev,parts]]=commits;assert.equal(rev,0);assert.deepEqual(opened,[r.id]);assert.notEqual(r.id,source.id);
    assert.equal(r.connectionId,'');assert.equal(r.mode,'ask');assert.deepEqual(r.history,[]);assert.equal(r.goal.webDocument.taskCount,1);
    assert.deepEqual(parts,[{index:0,version:1,text:'- [ ] P1 task\n',task:{id:1,priority:1}}]);
    const skipped=await goalCommand(r,`send-doc --resume v1 --current --accept-files\n#1 ${'0'.repeat(64)} local`,{
        sessions:{store:{goalRows:async()=>parts}},tasks:{documentGuard:()=>()=>{}}});
    assert.match(skipped,/prior attempt or legacy task/);
    await assert.rejects(goalCommand({goal:null},'fork-doc v2 #1',{tasks:{},sessions}));
});

test('fork-doc rebuilds selected dependencies without inheriting archived state or partially saving',async()=>{
    const record={id:'a',workspaceId:'default',revision:3,status:'idle',goal:{webDocument:{archive:'copy',version:3,count:5}}};
    const rows=['intro','- [ ] A','private','* [ ] P0 after:#2 B','- [ ] after:#4,#2 C'].map((s,index)=>({index,text:s+'\n',version:1,accepted:true,fresh:true,task:{id:99}}));
    const saved=[],prompts=[];
    const sessions={store:{goalRows:async(_,a,b)=>rows.slice(a,b)},create:async(...args)=>{saved.push(args[3]);return {id:'new'};}};
    const run=(ids='#5 #2 #4',confirmFork=()=>true)=>goalCommand(record,'fork-doc v3 '+ids,{sessions,tasks:{},isCurrent:()=>true,confirmFork,openFork:()=>{}});
    for(const ids of ['#4','#2 #5','#2 #2','#2 #4 #6','#1 #2 #3 #4 #5 #6 #7 #8 #9'])await assert.rejects(run(ids));
    const last=rows[4].text;
    for(const ref of ['#4,#4','#5','#x','#3']){rows[4].text=`- [ ] after:${ref} invalid\n`;await assert.rejects(run());}
    rows[4].text=last;
    assert.match(await run(undefined,s=>prompts.push(s)<2),/cancelled/);assert.equal(saved.length,0);
    assert.match(await run(undefined,s=>!!prompts.push(s)),/paused/);assert.equal(saved.length,1);
    assert.match(prompts.at(-1),/after:#2,#1 C/);assert.doesNotMatch(prompts.join(''),/private/);
    assert.deepEqual(saved[0].goalRows,[{index:0,version:1,text:'- [ ] A\n',task:{id:1,priority:2}},
        {index:1,version:1,text:'* [ ] P0 after:#1 B\n',task:{id:2,priority:0,after:[1]}},
        {index:2,version:1,text:'- [ ] after:#2,#1 C\n',task:{id:3,priority:2,after:[2,1]}}]);
    assert.equal(saved[0].goal.webDocument.taskCount,3);
});

test('fork-doc copies only explicit criteria, not evidence, acceptance or execution permissions',async()=>{
    const record={id:'a',workspaceId:'default',revision:3,status:'idle',goal:{webDocument:{archive:'copy',version:2,count:7}}};
    const rows=['intro','- [ ] A','@constraint #2 local #2','@evidence #2 secret','- [ ] after:#2 B','@accept #5 tests','@accept #1 wrong'].map((s,index)=>({index,text:s+'\n',version:1,accepted:true,fresh:true,review:{kind:'file'}}));
    const saved=[],prompts=[];
    const sessions={store:{goalRows:async(_,a,b)=>rows.slice(a,b)},create:async(...args)=>{saved.push(args[3]);return {id:'new'};}};
    const run=(refs='#6,#3',confirmFork=()=>true)=>goalCommand(record,'fork-doc v2 #5 #2 --context '+refs,{sessions,tasks:{},isCurrent:()=>true,confirmFork,openFork:()=>{}});
    for(const refs of ['#4','#7','#8','#2','#3,#3','#1','#3,#4','#3,#'])await assert.rejects(run(refs));
    for(const text of ['@accept #5 bad\u202e\n','@constraint #5 partial','@accept #5 '+'x'.repeat(513)+'\n','@accept #3 other note\n','@accept #7 forward\n']){
        rows[5].text=text;await assert.rejects(run());
    }
    rows[5].text='@accept #5 tests\n';rows[4].text='- [ ] after:#3 B\n';await assert.rejects(run());rows[4].text='- [ ] after:#2 B\n';
    assert.match(await run(undefined,s=>!s.includes('tests')),/cancelled/);assert.equal(saved.length,0);
    assert.match(await run(undefined,s=>!!prompts.push(s)),/paused/);assert.equal(saved.length,1);
    assert.equal(prompts.length,4);assert.doesNotMatch(prompts.join(''),/secret|wrong/);
    const {goalRows,goal}=saved[0];assert.equal(goal.webDocument.taskCount,2);assert.equal(goal.webDocument.count,4);
    assert.deepEqual(goalRows[1],{index:1,version:1,text:'@constraint #1 local #2\n',review:{kind:'constraint',id:1,body:'local #2'}});
    assert.deepEqual(goalRows[2].task,{id:3,priority:2,after:[1]});
    assert.deepEqual(goalRows[3],{index:3,version:1,text:'@accept #3 tests\n',review:{kind:'accept',id:3,body:'tests'}});
    const sent=[],target={...record,id:'new',goal};
    const opts={sessions:{store:{goalRows:async(_,a,b)=>goalRows.slice(a,b)},save:async(_,options)=>goalRows.push(...options.goalRows)},
        tasks:{documentGuard:()=>()=>{},send:async(_,text)=>{sent.push(text);return true;}}};
    await assert.rejects(goalCommand(target,'send-doc v1 #1 --context #4 --current',opts),/linked/);
    await assert.rejects(goalCommand(target,'send-doc v1 #3 --context #4 --current',opts),/Waiting for #1/);
    assert.equal(sent.length,0);assert.equal(goalRows.length,4);
    await goalCommand(target,'send-doc v1 #1 --context #2 --current',opts);
    assert.equal(sent.length,1);assert.match(sent[0],/Entry #2 \(constraint\): local #2/);
    assert.doesNotMatch(sent[0],/tests|secret|wrong/);assert.equal(goalRows[5].review.kind,'returned');
});

test('invalid acceptance is isolated from other tasks and cannot look accepted or fresh',async()=>{
    const record={id:'bad-head',workspaceId:'default',revision:4},rows=[],hash='a'.repeat(64);
    const sessions={Agent,save:async(_,opts)=>rows.push(...opts.goalRows),store:{goalRows:async(_,a,b)=>structuredClone(rows.slice(a,b))}};
    const command=arg=>goalCommand(record,arg,{sessions,tasks:{},fileScope:()=>assert.fail('read')});
    await command('--paused - [ ] P0 base\n- [ ] P0 after:#1 next\n- [ ] P0 other\n'+'a'.repeat(9000));
    await command('append-doc note');
    for(const accepted of [false,null,0,'',{id:1,version:3},{id:2,version:2}]){
        rows[0].accepted=accepted;
        const before=structuredClone({record,rows});
        assert.match(await command('tasks'),/#1 P0 invalid acceptance[\s\S]*#2 P0 todo · waits for #1/);
        for(const view of ['tasks --ready','tasks --resumable']){
            const page=await command(view);assert.match(page,/#3 P0 ready/);assert.doesNotMatch(page,/#[12] P0 ready/);
        }
        const preview=await command(`review --resume v2\n#1 ${hash} a\n#2 ${hash} b\n#3 ${hash} c`);
        assert.match(preview,/#1 skipped · invalid acceptance[\s\S]*#3 P0 ready now[\s\S]*#2 waiting for #1/);
        await assert.rejects(command(`check-doc --resume v2\n#1 ${hash} a`),/Invalid acceptance/);
        await assert.rejects(command(`check-doc --accept v2 #1 ${hash} a`),/Invalid acceptance/);
        assert.deepEqual({record,rows},before);
    }
});

test('acceptance evidence binds all file outcomes to one contiguous committed version',async()=>{
    const {acceptanceEvidence,acceptedParent,invalidProof}=await import('../state/records.js');
    const hash='a'.repeat(64);
    const group=n=>Array.from({length:n},(_,i)=>{
        const body=`sample${i} · expected ${hash} · observed ${hash} · 2026-01-01T00:00:00.000Z`+
            (n>1?` · Group v4: ${n}/${n} matched`:'')+(i?'':' · #2 accepted v4');
        return {index:10+i,version:4,text:`#2 SHA-256 match: ${body}`,review:{kind:'file',id:2,result:'match',body}};
    });
    const valid=rows=>acceptanceEvidence(rows,2,4,10);
    for(const n of [0,1,2,8,9])assert.equal(valid(group(n)),n>0&&n<=8);
    for(const change of [r=>r.index++,r=>r.version++,r=>r.review.id++,r=>r.review.kind='attempt',r=>r.review.result='missing',r=>r.text='',r=>r.review.body=null]){
        const rows=group(2);change(rows[1]);assert.equal(valid(rows),false);
    }
    for(const part of ['observed a','accepted v4','Group v4']){
        const rows=group(2),r=rows[0];r.text=r.text.replace(part,'bad');r.review.body=r.review.body.replace(part,'bad');
        assert.equal(valid(rows),false);
    }
    assert.equal(valid(group(2).slice(0,1)),false);
    const row={index:1,version:1,task:{id:2},accepted:{id:2,version:4}};
    assert.ok(acceptedParent(row,2,4));row[invalidProof]=true;assert.equal(acceptedParent(row,2,4),false);
});
