import {test,expect} from './fixtures.mjs';

const listCall=id=>({tool_calls:[{id,type:'function',function:{name:'list',arguments:'{}'}}]});

async function mockGoal(page,{gate,replies=[],resources}={}){
    const calls=[];
    await page.route('**/mock/v1/chat/completions',async route=>{
        calls.push(route.request().postDataJSON());
        if(gate)await gate;
        const reply=replies[calls.length-1]??{content:'Goal response.'};
        return route.fulfill({json:{choices:[{finish_reason:reply.tool_calls?'tool_calls':'stop',message:{role:'assistant',...reply}}]}});
    });
    const ready=async()=>expect(page.locator('#status')).toHaveText('Ready');
    const submit=async text=>{
        await page.locator('#input').fill(text);
        await page.locator('#btn-send').click();
    };
    await page.goto('/');await ready();
    await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill(new URL('/mock/v1',page.url()).href);
    await page.locator('#model').fill('fixture');await page.locator('#stream').uncheck();
    if(resources){
        await page.getByText('Harness controls',{exact:true}).click();
        await page.locator('#harness-controls').fill(JSON.stringify({resources}));
    }
    await page.locator('#remember-config').check();
    await page.locator('#save-config').click();await page.locator('#close-settings').click();
    return {calls,ready,submit};
}

const asyncQuestion=kind=>({id:'ask',type:'function',function:{name:'ask_user_async',
    arguments:JSON.stringify({question:'Where?',kind,options:['Local','Remote']})}});

test('optional answers never block completion or leak into later turns',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page,{replies:[
        {tool_calls:[asyncQuestion('optional')]},{content:'No preferences needed.'},
    ]});
    await submit('Choose an output folder.');
    await expect(page.locator('#output')).toContainText('No preferences needed.');
    await ready();await expect(page.locator('#async-panel')).toBeHidden();
    expect(calls).toHaveLength(2);
    await expect(page.locator('#output')).toContainText('Unanswered questions closed');
});

test('decision pauses changes, then skips all stale calls before re-planning',async({page})=>{
    const write={id:'unsafe',type:'function',function:{name:'write',arguments:JSON.stringify({path:'test.txt',content:'no'})}};
    const {calls,ready,submit}=await mockGoal(page,{replies:[
        {tool_calls:[asyncQuestion(),...listCall('independent').tool_calls,write,...listCall('stale').tool_calls]},
        {content:'Using the answer.'},
    ]});
    await submit('Choose an output folder.');
    await expect(page.locator('#async-title')).toContainText('Waiting for your answer');
    await expect(page.locator('#approval-panel')).toBeHidden();
    expect(calls).toHaveLength(1);
    await page.locator('#async-cards').getByRole('button',{name:/Local/}).click();
    await expect(page.locator('#output')).toContainText('Using the answer.');
    await ready();expect(calls).toHaveLength(2);
    const results=calls[1].messages.filter(row=>row.role==='tool');
    expect(results[1].content).not.toContain('SKIPPED');
    expect(results.slice(2).map(row=>row.content)).toEqual([expect.stringMatching(/^SKIPPED:/),expect.stringMatching(/^SKIPPED:/)]);
    expect(JSON.parse(calls[1].messages.at(-1).content).choice).toBe(1);
});

test('blocking waits locally through a supplement and reload exposes the unconfirmed inbox without replay',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page,{replies:[{tool_calls:[asyncQuestion('blocking')]}]});
    await submit('Inspect the files.');
    await expect(page.locator('#async-title')).toContainText('Waiting for your answer');
    await submit('/supplement only inspect README');
    await expect(page.locator('#output')).toContainText('Included in local context: 1');
    await expect(page.locator('#async-title')).toContainText('Waiting for your answer');
    expect(calls).toHaveLength(1);
    await page.reload();await ready();
    await expect(page.locator('#output')).toContainText('Review before resending. Not replayed.');
    await expect(page.locator('#output')).toContainText('only inspect README');
    await expect(page.locator('#async-panel')).toBeHidden();
    expect(calls).toHaveLength(1);
    const record=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        const row=(await store.load()).sessions.find(item=>item.eventInbox);store.close();return row;
    });
    const supplement=record.eventInbox.find(row=>row.kind==='user_supplement');
    expect(supplement).toMatchObject({status:'review',consumed:true,interrupts:false,session_id:record.id});
    expect(record.history.find(row=>row._steering_id===supplement.event_id).content).toBe('only inspect README');
    expect(record.liveInputs).toEqual({});
});

test('lost write acknowledgement is unknown, visible in /events and never replayed on reload',async({page})=>{
    const writes=['written.txt','pending.txt'].map(path=>({id:path,type:'function',
        function:{name:'write',arguments:JSON.stringify({path,content:'secret input'})}}));
    const {calls,ready,submit}=await mockGoal(page,{replies:[{tool_calls:writes}]});
    await page.evaluate(()=>{
        const create=FileSystemFileHandle.prototype.createWritable;
        FileSystemFileHandle.prototype.createWritable=async function(...args){
            const writer=await create.apply(this,args);
            if(this.name==='written.txt'){
                const close=writer.close.bind(writer);
                writer.close=async()=>{await close();throw Error('lost acknowledgement');};
            }
            return writer;
        };
    });
    await submit('Write notes.');
    await expect(page.locator('#approval-description')).toContainText('written.txt');
    await submit('/events');
    await expect(page.locator('#output')).toContainText('approval_requested');
    await expect(page.locator('#output')).not.toContainText('tool_started');
    await page.locator('#approve').click();
    await ready();
    await expect(page.locator('#output')).toContainText('Tool outcome unknown');
    await expect(page.locator('#approval-panel')).toBeHidden();
    await page.reload();await ready();
    await submit('/events');
    const output=page.locator('#output');
    await expect(output).toContainText('tool_unknown');
    await expect(output).toContainText('tool_skipped');
    const report=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        const row=(await store.load()).sessions.find(item=>item.eventInbox);store.close();
        const fs=await import('/platform.js'),root=await fs.opfsOpenWorkspace(row.workspaceId);
        return {kinds:row.eventInbox.map(event=>event.kind),pause:row.queuePaused,approval:row.recoveryApproval,
            saved:new TextDecoder().decode(await fs.opfsRead(root,'written.txt',1024)),
            pending:await fs.opfsMetadata(root,'pending.txt')};
    });
    expect(report.saved).toBe('secret input');
    expect(report.pending).toBeNull();
    expect(report.kinds.filter(kind=>kind.startsWith('tool_'))).toEqual(['tool_started','tool_unknown','tool_skipped']);
    expect(report.pause&&report.approval).toBe(true);
    expect(calls).toHaveLength(1);
});

test('web goal survives reload without dispatch and rejects unverified manual completion',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    await submit('/goal Inspect the sample');
    await expect(page.locator('#output')).toContainText('Goal response.');
    await expect(page.locator('#btn-cancel')).toBeHidden();
    expect(calls[0].messages.at(-1).content).toContain('Session goal: Inspect the sample');
    await page.reload();await ready();
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('Goal (open): Inspect the sample');
    await submit('/goal done');
    await expect(page.locator('#global-error')).toContainText('finish automatically');
    expect(calls).toHaveLength(1);
});

test('web promotes a persisted task without forwarding the conversion request or reusing an old goal',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    const send=async(text,count)=>{
        await submit(text);
        await expect.poll(()=>calls.length).toBe(count);
        await expect(page.locator('#btn-cancel')).toBeHidden();
        return calls.at(-1).messages.at(-1).content;
    };
    expect(await send('Inspect the sample',1)).toBe('Inspect the sample');
    await page.reload();await ready();
    expect(await send('帮我转成/goal处理',2)).toContain('Session goal: Inspect the sample');
    expect(JSON.stringify(calls)).not.toContain('帮我转成/goal处理');
    await submit('/goal clear');
    await expect(page.locator('#output')).toContainText('Goal cleared');
    await submit('/goal current');
    await expect(page.locator('#global-error')).toContainText('/goal TEXT');
    expect(await send('帮我转成/goal处理：修复登录超时',3)).toContain('Session goal: 修复登录超时');
});

test('web promotes a running task in place and never queues a promotion',async({page})=>{
    let release;
    const gate=new Promise(resolve=>release=resolve);
    const {calls,ready,submit}=await mockGoal(page,{gate});
    const promote='帮我转成/goal处理',queued=page.locator('.pending-message');
    try{
        await submit('Ordinary task');
        await expect.poll(()=>calls.length).toBe(1);
        const other=promote+'：Another task';
        await submit(other);
        await expect(page.locator('#global-error')).toContainText('Finish the task');
        await expect(page.locator('#input')).toHaveValue(other);
        await expect(queued).toHaveCount(0);
        await submit('Follow up');
        await submit(promote);
        await expect(page.locator('#input')).toHaveValue(promote);
        await expect(queued).toHaveCount(1);
        await queued.getByRole('button',{name:'Edit',exact:true}).click();
        await queued.locator('textarea').fill(promote);
        await queued.getByRole('button',{name:'Save',exact:true}).click();
        await expect(page.locator('#global-error')).toContainText('Commands cannot be queued');
        await queued.getByRole('button',{name:'Cancel message',exact:true}).click();
        await expect(queued).toHaveCount(0);
        await submit(promote);
        await expect(page.locator('#output')).toContainText('Current task saved as an open goal');
        await expect(page.locator('#input')).toHaveValue('');
        await expect(page.locator('#status')).toHaveText('Processing...');
    }finally{release();}
    await ready();
    await page.reload();await ready();
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('Goal (open): Ordinary task');
    expect(calls).toHaveLength(1);
});

test('running promotion reaches the next safe model boundary once, without reusing earlier tool work',async({page})=>{
    const {promise:gate,resolve}=Promise.withResolvers();
    const {calls,ready,submit}=await mockGoal(page,{gate,replies:[listCall('first'),{content:'GOAL_PROGRESS: inspected'}]});
    try{
        await submit('Inspect sample');
        await expect.poll(()=>calls.length).toBe(1);
        await submit('好，帮我转化成 /goal 进行处理，直到完成。');
        await expect(page.locator('#output')).toContainText('Current task saved as an open goal');
    }finally{resolve();}
    await ready();
    expect(calls).toHaveLength(2);
    expect(calls[1].tools.map(t=>t.function.name)).toContain('update_goal');
    const users=calls[1].messages.filter(message=>message.role==='user');
    expect(users.map(row=>row.content)).toEqual(['Inspect sample',expect.stringContaining('Continuous goal turn 1')]);
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('missing committed update_goal');
    await submit('/goal edit New sample');
    await expect(page.locator('#output')).toContainText('Goal updated');
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('Goal (open): New sample');
    await page.reload();await ready();await submit('/goal progress');
    await expect(page.locator('#output')).toContainText('Reviewed turns: 1 · measured requests: 2');
    expect(calls).toHaveLength(2);
});

const report=(evidence,id,status='active')=>({tool_calls:[{id:'report-'+id,type:'function',function:{name:'update_goal',arguments:JSON.stringify({
    status,evidence,review:status==='complete'?['Verified by inspecting the sample']:[],
    tasks:[{id,task:'inspect',status:status==='complete'?'done':'in_progress',depends_on:[],note:evidence}]
})}}]});

async function goalReceipts(page){
    return page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        try{
            const record=(await store.load()).sessions.find(row=>row.goal);
            return record.history.filter(row=>row.role==='tool').map(row=>[row.tool_call_id,row._i_goal_receipt]);
        }finally{store.close();}
    });
}

test('goal receipts distinguish denied writes and failed validation without sending host metadata',async({page})=>{
    const tool=(id,name,args)=>({id,type:'function',function:{name,arguments:JSON.stringify(args)}});
    const {calls,ready,submit}=await mockGoal(page,{replies:[
        {tool_calls:[tool('no','write',{path:'denied.txt',content:'no'}),tool('invalid','update_goal',{})]},
        {content:'Nothing done.'},
    ]});
    await submit('/goal Inspect sample');
    await page.locator('#deny').click();
    await ready();
    expect(await goalReceipts(page)).toEqual([['no','blocked'],['invalid','failed']]);
    expect(JSON.stringify(calls)).not.toContain('_i_goal_receipt');
    await expect(page.locator('[data-file="denied.txt"]')).toHaveCount(0);
});

test('web goal completes from committed tools and persists checklist across reload',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page,{replies:[listCall('items'),report('listed',0,'complete'),{content:'Inspected.'}]});
    await submit('/goal Inspect sample');
    await expect.poll(()=>calls.length).toBe(3);await ready();
    expect(await goalReceipts(page)).toEqual([['items','done'],['report-0','staged']]);
    expect(JSON.stringify(calls)).not.toContain('_i_goal_receipt');
    expect(calls[0].tools.map(t=>t.function.name)).toEqual(expect.arrayContaining(['get_goal','update_goal']));
    await page.reload();await ready();await submit('/goal status');
    await expect(page.locator('#output')).toContainText('Goal (done): Inspect sample');
    await expect(page.locator('#output')).toContainText('Tasks: 1/1');
});

for(const paused of [false,true])test((paused?'paused ':'')+'continuous web goal restores the previous checklist on the next turn and checks the host',async({page})=>{
    const read={tool_calls:[{id:'sample',type:'function',function:{name:'read',arguments:JSON.stringify({files:[{path:'sample.txt'}]})}}]};
    const {calls,ready,submit}=await mockGoal(page,{replies:[listCall('files'),report('listed',0),{content:'Found file.'},
        {tool_calls:[{id:'snapshot',type:'function',function:{name:'get_goal',arguments:'{}'}}]},read,report('read sample',1,'complete'),{content:'Read.'}]});
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal '+(paused?'--paused ':'')+'verify {"checks":[{"kind":"file_exists","path":"sample.txt"}]}\nInspect sample');
    if(paused){
        await expect(page.locator('#output')).toContainText('Goal saved and paused');
        await page.reload();await ready();await submit('/goal status');
        await expect(page.locator('#output')).toContainText('Host verification: not yet passed');
        expect(calls).toHaveLength(0);await submit('/goal resume');
    }
    await expect.poll(()=>calls.length).toBe(7);await ready();
    expect(calls[3].messages.at(-1).content).toContain('Continuous goal turn 2');
    expect(calls[4].messages.at(-1).content).toContain('in_progress');
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('Goal (done): Inspect sample');
    await expect(page.locator('#output')).toContainText('Host verification: passed');
});

test('bounded web goals debit automatic turns and reject duplicate work',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page,{resources:{max_requests:7},replies:[
        listCall('a'),report('listed',0),{content:'Listed.'},listCall('b'),report('inspected again',1),{content:'Inspected.'},
    ]});
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal auto 3 Inspect sample');
    await expect.poll(()=>calls.length).toBe(6);
    await ready();
    expect(calls[3].messages.at(-1).content).toContain('Bounded goal turn 2/3');
    expect(calls[3].messages[0].content).toContain('at most 4 model requests');
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('repeated tool work');
    await page.reload();await ready();
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('Last progress: listed');
    await submit('/goal progress');
    await expect(page.locator('#output')).toContainText('Reviewed turns: 2 · measured requests: 6');
    expect(calls).toHaveLength(6);
});

test('web goal checkpoints progress at request exhaustion and reload never refills it',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page,{resources:{max_requests:3},replies:[
        listCall('a'),report('listed',0),{content:'Listed.'},
    ]});
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal auto 3 Inspect sample');
    await expect.poll(()=>calls.length).toBe(3);await ready();
    for(const reload of [false,true]){
        if(reload){await page.reload();await ready();}
        await submit('/goal status');
        await expect(page.locator('#output')).toContainText('Request limit reached.');
        await expect(page.locator('#output')).toContainText('Auto turn: 1/3');
        await expect(page.locator('#output')).toContainText('Progress: listed');
        expect(calls).toHaveLength(3);
    }
});

test('live Web goal amendment stops old work and waits for explicit resume',async({page})=>{
    const gate=Promise.withResolvers();
    const {calls,ready,submit}=await mockGoal(page,{gate:gate.promise,replies:[
        listCall('original'),{content:'Revised response.'},
    ]});
    const output=page.locator('#output');
    try{
        await submit('/goal Inspect sample');
        await expect.poll(()=>calls.length).toBe(1);
        await submit('/goal append live-marker');
        await expect(output).toContainText('Saved for the next run');
        await submit('/goal append live-marker-two');
        await submit('/goal history');
        await expect(output).toContainText('v2: live-marker-two');
        await expect(output).toContainText('Saved for the next run');
        expect(calls).toHaveLength(1);
    }finally{gate.resolve();}
    await ready();expect(calls).toHaveLength(1);
    expect(JSON.stringify(calls)).not.toContain('live-marker');
    await page.reload();await ready();await submit('/goal status');
    await expect(output).toContainText('Goal (open): Inspect sample');
    await expect(output).toContainText('Review /goal and prior tool results before /goal resume');
    await expect(output).not.toContainText('Goal (done)');
    await submit('/goal history');
    await expect(output).toContainText('v1: live-marker');
    await expect(output).toContainText('v2: live-marker-two');
    expect(calls).toHaveLength(1);
    await submit('/goal edit replacement');
    await expect(page.locator('#global-error')).toContainText('/goal append');
    await page.reload();await ready();await submit('/goal progress');
    await expect(output).toContainText('Reviewed turns: 1 · measured requests: 1');
    await submit('/goal history');
    await expect(output).toContainText('v2: live-marker-two');
    expect(calls).toHaveLength(1);
    await submit('/goal resume');await expect.poll(()=>calls.length).toBe(2);await ready();
    expect(calls[1].messages.at(-1).content).toContain('live-marker\n\n+ live-marker-two');
});

test('live Web goal amendment revokes approval and checkpoints skipped writes',async({page})=>{
    const writes=['first.txt','second.txt'].map(path=>({id:path,type:'function',
        function:{name:'write',arguments:JSON.stringify({path,content:'obsolete'})}}));
    const {calls,ready,submit}=await mockGoal(page,{replies:[{tool_calls:writes}]});
    await submit('/goal Write notes');
    await expect(page.locator('#approval-description')).toContainText('first.txt');
    await submit('/goal append Use read-only inspection.');
    await expect(page.locator('#approval-panel')).toBeHidden();
    await ready();expect(calls).toHaveLength(1);
    await page.reload();await ready();
    const record=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        const row=(await store.load()).sessions.find(item=>item.goal);store.close();return row;
    });
    expect(record.goal.done).toBe(false);
    expect(record.goal.objective).toContain('Use read-only inspection.');
    expect(record.journal).toBeNull();
    expect(record.history.filter(row=>row.role==='tool').map(row=>row.content)).toEqual([
        expect.stringMatching(/^SKIPPED:/),expect.stringMatching(/^SKIPPED:/)]);
    const kinds=record.eventInbox.map(row=>row.kind);
    expect(kinds).toContain('approval_superseded');
    expect(kinds).not.toContain('approval_granted');
    expect(kinds.filter(kind=>kind==='tool_skipped')).toHaveLength(2);
    expect(kinds).not.toContain('tool_started');
    expect(record.eventInbox.find(row=>row.kind==='goal_amended').goal_revision).toBe(2);
    expect(calls).toHaveLength(1);
});

test('web promotes a discussion by reference and leaves model claims for user review',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page,{replies:[
        {content:'P0：修复错误重试。\nP1：增加回归测试。'},{content:'GOAL_VERIFIED: checks passed'},
    ]});
    await submit('还有哪些需要改进？');
    await expect.poll(()=>calls.length).toBe(1);await ready();
    await submit('/goal current');
    await expect.poll(()=>calls.length).toBe(2);await ready();
    const goal=calls[1].messages.at(-1).content;
    expect(goal).toContain('还有哪些需要改进？');
    expect(goal).not.toContain('错误重试');
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('missing committed update_goal');
    expect(calls).toHaveLength(2);
});

test('one-shot browser verification withholds proposals, repairs once, and audits actual request sections',async({page})=>{
    const calls=[],sizes=[];
    await page.route('**/verify-fixture/**',async route=>{
        sizes.push(route.request().postDataBuffer().length);
        const body=route.request().postDataJSON();calls.push(body);
        const text=content=>({choices:[{finish_reason:'stop',message:{role:'assistant',content}}]});
        if(calls.length===1)return route.fulfill({json:text('Unverified proposal')});
        if(calls.length===2)return route.fulfill({json:{choices:[{finish_reason:'tool_calls',message:{role:'assistant',tool_calls:[{
            id:'repair',type:'function',function:{name:'write',arguments:JSON.stringify({path:'result.json',content:'{"count":3}'})},
        }]}}]}});
        await route.fulfill({json:text('Verified final')});
    });
    await page.route('**/limit-fixture/**',async route=>route.fulfill({json:{choices:[{
        finish_reason:'tool_calls',message:{role:'assistant',tool_calls:[{
            id:'meter',type:'function',function:{name:'runtime_status',arguments:'{}'},
        }]},
    }]}}));
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const result=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js'),fs=await import('/platform.js');
        const id=crypto.randomUUID(),root=await fs.opfsOpenWorkspace(id),events=[];
        await fs.opfsWrite(root,'result.json',new TextEncoder().encode('{"count":"bad","contract":"SECRET_FILE_TEXT"}'));
        const agent=await BrowserAgent.create_workspace(id,event=>events.push(event),description=>description.startsWith('TOOL write\n'),()=>{},async()=>{});
        const configure=(route,max_steps)=>agent.configure(JSON.stringify({
            base_url:location.origin+route,model:'fixture',stream:false,max_steps,resources:{max_requests:4},
        }));
        const plan={repair_attempts:1,checks:[{kind:'file_exists',path:'result.json'},
            {kind:'json_schema',path:'result.json',schema:{type:'object',properties:{count:{type:'integer'}},
                required:['count'],additionalProperties:false}}]};
        try {
            configure('/verify-fixture',4);
            agent.set_request_audit(true);
            let invalid;
            try{await agent.run_verified('Invalid plan','[]',JSON.stringify({checks:[{kind:'file_exists',path:'/tmp/test'}]}));}
            catch(error){invalid=String(error);}
            await agent.run_verified('Make a result.','[]',JSON.stringify(plan));
            const verifiedEvents=[...events];
            await agent.run('Normal task after verification.');
            const followup=events.filter(event=>event.type==='request_audit').at(-1);
            configure('/limit-fixture',1);
            let limitError;
            try{await agent.run('Query the meter.');}catch(error){limitError=String(error);}
            const outcome=events.filter(event=>event.type==='task_outcome').at(-1);
            return {invalid,limitError,followup,verifiedEvents,outcome};
        }finally{await agent.close();agent.free();}
    });
    expect(result.invalid).toContain('not /tmp');
    expect(result.limitError).toContain('step limit exceeded');
    expect(result.outcome.blockers).toEqual({terminal:'step_limit',host:{step_limit:1},model:{}});
    expect(result.verifiedEvents.find(event=>event.type==='task_outcome').blockers)
        .toEqual({terminal:null,host:{verification_failed:1},model:{}});
    expect(result.verifiedEvents.filter(event=>event.type==='verification').map(event=>event.passed)).toEqual([false,true]);
    expect(result.verifiedEvents.filter(event=>event.type==='assistant').map(event=>event.text)).toEqual(['Verified final']);
    const audits=result.verifiedEvents.filter(event=>event.type==='request_audit');
    expect(audits).toHaveLength(3);
    expect(audits.map(row=>row.data.body_bytes)).toEqual(sizes.slice(0,3));
    expect(audits.map(row=>row.data.body_bytes_delta)).toEqual([null,sizes[1]-sizes[0],sizes[2]-sizes[1]]);
    expect(audits.every(row=>row.stage==='browser_http_body' && row.kind==='model')).toBe(true);
    expect(JSON.stringify(audits)).not.toContain('SECRET_FILE_TEXT');
    expect(audits[0].data.section_json_bytes.tool_schema).toBeGreaterThan(0);
    expect(audits[1].data).toMatchObject({system_unchanged:true,tool_schema_unchanged:true});
    expect(result.followup.data.system_unchanged).toBe(false);
    expect(calls[0].messages[0].content).toContain('at most 4 model requests');
    expect(calls[0].messages[0].content).toContain('completion criteria');
    expect(calls[1].messages.at(-1).content).toContain('property "count" must have type "integer"');
    expect(JSON.stringify(calls)).not.toContain('SECRET_FILE_TEXT');
    expect(calls[3].messages[0].content).not.toContain('User-selected completion criteria');
});

test('browser blocker reporting is opt-in and distinct from host observations',async({page})=>{
    const bodies=[];
    await page.route('**/blocker-fixture/**',async route=>{
        bodies.push(route.request().postDataJSON());
        const message=bodies.length===1?{role:'assistant',tool_calls:[{
            id:'blocker',type:'function',function:{name:'report_blocker',arguments:'{"kind":"missing_input"}'},
        }]}:{role:'assistant',content:'Noted.'};
        return route.fulfill({json:{choices:[{finish_reason:bodies.length===1?'tool_calls':'stop',message}]}});
    });
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const results=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        const events=[];
        const agent=await BrowserAgent.create_workspace(crypto.randomUUID(),event=>events.push(event),()=>false,()=>{},async()=>{});
        const config={base_url:location.origin+'/blocker-fixture',model:'fixture',stream:false,max_steps:2};
        try{
            agent.configure(JSON.stringify({...config,report_blockers:true}));
            await agent.run('Report once.');
            agent.configure(JSON.stringify(config));
            await agent.run('Default settings.');
            return events.filter(event=>event.type==='task_outcome');
        }finally{await agent.close();agent.free();}
    });
    expect(bodies).toHaveLength(3);
    expect(bodies[0].tools.some(tool=>tool.function.name==='report_blocker')).toBe(true);
    expect(bodies[2].tools.some(tool=>tool.function.name==='report_blocker')).toBe(false);
    expect(results).toEqual([{type:'task_outcome',blockers:{terminal:null,host:{},model:{missing_input:1}}}]);
});

test('web amendment draft needs explicit submission; cancellation leaves input local',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    await submit('add checks to my goal');
    await expect(page.locator('#global-error')).toContainText('No open goal');
    await expect(page.locator('#input')).toHaveValue('add checks to my goal');
    expect(calls).toHaveLength(0);
    await submit('/goal Inspect the sample');
    const output=page.locator('#output'),input=page.locator('#input');
    await expect(output).toContainText('Goal response.');
    await expect(page.locator('#btn-cancel')).toBeHidden();
    const text='请把回归测试追加到当前目标\n/goal clear';
    page.once('dialog',dialog=>dialog.dismiss());
    await submit(text);
    await expect(input).toHaveValue(text);
    page.once('dialog',dialog=>dialog.accept());
    await submit(text);
    await expect(input).toHaveValue('/goal append '+text);
    await submit('/goal requirements');
    await expect(output).toContainText('#1: Inspect the sample');
    await expect(output).not.toContainText('#2:');
    await submit('/goal append edited requirement');
    await expect(output).toContainText('Goal updated.');
    await page.reload();await ready();await submit('/goal requirements');
    await expect(output).toContainText('#2: edited requirement');
    await input.evaluate(el=>{
        const data=new DataTransfer();data.setData('text/plain','add to my goal: '+'a'.repeat(513));
        el.dispatchEvent(new ClipboardEvent('paste',{clipboardData:data,bubbles:true,cancelable:true}));
    });
    await expect(input).toHaveValue(/Pasted Content/);
    page.once('dialog',dialog=>dialog.dismiss());
    await page.locator('#btn-send').click();
    await expect(input).toHaveValue(/Pasted Content/);
    page.once('dialog',dialog=>dialog.accept());
    await page.locator('#btn-send').click();
    await expect(input).toHaveValue('/goal append add to my goal: '+'a'.repeat(513));
    await input.evaluate(el=>{
        const data=new DataTransfer();data.items.add(new File([Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='),c=>c.charCodeAt(0))],'image.png',{type:'image/png'}));
        el.value='add to my goal: ';el.setSelectionRange(el.value.length,el.value.length);
        el.dispatchEvent(new ClipboardEvent('paste',{clipboardData:data,bubbles:true,cancelable:true}));
    });
    await expect(input).toHaveValue(/Image/);
    await page.locator('#btn-send').click();
    await expect(page.locator('#global-error')).toContainText('Remove attachments');
    await expect(input).toHaveValue(/Image/);
    expect(calls).toHaveLength(1);
});

test('Web refuses to clear or resume an incompatible persisted goal',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    await submit('/goal Inspect sample');await expect.poll(()=>calls.length).toBe(1);await ready();
    const checkpoint=inject=>page.evaluate(async inject=>{
        const db=await new Promise((resolve,reject)=>{
            const open=indexedDB.open('harness_state');
            open.onsuccess=()=>resolve(open.result);open.onerror=()=>reject(open.error);
        });
        try{return await new Promise((resolve,reject)=>{
            const tx=db.transaction('sessions',inject?'readwrite':'readonly');
            const store=tx.objectStore('sessions'),rows=store.getAll();
            let goal;
            rows.onsuccess=()=>{
                const row=rows.result.find(r=>r.goal?.objective==='Inspect sample');
                if(!row)return;
                goal=row.goal;
                if(inject){goal.constraints=['offline only'];store.put(row);}
            };
            tx.oncomplete=()=>resolve(goal);tx.onabort=()=>reject(tx.error);
        });}finally{db.close();}
    },inject);
    const before=await checkpoint(true);
    expect(before?.constraints).toEqual(['offline only']);
    for(const arg of ['clear','resume']){
        await page.reload();await ready();await submit('/goal '+arg);
        await expect(page.locator('#global-error')).toContainText('requires the native console');
        expect(await checkpoint(false)).toEqual(before);expect(calls).toHaveLength(1);
    }
});

test('Web numbered requirements survive reload without splitting history',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    const base=Array.from({length:11},(_,i)=>`${i+1}. inspect`).join('; ');
    await submit('/goal '+base);await expect.poll(()=>calls.length).toBe(1);await ready();
    await page.reload();await ready();
    const output=page.locator('#output');
    await submit('/goal requirements');
    await expect(output).toContainText('Next: /goal requirements --after 10');
    await submit('/goal requirements --after 10');
    await expect(output).toContainText('#11: 11. inspect');
    await submit('/goal history');
    await expect(output).toContainText('v0: '+base);
    expect(calls).toHaveLength(1);
});

test('partial blocker leaves only independent work ready and stops once it finishes',async({page})=>{
    const update=(status,evidence,tasks)=>({tool_calls:[{id:'update-'+status,type:'function',function:{name:'update_goal',
        arguments:JSON.stringify({status,evidence,review:[],tasks})}}]});
    const independent={id:0,task:'inspect sample',note:'',depends_on:[],status:'todo'};
    const {calls,ready,submit}=await mockGoal(page,{resources:{max_requests:10},replies:[
        listCall('files'),update('active','listed',[
            {id:0,task:'approval',status:'blocked',note:'not granted',depends_on:[]},
            {id:0,task:'publish',status:'todo',note:'',depends_on:[1]},independent]),{content:'Listed.'},
        {tool_calls:[{id:'snapshot',type:'function',function:{name:'get_goal',arguments:'{}'}}]},
        {tool_calls:[{id:'sample',type:'function',function:{name:'read',arguments:JSON.stringify({files:[{path:'sample.txt'}]})}}]},
        update('blocked','approval pending',[{...independent,id:3,status:'done',note:'read sample'}]),{content:'Waiting.'},
    ]});
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal Inspect before publishing');await expect.poll(()=>calls.length).toBe(7);await ready();
    expect(calls[4].messages.at(-1).content).toContain('"ready_ids":[3]');
    await page.reload();await ready();await submit('/goal progress');
    const output=page.locator('#output');
    await expect(output).toContainText('Tasks: 1/3');
    await expect(output).toContainText('Ready: —');
    await expect(output).toContainText('Blocked tasks: #1');
    await expect(output).toContainText('Waiting tasks: #2');
    await expect(output).toContainText('Blocked: approval pending');
    expect(calls).toHaveLength(7);
});

test('switching back to ask during a Web goal stops automatic continuation after reload',async({page})=>{
    const gate=Promise.withResolvers();
    const {calls,ready,submit}=await mockGoal(page,{gate:gate.promise,replies:[
        listCall('files'),report('listed',0),{content:'Listed.'},
    ]});
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    page.once('dialog',dialog=>dialog.accept());
    await page.locator('#execution-mode').selectOption('auto');
    await expect(page.locator('#output')).toContainText('Mode: auto');
    await submit('/goal Inspect sample');
    try{
        await expect.poll(()=>calls.length).toBe(1);
        await page.locator('#execution-mode').selectOption('ask');
        await expect(page.locator('#output')).toContainText('Mode: ask');
    }finally{gate.resolve();}
    await ready();expect(calls).toHaveLength(3);
    await page.reload();await ready();await submit('/goal progress');
    await expect(page.locator('#execution-mode')).toHaveValue('ask');
    await expect(page.locator('#output')).toContainText('Check the configuration before /goal resume');
    await expect(page.locator('#output')).toContainText('Reviewed turns: 1 · measured requests: 3');
    expect(calls).toHaveLength(3);
});

test('revoking auto during the approval save prevents an actual Web write',async({page})=>{
    const write={tool_calls:[{id:'write',type:'function',function:{name:'write',arguments:JSON.stringify({path:'revoked.txt',content:'no'})}}]};
    const {calls,ready,submit}=await mockGoal(page,{replies:[write,{content:'Finished.'}]});
    page.once('dialog',dialog=>dialog.accept());
    await page.locator('#execution-mode').selectOption('auto');
    await expect(page.locator('#output')).toContainText('Mode: auto');
    // Gate only the save awaited directly by approve. Keep IndexedDB and WASM real.
    await page.evaluate(async()=>{
        const {TaskController}=await import('./task-controller.js');
        const {SessionController}=await import('./sessions.js');
        const approve=TaskController.prototype.approve,save=SessionController.prototype.save;
        TaskController.prototype.approve=function(...args){
            TaskController.prototype.approve=approve;
            SessionController.prototype.save=async function(...params){
                SessionController.prototype.save=save;
                const gate=Promise.withResolvers();window.releaseApproval=gate.resolve;
                await save.apply(this,params);await gate.promise;
            };
            return approve.apply(this,args);
        };
    });
    await submit('Write revoked.txt');
    try{
        await page.waitForFunction(()=>!!window.releaseApproval,null,{timeout:4000});
        await page.locator('#execution-mode').selectOption('ask');
        await expect(page.locator('#output')).toContainText('Mode: ask');
    }finally{await page.evaluate(()=>window.releaseApproval?.());}
    await ready();expect(calls).toHaveLength(2);
    expect(calls[1].messages.at(-1).content).toMatch(/denied|declined|rejected/i);
    await page.reload();await ready();
    await expect(page.locator('[data-file="revoked.txt"]')).toHaveCount(0);
    expect(calls).toHaveLength(2);
});

test('pausing a queued Web message during configuration survives reload until explicit resume',async({page})=>{
    const gate=Promise.withResolvers();
    const {calls,ready,submit}=await mockGoal(page,{gate:gate.promise});
    await submit('first message');await expect.poll(()=>calls.length).toBe(1);
    await submit('pending marker');await expect(page.locator('.pending-message')).toHaveCount(1);
    await page.evaluate(async()=>{
        const {SessionController}=await import('./sessions.js');
        const configure=SessionController.prototype.configure;
        SessionController.prototype.configure=async function(...args){
            SessionController.prototype.configure=configure;
            const agent=await configure.apply(this,args);
            await new Promise(resolve=>{window.finishConfig=resolve;});
            return agent;
        };
    });
    gate.resolve();await page.waitForFunction(()=>!!window.finishConfig,null,{timeout:4000});
    await page.locator('#queue-pause').click();await expect(page.locator('#queue-resume')).toBeVisible();
    await page.evaluate(()=>window.finishConfig());await ready();expect(calls).toHaveLength(1);
    await page.reload();await ready();await expect(page.locator('.pending-message')).toHaveCount(1);
    expect(calls).toHaveLength(1);await page.locator('#queue-resume').click();
    await expect.poll(()=>calls.length).toBe(2);await ready();
    expect(calls[1].messages.at(-1).content).toContain('pending marker');
    await expect(page.locator('.pending-message')).toHaveCount(0);
});


test('Web multiline numbered requirements survive reload without splitting history',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    const base=Array.from({length:11},(_,i)=>`${i+1}. inspect`).join('\n');
    await submit('/goal '+base);await expect.poll(()=>calls.length).toBe(1);await ready();
    await page.reload();await ready();
    const output=page.locator('#output');
    await submit('/goal requirements');
    await expect(output).toContainText('Next: /goal requirements --after 10');
    await submit('/goal requirements --after 10');
    await expect(output).toContainText('#11: 11. inspect');
    await submit('/goal history');
    await expect(output).toContainText('v0: '+base);
    expect(calls).toHaveLength(1);
});

test('paused Web goal saves and extends across reload without requests before resume',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    const output=page.locator('#output');
    await submit('/goal --paused inspect sample');
    await expect(output).toContainText('Goal saved and paused');
    await submit('/goal append verify result');
    await expect(output).toContainText('Goal updated');
    await page.reload();await ready();await submit('/goal requirements');
    await expect(output).toContainText('#1: inspect sample');
    await expect(output).toContainText('#2: verify result');
    expect(calls).toHaveLength(0);
    await submit('/goal resume');await expect.poll(()=>calls.length).toBe(1);await ready();
    expect(calls[0].messages.at(-1).content).toContain('inspect sample\n\n+ verify result');
    expect(calls).toHaveLength(1);
});

test('segmented Web goal reads only requested rows after reload and clears them atomically',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    const output=page.locator('#output');
    const text=Array.from({length:11},(_,i)=>'marker'+i+'🎯'.repeat(240)).join('\n');
    await submit('/goal --paused '+text);
    await expect(output).toContainText('11 segments');
    await submit('/goal append-doc - [x] P1 added');await expect(output).toContainText('12 segments');
    await page.reload();await ready();
    await page.evaluate(()=>{
        const get=IDBObjectStore.prototype.getAll;window.reads=[];
        IDBObjectStore.prototype.getAll=function(range,n){
            if(this.name==='session_pages'&&range?.lower?.[1]==='goal')window.reads.push([range.lower[2],range.upper[2],n]);
            return get.apply(this,arguments);
        };
    });
    await submit('/goal history --after 10');await expect(output).toContainText('v2 #12: - [x] P1 added');
    await expect(output).toContainText('v1 #11: marker10');
    expect(await page.evaluate(()=>window.reads)).toEqual([[10,12,10]]);
    await submit('/goal tasks --after 10');await expect(output).toContainText('#12 P1 todo: - [x] P1 added');
    expect(await page.evaluate(()=>window.reads)).toEqual([[10,12,10],[10,12,10]]);
    await submit('/goal append-doc - [ ] after:#12 final\n@accept #13 tests pass\n@evidence #13 example');
    await expect(output).toContainText('15 segments');await page.reload();await ready();
    await submit('/goal tasks --after 10');await expect(output).toContainText('#13 P2 todo · waits for #12');
    await submit('/goal review --after 10');await expect(output).toContainText('#13 acceptance: tests pass');
    await expect(output).toContainText('#13 unverified evidence: example');
    await submit('/goal resume');await expect(page.locator('#global-error')).toContainText('Execution unavailable');
    await submit('/goal clear');await expect(output).toContainText('Goal cleared');
    await submit('/goal --paused '+text);await expect(output).toContainText('v1 · 11 segments');await expect(page.locator('#input')).toHaveValue('');
    await page.reload();await ready();await submit('/goal status');
    await expect(output).toContainText('Paused local document v1 · 11 segments');
    expect(calls).toHaveLength(0);
});

test('document transactions reject a stale head and roll back duplicate keys',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        const record={id:'fixture',workspaceId:'default',name:'doc',connectionId:'',connectionIdentity:'',draft:'',revision:0,history:[],transcript:[],status:'idle'};
        const save=async(count,version,indexes)=>{
            record.goal={webDocument:{count,version}};
            const goalRows=indexes?.map(index=>({index,version,text:'sample'}));
            try{record.revision=await store.commitSession(record,record.revision,{goalRows});return true;}
            catch{return false;}
        };
        const count=async()=> (await store.goalRows(record.id,0,10,record.revision)).length;
        const results=[await save(1,1,[0]),await save(2,2),await save(4,2,[1]),await save(3,2,[1,0]),
            await count(),(await store.readSession(record.id)).goal.webDocument.count,await save(2,2,[1]),await count()];
        const stale=async revision=>store.goalRows(record.id,0,10,revision).then(()=>false,e=>/another window/.test(e.message));
        results.push(await stale(1));
        await store.deleteSessions([record]);results.push(await stale(record.revision));store.close();
        results.push(await new Promise((resolve,reject)=>{
            const open=indexedDB.open('harness_state');open.onerror=()=>reject(open.error);
            open.onsuccess=()=>{
                const db=open.result,request=db.transaction('session_pages').objectStore('session_pages')
                    .count(IDBKeyRange.bound([record.id,'goal'],[record.id,'goal',[]]));
                request.onsuccess=()=>resolve(request.result);request.onerror=()=>reject(request.error);db.close();
            };
        }));
        return results;
    });
    expect(result).toEqual([true,false,false,false,1,1,true,2,true,true,0]);
});

test('ordered task chain waits through failed verification and unlocks in order offline',async({page})=>{
    const {calls,submit,ready}=await mockGoal(page),input=page.locator('#input'),output=page.locator('#output');
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal --paused - [ ] base\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 3 segments');
    let notice;page.once('dialog',d=>{notice=d.message();return d.accept();});
    await submit('请向当前目标按顺序追加以下任务：①检查；②测试；③交付');
    await expect(input).toHaveValue(/\n- \[ \] ①检查；\n- \[ \] after:#5 ②测试；\n- \[ \] after:#6 ③交付$/);
    expect(notice).toContain('sequential');
    await submit(await input.inputValue());await expect(output).toContainText('v2 · 7 segments');
    const hash='af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf';
    const batch=`#7 ${hash} sample.txt\n#6 ${hash} sample.txt\n#5 ${hash} sample.txt`;
    await submit('/goal check-doc --run v2\n'+batch.replace(/sample.txt$/,'absent.txt'));
    await expect(output).toContainText('missing');
    await page.reload();await ready();await submit('/goal tasks');
    await expect(output).toContainText('#6 P2 todo · waits for #5');
    await expect(output).toContainText('#7 P2 todo · waits for #6');
    await submit('/goal check-doc --run v3\n'+batch);
    await expect(output).toContainText('#7 accepted v6');
    await page.reload();await ready();await submit('/goal tasks');
    for(const id of [5,6,7])await expect(output).toContainText(`#${id} P2 accepted v${id-1}`);
    await expect(output).toContainText('#1 P2 todo');expect(calls).toHaveLength(0);
});

test('numbered task draft requires review before indexing and survives reload',async({page})=>{
    const {calls,submit,ready}=await mockGoal(page),input=page.locator('#input'),output=page.locator('#output');
    await submit('/goal --paused - [ ] base\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 3 segments');
    const text='请向当前目标追加以下任务：①检查；②测试；③交付';
    page.once('dialog',dialog=>dialog.dismiss());await submit(text);await expect(input).toHaveValue(text);
    page.once('dialog',dialog=>dialog.accept());await submit(text);
    await expect(input).toHaveValue(/请向当前目标追加以下任务：\n- \[ \] ①检查；\n- \[ \] ②测试；\n- \[ \] ③交付$/);
    const draft=await input.inputValue();
    await submit('/goal progress');await expect(output).toContainText('v1 · 3 segments · 1 draft tasks');
    await submit(draft.replace('②测试','P0 after:#5 ②测试'));
    await expect(output).toContainText('v2 · 7 segments');
    await page.reload();await ready();await submit('/goal tasks');
    await expect(output).toContainText('#6 P0 todo · waits for #5');
    await submit('/goal tasks --resumable v2 P2 --after 0');
    await expect(output).toContainText('#5 P2 ready: - [ ] ①检查；');
    await expect(output).toContainText('#7 P2 ready: - [ ] ③交付');expect(calls).toHaveLength(0);
});

test('changing input during amendment binding preserves the new unsent draft',async({page})=>{
    const {calls,submit}=await mockGoal(page),input=page.locator('#input');
    await submit('/goal --paused '+'a'.repeat(9000));
    await expect(page.locator('#output')).toContainText('Goal saved and paused');
    await page.evaluate(()=>{
        const digest=crypto.subtle.digest.bind(crypto.subtle);
        crypto.subtle.digest=async(...args)=>{
            const el=document.querySelector('#input');el.value='new unsent draft';
            el.dispatchEvent(new Event('input',{bubbles:true}));
            crypto.subtle.digest=digest;return digest(...args);
        };
    });
    page.once('dialog',dialog=>dialog.accept());
    await submit('请把回归测试追加到当前目标');
    await expect(page.locator('#global-error')).toContainText('Draft or goal changed');
    await expect(input).toHaveValue('new unsent draft');expect(calls).toHaveLength(0);
});

test('document amendment draft stays local and requires a second submission after review',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    const output=page.locator('#output'),input=page.locator('#input');
    await submit('/goal --paused - [ ] base\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 3 segments');
    const text='请把回归测试追加到当前目标\n/goal clear\n- [ ] after:#1 next';
    const dialogs=[];
    await page.locator('#lang-select').evaluate(el=>{el.value='zh-CN';el.dispatchEvent(new Event('change'));});
    page.once('dialog',dialog=>{dialogs.push(dialog.message());return dialog.dismiss();});
    await submit(text);await expect(input).toHaveValue(text);
    page.once('dialog',dialog=>{dialogs.push(dialog.message());return dialog.accept();});
    await submit(text);await expect(input).toHaveValue(/^\/goal append-doc --at v1:[a-f0-9]{64} /);
    const draft=await input.inputValue();expect(draft.replace(/^\/goal append-doc --at v1:[a-f0-9]{64} /,'')).toBe(text);
    expect(dialogs).toHaveLength(2);for(const message of dialogs)expect(message).toContain('/goal append-doc 草稿');
    await page.locator('#lang-select').evaluate(el=>{el.value='en';el.dispatchEvent(new Event('change'));});
    await submit('/goal progress');await expect(output).toContainText('v1 · 3 segments · 1 draft tasks');
    await submit(draft);await expect(output).toContainText('v2 · 6 segments');
    const stale='/goal append-doc --at v1 - [ ] stale';
    await submit(stale);await expect(page.locator('#global-error')).toContainText('Document version changed');
    await expect(input).toHaveValue(stale);
    await page.reload();await ready();await submit('/goal history');
    await expect(output).toContainText('v2 #5: /goal clear');
    await expect(output).not.toContainText('v3 #7:');
    await submit('/goal tasks');await expect(output).toContainText('#6 P2 todo · waits for #1');
    await submit('/goal clear');await expect(output).toContainText('Goal cleared');
    await submit('/goal --paused - [ ] base\n'+'🎯'.repeat(2200));
    await expect(input).toHaveValue('');
    await expect(output).toContainText('Goal saved and paused · v1');
    await page.reload();await ready();await submit(draft);
    await expect(page.locator('#global-error')).toContainText('Document identity changed');
    await expect(input).toHaveValue(draft);
    await submit('/goal progress');await expect(output).toContainText('v1 · 3 segments · 1 draft tasks');
    expect(calls).toHaveLength(0);
});

test('document host check reads the selected workspace file only on explicit request',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    const output=page.locator('#output');
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal --paused - [ ] base\n'+'🎯'.repeat(2200));await expect(output).toContainText('v1 · 3 segments');
    const check='/goal check-doc #1 af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf ';
    await submit(check+'sample.txt');await expect(output).toContainText('SHA-256 match');
    await submit(check+'absent.txt');await expect(output).toContainText('SHA-256 missing');
    await submit(check+'sample.txt\n'+check.split(' ')[3]+' absent.txt');
    await expect(output).toContainText('Group v4: 1/2 matched');
    await page.reload();await ready();await submit('/goal review');
    await expect(output).toContainText('Group v4: 1/2 matched');
    await expect(output).toContainText('#1 SHA-256 match');await expect(output).toContainText('#1 SHA-256 missing');
    await submit('/goal tasks');await expect(output).toContainText('#1 P2 todo');expect(calls).toHaveLength(0);
});

test('group evidence survives reload and missing evidence blocks later acceptance',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await page.locator('#file-input').setInputFiles(['sample.txt','second.txt'].map(name=>({name,mimeType:'text/plain',buffer:Buffer.from('sample')})));
    await expect(page.locator('[data-file="second.txt"]')).toHaveCount(1);await ready();
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal --paused - [ ] base\n- [ ] after:#1 next\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 4 segments');
    const hash='af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf';
    await submit(`/goal check-doc --accept v1 #1 ${hash} sample.txt\n${hash} second.txt`);
    await expect(output).toContainText('#1 accepted v2');
    await page.reload();await ready();await submit('/goal tasks');
    await expect(output).toContainText('#1 P2 accepted v2');await expect(output).toContainText('#2 P2 todo · ready');
    await page.evaluate(async()=>{
        const db=await new Promise(r=>{const o=indexedDB.open('harness_state');o.onsuccess=()=>r(o.result);});
        await new Promise((resolve,reject)=>{
            const tx=db.transaction('session_pages','readwrite'),cursor=tx.objectStore('session_pages').openCursor();
            cursor.onsuccess=()=>{
                const c=cursor.result;if(!c)return;
                if(c.key[1]==='goal'&&c.value.index===5)c.delete();
                c.continue();
            };
            tx.oncomplete=resolve;tx.onabort=()=>reject(tx.error);
        });db.close();
    });
    await page.reload();await ready();await submit(`/goal check-doc --accept v2 #2 ${hash} sample.txt`);
    await expect(page.locator('#global-error')).toContainText('Waiting for #1');
    await submit('/goal progress');await expect(output).toContainText('v2 · 6 segments');
    expect(calls).toHaveLength(0);
});

test('accepted document task unlocks its dependent after reload without dispatch',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal --paused - [ ] base\n- [ ] after:#1 next\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 4 segments');
    const hash='af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf';
    await submit(`/goal check-doc --accept v1 #1 ${hash} sample.txt`);
    await expect(output).toContainText('#1 accepted v2');
    await page.reload();await ready();await submit('/goal tasks');
    await expect(output).toContainText('#1 P2 accepted v2');await expect(output).toContainText('#2 P2 todo · ready');
    await submit(`/goal check-doc --accept v2 #2 ${hash} sample.txt`);
    await expect(output).toContainText('#2 accepted v3');
    await page.reload();await ready();await submit('/goal review');await expect(output).toContainText('#2 accepted v3');
    expect(calls).toHaveLength(0);
});

test('blocked document acceptance rolls back task, evidence and head together',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        const record={id:'gate',workspaceId:'default',name:'doc',connectionId:'',connectionIdentity:'',draft:'',revision:0,history:[],transcript:[],status:'idle',goal:{webDocument:{count:2,version:1}}};
        const goalRows=[{index:0,version:1,text:'base',task:{id:1}},{index:1,version:1,text:'next',task:{id:2,after:[1]}}];
        record.revision=await store.commitSession(record,0,{goalRows});
        record.goal.webDocument={count:3,version:2};
        const body=`sample · expected ${'a'.repeat(64)} · observed ${'a'.repeat(64)} · 2026-01-01T00:00:00.000Z · #2 accepted v2`;
        const attempt=result=>store.commitSession(record,1,{acceptTask:{id:2,version:2},goalRows:[{index:2,version:2,text:`#2 SHA-256 match: ${body}`,review:{id:2,kind:'file',result,body}}]})
            .then(()=>false,e=>/another window/.test(e.message));
        const invalid=await store.commitSession(record,1,{goalRows:[{index:2,version:2,text:'send',review:{id:3,kind:'attempt'}}]})
            .then(()=>false,e=>/another window/.test(e.message));
        const rejected=[invalid,await attempt('missing'),await attempt('match')];
        const rows=await store.goalRows(record.id,0,3,1);store.close();return {rows,rejected,goalRows};
    });
    expect(result.rejected).toEqual([true,true,true]);expect(result.rows).toEqual(result.goalRows);
});

test('future acceptance cannot unlock dispatch or acceptance commits',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        const record={id:'future',workspaceId:'default',name:'doc',connectionId:'',connectionIdentity:'',draft:'',revision:0,history:[],transcript:[],status:'idle',goal:{webDocument:{count:2,version:1}}};
        const goalRows=[{index:0,version:1,text:'base',task:{id:1}},{index:1,version:1,text:'next',task:{id:2,after:[1]},fresh:true}];
        record.revision=await store.commitSession(record,0,{goalRows});
        const db=await new Promise(r=>{const o=indexedDB.open('harness_state');o.onsuccess=()=>r(o.result);});
        goalRows[0].accepted={id:1,version:2};
        const inject=row=>new Promise((resolve,reject)=>{
            const tx=db.transaction('session_pages','readwrite');
            tx.objectStore('session_pages').put(row,[record.id,'goal',row.index]);
            tx.oncomplete=resolve;tx.onabort=()=>reject(tx.error);
        });
        const {goalCommand}=await import('/goal.js');
        const views=[],blocked=[];
        for(const accepted of [false,null,{id:1,version:2}]){
            goalRows[0].task.priority=0;goalRows[1].task.priority=0;
            goalRows[0].accepted=accepted;
            await inject(goalRows[0]);await inject(goalRows[1]);
            views.push(await goalCommand(record,'tasks',{sessions:{store},tasks:{}}));
            const next={...record,goal:{webDocument:{count:3,version:2}}};
            for(const kind of ['attempt','file']){
                const opts={goalRows:[{index:2,version:2,text:'check',review:{id:1,kind,result:'match'}}]};
                if(kind==='file')opts.acceptTask={id:1,version:2};
                blocked.push(await store.commitSession(next,1,opts).then(()=>false,e=>/another window/.test(e.message)));
            }
        }
        record.goal.webDocument={count:3,version:2};
        const rejected=[];
        for(const kind of ['attempt','file','missing','malformed']){
            if(kind==='malformed'||kind==='missing'){
                goalRows[1].task.after=kind==='missing'?null:[2];await inject(goalRows[1]);
            }
            const options={goalRows:[{index:2,version:2,text:'check',review:{id:2,kind:kind==='file'?'file':'attempt',result:'match'}}]};
            if(kind==='file'){
                options.acceptTask={id:2,version:2};
                const body=`sample · expected ${'a'.repeat(64)} · observed ${'a'.repeat(64)} · 2026-01-01T00:00:00.000Z · #2 accepted v2`;
                options.goalRows[0].review.body=body;options.goalRows[0].text=`#2 SHA-256 match: ${body}`;
            }
            rejected.push(await store.commitSession(record,1,options).then(()=>false,e=>/another window/.test(e.message)));
        }
        db.close();
        const rows=await store.goalRows(record.id,0,3,1);store.close();return {rows,rejected,goalRows,views,blocked};
    });
    for(const view of result.views)expect(view).toContain('#1 P0 invalid acceptance');
    expect(result.blocked).toEqual(Array(6).fill(true));
    expect(result.rejected).toEqual([true,true,true,true]);expect(result.rows).toEqual(result.goalRows);
});

test('ready queue skips blocked work and follows priority after acceptance and reload',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal --paused - [ ] P0 base\n- [ ] P0 after:#1 dependent\n- [ ] P0 other\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 5 segments');
    await submit('/goal tasks --ready');await expect(output).toContainText('#3 P0 ready');
    await expect(output).not.toContainText('#2 P0 ready');
    await submit('/goal check-doc --accept v1 #1 af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf sample.txt');
    await expect(output).toContainText('#1 accepted v2');
    await page.reload();await ready();await submit('/goal tasks --ready');
    await expect(output).toContainText('#2 P0 ready');await expect(output).toContainText('Next: /goal tasks --ready v2 P1 --after 0');
    expect(calls).toHaveLength(0);
});

test('local check run advances dependencies and retains independent progress offline',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal --paused - [ ] P2 base\n- [ ] P0 after:#1 dependent\n- [ ] P1 other\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 5 segments');
    const hash='af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf';
    await submit(`/goal check-doc --run v1\n#2 ${hash} sample.txt\n#1 ${hash} sample.txt\n#3 ${hash} absent.txt`);
    await expect(output).toContainText('#2 accepted v4');
    await page.reload();await ready();await submit('/goal tasks');
    await expect(output).toContainText('#1 P2 accepted v3');await expect(output).toContainText('#2 P0 accepted v4');
    await expect(output).toContainText('#3 P1 todo');expect(calls).toHaveLength(0);
    const checks=`#2 ${hash} absent.txt\n#1 ${hash} absent.txt\n#3 ${hash} sample.txt`;
    await submit(`/goal check-doc --resume v4\n${checks}`);
    await expect(output).toContainText('#3 accepted v5');
    await page.reload();await ready();await submit(`/goal check-doc --resume v5\n${checks}`);
    await expect(output).toContainText('#3 skipped · accepted v5');
    await submit('/goal progress');await expect(output).toContainText('v5 · 9 segments');expect(calls).toHaveLength(0);
});

test('mismatched model leaves a fresh document task resumable after reload',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await submit('synthetic ordinary turn');await expect(output).toContainText('Goal response.');await ready();
    await submit('/goal --paused - [ ] fresh task\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 3 segments');
    const model=async name=>{
        await page.locator('#settings-btn').click();await page.locator('#model').fill(name);
        await page.locator('#save-config').click();await page.locator('#close-settings').click();
    };
    await model('other');
    const resume=`/goal send-doc --resume v1 --current --accept-files\n#1 ${'a'.repeat(64)} missing.txt`;
    await submit(resume);await expect(page.locator('#global-error')).toContainText('another connection/model');
    await page.reload();await ready();await submit('/goal review --attempts');
    await expect(output).toContainText('No attempts on this page');expect(calls).toHaveLength(1);
    await model('fixture');await submit(resume);await expect(output).toContainText('SHA-256 missing');await ready();
    expect(calls).toHaveLength(2);expect(calls[1].model).toBe('fixture');
    await submit('/goal review --attempts');await expect(output).toContainText('attempt v2 · task returned · not accepted');
});

test('explicit document send dispatches one selected task without replay on reload',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await submit('/goal --paused - [ ] selected synthetic task\n- [ ] after:#1 private-sentinel\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 4 segments');
    await submit('/goal send-doc v1 #1 --current');await expect(output).toContainText('Goal response.');await ready();
    expect(calls).toHaveLength(1);expect(JSON.stringify(calls)).toContain('selected synthetic task');
    expect(JSON.stringify(calls)).not.toContain('private-sentinel');
    await page.reload();await ready();await submit('/goal review');await expect(output).toContainText('#1 dispatch attempt');
    await submit('/goal review --attempts');await expect(output).toContainText('#1 attempt v2 · task returned · no verification');
    await submit('/goal tasks');await expect(output).toContainText('#2 P2 todo · waits for #1');
    await submit('/goal send-doc v1 #1 --current');await expect(page.locator('#global-error')).toContainText('version');
    expect(calls).toHaveLength(1);
});

test('selected document context reaches the current model but not unrelated notes',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await submit('/goal --paused - [ ] fixture\n@constraint #1 local only\n@accept #1 synthetic pass\n@evidence #1 excluded-sentinel\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 6 segments');
    await page.reload();await ready();await submit('/goal review');await expect(output).toContainText('Entry 2 · #1 constraint: local only');
    await submit('/goal send-doc v1 #1 --context #2,#3 --current');await expect(output).toContainText('Goal response.');await ready();
    expect(calls).toHaveLength(1);const data=JSON.stringify(calls);
    expect(data).toContain('local only');expect(data).toContain('synthetic pass');expect(data).not.toContain('excluded-sentinel');
    await page.reload();await ready();await submit('/goal review');await expect(output).toContainText('context #2,#3');expect(calls).toHaveLength(1);
});

test('document dispatch automatically checks explicitly approved files without disclosing checks',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal --paused - [ ] base\n- [ ] after:#1 next\n@constraint #1 offline\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 5 segments');
    const hash='af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf';
    await submit(`/goal send-doc v1 #1 --context #3 --current --accept-files\n${hash} sample.txt`);
    await expect(output).toContainText('#1 accepted v3');await ready();
    expect(JSON.stringify(calls)).toContain('offline');expect(JSON.stringify(calls)).not.toContain(hash);
    await page.reload();await ready();await submit('/goal tasks');await expect(output).toContainText('#2 P2 todo · ready');
    await submit('/goal review');await expect(output).toContainText('#1 SHA-256 match');expect(calls).toHaveLength(1);
    await submit('/goal review --attempts');await expect(output).toContainText('#1 attempt v2 · task returned · accepted v3');
    expect(calls).toHaveLength(1);
});

test('authorized document chain dependencies and retains independent progress offline',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal --paused - [ ] P2 base\n- [ ] P0 after:#1 dependent\n- [ ] P1 other\n- [ ] P3 fresh\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 6 segments');
    const hash='af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf';
    await submit(`/goal review --resume v1\n#2 ${hash} sample.txt\n#1 ${hash} sample.txt\n#3 ${hash} absent.txt`);
    await expect(output).toContainText('If all checks pass · up to 3 tasks: #3 → #1 → #2');
    expect(calls).toHaveLength(0);
    await submit(`/goal send-doc --run v1 --current --accept-files\n#2 ${hash} sample.txt\n#1 ${hash} sample.txt\n#3 ${hash} absent.txt`);
    await expect(output).toContainText('#2 accepted v7');
    await page.reload();await ready();await submit('/goal tasks');
    await expect(output).toContainText('#1 P2 accepted v5');await expect(output).toContainText('#2 P0 accepted v7');
    await expect(output).toContainText('#3 P1 todo');expect(calls).toHaveLength(3);
    await submit('/goal tasks --resumable v7 P1 --after 0');
    await expect(output).toContainText('No resumable tasks on this page.');
    await submit('/goal tasks --resumable v7 P3 --after 0');
    await expect(output).toContainText('#4 P3 ready: - [ ] P3 fresh');
    expect(calls).toHaveLength(3);
    const plan=`#1 ${hash} sample.txt\n#3 ${hash} absent.txt\n#4 ${hash} sample.txt`;
    await submit(`/goal review --resume v7\n${plan}`);
    await expect(output).toContainText('#1 skipped · accepted');
    await expect(output).toContainText('#3 skipped · prior attempt or legacy task');
    await expect(output).toContainText('#4 P3 ready now');expect(calls).toHaveLength(3);
    await submit(`/goal send-doc --resume v7 --current --accept-files\n${plan}`);
    await expect(output).toContainText('#4 accepted v9');
    await expect(output).toContainText('#3 skipped');expect(calls).toHaveLength(4);
    expect(JSON.stringify(calls)).not.toContain(hash);
});

test('linked chain context dependencies and retains independent progress offline',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page),output=page.locator('#output');
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal --paused - [ ] P2 base\n- [ ] P0 after:#1 dependent\n- [ ] P1 other\n@constraint #1 BASE_RULE\n@accept #2 CHILD_CHECK\n@evidence #2 PRIVATE_NOTE\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 8 segments');
    const hash='af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf';
    await submit(`/goal send-doc --run v1 --current --accept-files\n#2 --context #5 ${hash} sample.txt\n#1 --context #4 ${hash} sample.txt\n#3 ${hash} absent.txt`);
    await expect(output).toContainText('#2 accepted v7');
    await page.reload();await ready();await submit('/goal tasks');
    await expect(output).toContainText('#1 P2 accepted v5');await expect(output).toContainText('#2 P0 accepted v7');
    await expect(output).toContainText('#3 P1 todo');expect(calls).toHaveLength(3);
    expect(JSON.stringify(calls[0])).not.toContain('BASE_RULE');
    expect(JSON.stringify(calls[1])).toContain('BASE_RULE');
    expect(JSON.stringify(calls[1])).not.toContain('CHILD_CHECK');
    expect(JSON.stringify(calls[2])).toContain('CHILD_CHECK');
    expect(JSON.stringify(calls)).not.toContain('PRIVATE_NOTE');
    expect(JSON.stringify(calls)).not.toContain(hash);
});

test('volume continuation rejects a replaced goal without another download',async({page})=>{
    const {calls,submit,ready}=await mockGoal(page),output=page.locator('#output'),input=page.locator('#input');
    const doc='/goal --paused '+('a'.repeat(90)+'\n').repeat(101);
    await submit(doc);await expect(output).toContainText('v1 · 101 segments');
    let downloads=0;page.on('download',()=>downloads++);
    const [first]=await Promise.all([page.waitForEvent('download'),submit('/goal backup-doc v1 --plaintext')]);
    await expect(output).toContainText('--after 100 --source');
    const [next]=(await output.innerText()).match(/\/goal backup-doc v1 --plaintext --after 100 --source [a-f0-9]{64}/);
    await page.reload();await ready();
    await Promise.all([page.waitForEvent('download'),submit(next)]);
    await expect(output).toContainText('last volume');
    await submit('/goal clear');await expect(output).toContainText('Goal cleared');
    await submit(doc);await expect(input).toHaveValue('');
    await submit(next);await expect(page.locator('#global-error')).toContainText('Backup source changed');
    await expect(input).toHaveValue(next);expect(downloads).toBe(2);expect(calls).toHaveLength(0);
    const [other]=await Promise.all([page.waitForEvent('download'),submit('/goal backup-doc v1 --plaintext --after 100')]);
    const {readFile}=await import('node:fs/promises');
    const files=await Promise.all([first,other].map(async d=>({name:d.suggestedFilename(),mimeType:'application/json',buffer:await readFile(await d.path())})));
    await submit('/goal clear');await expect(input).toHaveValue('');
    const [picker]=await Promise.all([page.waitForEvent('filechooser'),submit('/goal restore-doc --readonly')]);
    await picker.setFiles(files);await expect(page.locator('#global-error')).toContainText('Invalid or incomplete goal backup');
    await page.reload();await ready();
    const staged=await page.evaluate(async()=>{
        const db=await new Promise(r=>{const req=indexedDB.open('harness_state');req.onsuccess=()=>r(req.result);});
        const keys=await new Promise(r=>{const req=db.transaction('session_pages').objectStore('session_pages').getAllKeys();req.onsuccess=()=>r(req.result);});
        db.close();return keys.filter(key=>key[1]==='archive');
    });
    expect(staged).toEqual([]);expect(calls).toHaveLength(0);

});

test('plaintext document backup downloads local pages without model calls',async({page})=>{
    const {calls,submit}=await mockGoal(page);
    await submit('/goal --paused - [ ] P1 sample\n'+'🎯'.repeat(2200));
    await expect(page.locator('#output')).toContainText('v1 · 3 segments');
    const [download]=await Promise.all([page.waitForEvent('download',{timeout:3500}),submit('/goal backup-doc v1 --plaintext')]);
    expect(download.suggestedFilename()).toBe('goal-v1-1-3.json');
    const {readFile}=await import('node:fs/promises');
    const {payload}=JSON.parse(await readFile(await download.path(),'utf8'));
    expect(payload.rows.map(r=>r.text).join('')).toBe('- [ ] P1 sample\n'+'🎯'.repeat(2200));
    expect(payload.rows[0].task.id).toBe(1);expect(calls).toHaveLength(0);
    const [picker]=await Promise.all([page.waitForEvent('filechooser',{timeout:3000}),submit('/goal verify-backup')]);
    await picker.setFiles({name:download.suggestedFilename(),mimeType:'application/json',buffer:await readFile(await download.path())});
    await expect(page.locator('#output')).toContainText('Verified 1 volume · v1 · 3 segments');
    const [cancel]=await Promise.all([page.waitForEvent('filechooser',{timeout:3000}),submit('/goal verify-backup')]);
    await cancel.element().dispatchEvent('cancel');
    await expect(page.locator('#output')).toContainText('Backup verification cancelled.');
    await submit('/goal progress');await expect(page.locator('#output')).toContainText('Paused local document v1');
    expect(calls).toHaveLength(0);
});

test('readonly restore publishes all pages together, survives reload and clears without dispatch',async({page})=>{
    const {calls,submit,ready}=await mockGoal(page),output=page.locator('#output');
    await submit('/goal --paused - [ ] P1 ARCHIVE_ONLY\n'+'x'.repeat(100)+'\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 4 segments');
    const [download]=await Promise.all([page.waitForEvent('download'),submit('/goal backup-doc v1 --plaintext')]);
    const {readFile}=await import('node:fs/promises');
    const file={name:download.suggestedFilename(),mimeType:'application/json',buffer:await readFile(await download.path())};
    await submit('/goal clear');await expect(output).toContainText('Goal cleared');
    const [picker]=await Promise.all([page.waitForEvent('filechooser',{timeout:2600}),submit('/goal restore-doc --readonly')]);
    await picker.setFiles(file);await expect(output).toContainText('Read-only archive · v1 · 4 segments');
    await page.reload();await ready();await submit('/goal history');await expect(output).toContainText('v1 #1: - [ ] P1 ARCHIVE_ONLY');
    await submit('/goal send-doc v1 #1 --current');await expect(page.locator('#global-error')).toContainText('Archive is read-only');
    page.once('dialog',dialog=>dialog.accept());
    await submit('/goal fork-doc v1 #1');
    await expect(page.locator('.session-tab[data-active=true]')).toContainText('Migrated task');
    await page.reload();await ready();await submit('/goal progress');
    await expect(output).toContainText('Paused local document v1 · 1 segments · 1 draft tasks');
    await submit('/goal history');await expect(output).toContainText('ARCHIVE_ONLY');
    await page.locator('.session-tab[data-active=false] .tab-main').first().click();
    await expect(page.locator(".session-tab[data-active=true]")).not.toContainText("Migrated task");
    await expect(output).toContainText("v1 #1: - [ ] P1 ARCHIVE_ONLY");
    await submit('/goal progress');await expect(output).toContainText('Read-only archive · v1 · 4 segments');
    await submit('/goal clear');await expect(output).toContainText('Goal cleared',{timeout:3000});
    await expect.poll(()=>page.evaluate(async()=>{
        const db=await new Promise(r=>{const o=indexedDB.open('harness_state');o.onsuccess=()=>r(o.result);});
        const keys=await new Promise(r=>{const q=db.transaction('session_pages').objectStore('session_pages').getAllKeys();q.onsuccess=()=>r(q.result);});
        db.close();return keys.filter(k=>k[1]==='archive').length;
    })).toBe(0);
    await submit('/goal restore-doc --cleanup');await expect(output).toContainText('staging cleared');
    expect(calls).toHaveLength(0);
});

test('staging rejects stale revisions, duplicate rows and incomplete publication atomically',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore(),id='stage',archive='copy';
        const record={id,workspaceId:'default',name:'doc',connectionId:'',connectionIdentity:'',draft:'',revision:0,history:[],transcript:[],status:'idle'};
        record.revision=await store.commitSession(record,0);
        const failed=promise=>promise.then(()=>false,()=>true);
        const stage=(revision,...ids)=>store.stageGoal(id,archive,revision,ids.map(index=>({index,version:1,text:'sample',fresh:true})));
        const flags=[await failed(stage(0,0)),await failed(stage(1,0,0))];
        await stage(1,0);
        record.goal={webDocument:{archive,version:1,count:2}};
        const publish=revision=>store.commitSession(record,1,{archive,revision});
        flags.push(await failed(publish(0)),await failed(publish(1)),!(await store.readSession(id)).goal);
        await store.discardGoal(id,archive);await stage(1,0,1);record.revision=await publish(1);
        await store.discardGoal(id,archive);
        flags.push(await failed(stage(2,2)),await failed(store.goalRows(id,0,2,2,'other')));
        const rows=await store.goalRows(id,0,2,2,archive);
        flags.push(await failed(store.commitSession(record,2,{goalRows:[{}]})));
        const target={...record,id:'migrated',revision:0,goal:{webDocument:{version:1,count:1}}};
        const options={goalRows:[{index:0,version:1,text:'sample'}],archiveSource:{id,archive,revision:1}};
        flags.push(await failed(store.commitSession(target,0,options)),!(await store.readSession(target.id)));
        options.archiveSource.revision=2;
        flags.push(await store.commitSession(target,0,options)===1);
        await store.deleteSessions([record]);store.close();
        return {flags,rows};
    });
    expect(result.flags).toEqual(Array(11).fill(true));
    expect(result.rows).toEqual([0,1].map(index=>({index,version:1,text:'sample'})));
});

test('orphan recovery after reload rejects competitors and preserves published and legacy data',async({page})=>{
    await page.goto('/commands.json');
    const busy=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore(),id='orphan';
        const record={id,workspaceId:'default',name:'doc',connectionId:'',connectionIdentity:'',draft:'',revision:0,history:[],transcript:[],status:'idle'};
        await store.commitSession(record,0);
        const rows=[{index:0,version:1,text:'sample'}];
        await store.stageGoal(id,'legacy',1,rows);
        return new Promise((resolve,reject)=>{
            store.withGoalImport(id,1,async key=>{
                await store.stageGoal(id,key,1,rows);
                localStorage.setItem('test-key',key);
                const other=await openStateStore();
                resolve(await other.withGoalImport(id,1,()=>false).catch(e=>/another window/.test(e.message)));
                other.close();return new Promise(()=>{});
            }).catch(reject);
        });
    });
    expect(busy).toBe(true);
    await page.reload();
    const flags=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore(),id='orphan',archive=localStorage.getItem('test-key');
        const record=await store.readSession(id);
        const failed=p=>p.then(()=>false,()=>true);
        const flags=[await failed(store.withGoalImport(id,0,()=>false))];
        Object.defineProperty(navigator,'locks',{value:undefined,configurable:true});
        try{flags.push(await failed(store.withGoalImport(id,1,()=>false)));}finally{delete navigator.locks;}
        const count=async()=>new Promise(resolve=>{
            const o=indexedDB.open('harness_state');o.onsuccess=()=>{
                const db=o.result,q=db.transaction('session_pages').objectStore('session_pages').count(IDBKeyRange.bound([id,'archive'],[id,'archive',[]]));
                q.onsuccess=()=>{db.close();resolve(q.result);};
            };
        });
        flags.push(await count()===2);
        await store.withGoalImport(id,1,async key=>{
            flags.push(key!==archive,await count()===1);
            await store.stageGoal(id,key,1,[{index:0,version:1,text:'keep'}]);
            record.goal={webDocument:{archive:key,version:1,count:1}};
            record.revision=await store.commitSession(record,1,{archive:key,revision:1});
        });
        flags.push(await failed(store.withGoalImport(id,2,()=>false)),await count()===2);
        const [row]=await store.goalRows(id,0,1,2,record.goal.webDocument.archive);
        flags.push(row.text==='keep');await store.deleteSessions([record]);flags.push(await count()===0);store.close();return flags;
    });
    expect(flags).toEqual(Array(9).fill(true));
});

test('batch migration remaps dependencies and unlocks after local acceptance without dispatch',async({page})=>{
    const {calls,submit,ready}=await mockGoal(page),output=page.locator('#output');
    await submit('/goal --paused intro\n- [ ] P1 ARCHIVE_ONLY\n@constraint #2 offline\n- [ ] after:#2 CHILD\n@accept #4 tests\n@evidence #4 PRIVATE_DATA\n'+'🎯'.repeat(2200));
    await expect(output).toContainText('v1 · 8 segments');
    const [download]=await Promise.all([page.waitForEvent('download'),submit('/goal backup-doc v1 --plaintext')]);
    const {readFile}=await import('node:fs/promises');
    const file={name:download.suggestedFilename(),mimeType:'application/json',buffer:await readFile(await download.path())};
    await submit('/goal clear');await expect(output).toContainText('Goal cleared');
    const [picker]=await Promise.all([page.waitForEvent('filechooser',{timeout:2600}),submit('/goal restore-doc --readonly')]);
    await picker.setFiles(file);await expect(output).toContainText('Read-only archive · v1 · 8 segments');
    await page.reload();await ready();await submit('/goal history');await expect(output).toContainText('v1 #2: - [ ] P1 ARCHIVE_ONLY');
    await submit('/goal send-doc v1 #1 --current');await expect(page.locator('#global-error')).toContainText('Archive is read-only');
    page.on('dialog',dialog=>dialog.accept());
    await submit('/goal fork-doc v1 #4 #2 --context #5,#3');
    await expect(page.locator('.session-tab[data-active=true]')).toContainText('Migrated task');
    await page.reload();await ready();await submit('/goal progress');
    await expect(output).toContainText('Paused local document v1 · 4 segments · 2 draft tasks');
    await submit('/goal review');await expect(output).toContainText('Entry 2 · #1 constraint: offline');
    await expect(output).toContainText('Entry 4 · #3 acceptance: tests');await expect(output).not.toContainText('PRIVATE_DATA');
    await submit('/goal tasks');await expect(output).toContainText('waits for #1');
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    const hash='af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf';
    await submit(`/goal check-doc --accept v1 #1 ${hash} sample.txt`);
    await expect(output).toContainText('#1 accepted v2');
    await page.reload();await ready();await submit('/goal tasks');
    await expect(output).toContainText('#3 P2 todo · ready');
    const plan=`#1 --context #2 ${hash} sample.txt\n#3 --context #4 ${hash} sample.txt`;
    await submit(`/goal review --resume v2\n${plan}`);
    await expect(output).toContainText('#1 skipped · accepted');
    await expect(output).toContainText('#3 skipped · prior attempt or legacy task');
    await page.reload();await ready();await submit('/goal progress');
    await expect(output).toContainText('Paused local document v2 · 5 segments');
    expect(calls).toHaveLength(0);
});

test('orphan acceptance stays invalid after unrelated appends catch up and forged commits roll back',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js'),{goalCommand}=await import('/goal.js');
        const store=await openStateStore(),id='orphan';
        const record={id,workspaceId:'default',name:'doc',connectionId:'',connectionIdentity:'',draft:'',revision:0,history:[],transcript:[],status:'idle',goal:{webDocument:{count:2,version:1}}};
        const base={index:0,version:1,text:'base',task:{id:1,priority:0},accepted:{id:1,version:2}};
        const child={index:1,version:1,text:'next',task:{id:2,after:[1],priority:0},fresh:true};
        record.revision=await store.commitSession(record,0,{goalRows:[base,child]});
        record.goal.webDocument={count:3,version:2};
        record.revision=await store.commitSession(record,1,{goalRows:[{index:2,version:2,text:'note'}]});
        const command=arg=>goalCommand(record,arg,{sessions:{store},tasks:{}});
        const tasks=await command('tasks'),ready=await command('tasks --resumable');
        const next={...record,goal:{webDocument:{count:4,version:3}}};
        const refused=await store.commitSession(next,2,{goalRows:[{index:3,version:3,text:'send',review:{id:2,kind:'attempt'}}]})
            .then(()=>false,e=>/another window/.test(e.message));
        const unchanged=refused&&await store.goalRows(id,1,4,2);
        store.close();return {tasks,ready,refused,unchanged};
    });
    expect(result.tasks).toContain('#1 P0 invalid acceptance');
    expect(result.ready).not.toContain('#2 P0 ready');expect(result.refused).toBe(true);
    expect(result.unchanged).toHaveLength(2);expect(result.unchanged[0].fresh).toBe(true);
});
