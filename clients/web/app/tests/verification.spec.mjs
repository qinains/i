import {test,expect} from './fixtures.mjs';

test('web goal survives reload without dispatch and requires explicit completion',async({page})=>{
    const calls=[];
    await page.route('**/mock/v1/chat/completions',route=>{
        calls.push(route.request().postDataJSON());
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content:'Goal response.'}}]}});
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
    await page.locator('#save-config').click();await page.locator('#close-settings').click();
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

test('one-shot browser verification withholds proposals, repairs once, and audits actual request sections',async({page})=>{
    const calls=[];
    await page.route('**/verify-fixture/**',async route=>{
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
            const goal=arg=>goalCommand(record,arg,{sessions:{save:async()=>{}},tasks:{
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
