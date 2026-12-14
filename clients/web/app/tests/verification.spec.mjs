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

test('web goal survives reload without dispatch and requires explicit completion',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page);
    await submit('/goal Inspect the sample');
    await expect(page.locator('#output')).toContainText('Goal response.');
    await expect(page.locator('#btn-cancel')).toBeHidden();
    expect(calls[0].messages.at(-1).content).toContain('Session goal: Inspect the sample');
    await page.reload();await ready();
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('Goal (open): Inspect the sample');
    await submit('/goal done');
    await expect(page.locator('#output')).toContainText('Goal marked done');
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
    await submit('/goal done');
    await expect(page.locator('#output')).toContainText('Goal marked done');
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
    const users=calls[1].messages.filter(message=>message.role==='user');
    expect(users.map(row=>row.content)).toEqual(['Inspect sample',expect.stringContaining('Bounded goal turn 1/4')]);
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('no verified progress');
    await submit('/goal edit New sample');
    await expect(page.locator('#output')).toContainText('Goal updated');
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('Goal (open): New sample');
    expect(calls).toHaveLength(2);
});

test('bounded web goals debit automatic turns and reject duplicate work',async({page})=>{
    const {calls,ready,submit}=await mockGoal(page,{resources:{max_requests:5},replies:[
        listCall('a'),{content:'GOAL_PROGRESS: listed'},listCall('b'),{content:'GOAL_PROGRESS: inspected again'},
    ]});
    await page.locator('#file-input').setInputFiles({name:'sample.txt',mimeType:'text/plain',buffer:Buffer.from('sample')});
    await expect(page.locator('[data-file="sample.txt"]')).toHaveCount(1);await ready();
    await submit('/goal auto 3 Inspect sample');
    await expect.poll(()=>calls.length).toBe(4);
    await ready();
    expect(calls[2].messages.at(-1).content).toContain('Bounded goal turn 2/3');
    expect(calls[2].messages[0].content).toContain('at most 3 model requests');
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('repeated tool work');
    await page.reload();await ready();
    await submit('/goal status');
    await expect(page.locator('#output')).toContainText('Last progress: listed');
    expect(calls).toHaveLength(4);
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
    await expect(page.locator('#output')).toContainText('Awaiting user review: checks passed');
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
            const {goalCommand}=await import('/goal.js');
            const record={history:[]};
            const goal=arg=>goalCommand(record,arg,{sessions:{Agent:BrowserAgent,save:async()=>{}},tasks:{
                async send(record,text,images,entry,memory,criteria){
                    await agent.run_verified(text,JSON.stringify(images),criteria);
                    record.history=JSON.parse(agent.export_history());
                },
            }});
            await goal('verify '+JSON.stringify(plan)+'\nMake a result.');
            await goal('done');
            if(!record.goal.done)throw new Error('Verified checkpoint did not finish the goal.');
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
