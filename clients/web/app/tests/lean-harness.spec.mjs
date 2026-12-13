import {test, expect} from './fixtures.mjs';

test('browser meter rejects contradictory cache fields and prices writes separately',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const samples=[
        {prompt_cache_hit_tokens:10,prompt_cache_miss_tokens:100},
        {prompt_tokens_details:{cached_tokens:0}},
        {prompt_tokens_details:{cached_tokens:10,cache_write_tokens:20}}
    ];
    await page.route('**/cache-fixture/**',route=>route.fulfill({json:{
        choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}],
        usage:{prompt_tokens:100,completion_tokens:5,...samples.shift()}
    }}));
    const lanes=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js'),lanes=[];
        const agent=await BrowserAgent.create_workspace('default',event=>{
            if(event.type==='resources'&&event.data?.model.responses===1)lanes.push(event.data.model);
        },()=>false,()=>{},()=>{});
        try {
            agent.configure(JSON.stringify({base_url:location.origin+'/cache-fixture',model:'fixture',stream:false,
                resources:{rates:{fixture:{input:2,cached:1,output:4,cache_write:3}}}}));
            for (const prompt of ['Conflict','Zero','Write'])await agent.run(prompt);
            return lanes;
        }finally{await agent.close();agent.free();}
    });
    expect(lanes).toHaveLength(3);
    expect(lanes[0]).toMatchObject({cache_basis_points:null,cache_zero_reads:0,priced_responses:0});
    expect(lanes[1]).toMatchObject({cache_basis_points:0,cache_zero_reads:1,priced_responses:1});
    expect(lanes[2].cache_basis_points).toBe(1000);
    expect(lanes[2].estimated_usd).toBeCloseTo((70*2+10+20*3+5*4)/1e6,10);
});

test('browser reuses a reported one-image sample only for the identical image',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    await page.route('**/image-meter/**',route=>route.fulfill({json:{
        choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}],
        usage:{prompt_tokens:120,prompt_tokens_details:{cached_tokens:16,image_tokens:60},completion_tokens:5}
    }}));
    const {same,different}=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        let context,saved;
        const agent=await BrowserAgent.create_workspace('default',event=>{
            if(event.type==='resources'&&event.context)context=event.context;
        },()=>false,()=>{},snapshot=>{saved=snapshot;});
        const image=JSON.stringify(['data:image/png;base64,iVBORw0KGgo=']);
        const other=JSON.stringify(['data:image/png;base64,iVBORw0KGgoA']);
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/image-meter',model:'fixture',stream:false,
                context_budget:{context_window:48000,image_tokens:8192}}));
            await agent.run_message('Original.',image);
            const checkpoint=saved;
            await agent.run_message('Follow up.',image);
            const same=context.estimated_input_tokens;
            agent.import_context(JSON.stringify(checkpoint.history),JSON.stringify(checkpoint.context_folds));
            await agent.run_message('Follow up.',other);
            return {same,different:context.estimated_input_tokens};
        }finally{await agent.close();agent.free();}
    });
    expect(different-same).toBe(8192-60);
});

test('historical image detail changes only the outgoing projection',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/image-detail/**',async route=>{
        calls.push(route.request().postDataJSON());
        const args=[null,null,{action:'fold_image',id:'1:1'},{action:'unfold_image',id:'1:1',detail:'low'}][calls.length];
        const choice=args?{finish_reason:'tool_calls',message:{role:'assistant',content:null,tool_calls:[
            {id:'image'+calls.length,type:'function',function:{name:'context_history',arguments:JSON.stringify(args)}}
        ]}}:{finish_reason:'stop',message:{role:'assistant',content:'Done.'}};
        return route.fulfill({json:{choices:[choice]}});
    });
    const saved=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        let history;
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>true,()=>{},snapshot=>{history=snapshot.history;});
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/image-detail',model:'fixture',stream:false,
                context_budget:{context_window:48000,image_tokens:8192}}));
            await agent.run_message('Earlier image.',JSON.stringify(['data:image/png;base64,iVBORw0KGgo=']));
            await agent.run_message('Inspect the first image.', '[]');
            return history[1].content[1];
        }finally{await agent.close();agent.free();}
    });
    expect(calls).toHaveLength(4);
    expect(calls[2].messages[1].content[1].type).toBe('text');
    expect(saved).toEqual(calls[0].messages[1].content[1]);
    expect(saved.image_url.detail).toBeUndefined();
    expect(calls[3].messages[1].content[1].image_url).toEqual({...saved.image_url,detail:'low'});
});

test('browser direct connection calibrates restored matching prefixes but rejects changed input',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    await page.route('**/budget-prefix/**',route=>route.fulfill({json:{
        choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}],
        usage:{prompt_tokens:120,prompt_tokens_details:{cached_tokens:16},completion_tokens:5}
    }}));
    const sources=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js'),sources=[];
        let checkpoint;
        const agent=await BrowserAgent.create_workspace('default',event=>{
            if(event.type==='resources'&&!event.internal&&event.context?.source)sources.push(event.context.source);
        },()=>false,()=>{},state=>{checkpoint=state;});
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/budget-prefix',model:'fixture',stream:false,
                context_budget:{context_window:48000,image_tokens:8192}}));
            await agent.run('Original.');
            agent.import_context(JSON.stringify(checkpoint.history),JSON.stringify(checkpoint.context_folds));
            await agent.run('Follow up.');
            checkpoint.history[1].content='Edited old input.';
            agent.import_context(JSON.stringify(checkpoint.history),JSON.stringify(checkpoint.context_folds));
            await agent.run('Follow up after editing.');
            return sources;
        }finally{await agent.close();agent.free();}
    });
    expect(sources).toEqual(['estimate','estimate','usage+estimate','usage+estimate','estimate','estimate']);
});

test('browser summarizes once after hard pressure, retains the original history, and does not summarize the current turn',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/summary-budget/**',async route=>{
        const request=route.request().postDataJSON();calls.push(request);
        const text=calls.length===1?'Summarized evidence.':'Done.';
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content:text}}]}});
    });
    const saved=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        let last;
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>false,()=>{},snapshot=>{last=snapshot;});
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/summary-budget',model:'fixture',stream:false,max_tokens:2048,
                resources:{max_requests:2},context_budget:{context_window:23000}}));
            const history=[{role:'system',content:'rules'},{role:'user',content:'Earlier evidence. '+'x'.repeat(32000)},{role:'assistant',content:'Earlier answer.'}];
            agent.import_history(JSON.stringify(history));
            await agent.run('Current input.');
            agent.import_context(JSON.stringify(last.history),JSON.stringify(last.context_folds));
            await agent.run('Resume after restoring the saved projection.');
            return last;
        }finally{await agent.close();agent.free();}
    });
    expect(calls).toHaveLength(3);
    expect(calls[0].tools).toBeUndefined();
    expect(calls[0].max_tokens).toBe(1024);
    expect(JSON.stringify(calls[0])).not.toContain('Current input.');
    expect(calls[1].messages.at(-1).content).toBe('Current input.');
    expect(calls[1].messages[1].content).toContain('Summarized evidence.');
    expect(calls[2].messages[1].content).toContain('Summarized evidence.');
    expect(calls[2].messages.at(-1).content).toBe('Resume after restoring the saved projection.');
    expect(saved.history[1].content.length).toBeGreaterThan(32000);
    expect(saved.context_folds.prefix_summary.cut).toBe(3);
});

test('browser protects the current image, retries a typed rejection once, and keeps an unsent draft out of history',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/context-relief/**',async route=>{
        calls.push(route.request().postDataJSON());
        if(calls.length===2)return route.fulfill({status:400,json:{error:{code:'context_length_exceeded'}}});
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}]}});
    });
    const result=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js'),events=[],saved=[];
        const agent=await BrowserAgent.create_workspace('default',event=>events.push(event.type),()=>false,()=>{},snapshot=>saved.push(snapshot.history));
        const image=JSON.stringify(['data:image/png;base64,iVBORw0KGgo=']);
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/context-relief',model:'fixture',stream:false,
                context_budget:{context_window:48000,image_tokens:8192}}));
            await agent.run_message('Earlier caption.',image);
            await agent.run_message('Current caption.',image);
            const before=saved.length;
            let blocked=false;
            try{await agent.run_message('x'.repeat(54000),image);}catch(error){blocked=String(error).includes('context budget exhausted');}
            return {blocked,savedBefore:before,savedAfter:saved.length,events};
        }finally{await agent.close();agent.free();}
    });
    expect(result.blocked).toBe(true);
    expect(result.savedAfter).toBe(result.savedBefore);
    expect(result.events).toContain('draft_context_limit');
    expect(calls).toHaveLength(3);
    expect(calls[1].messages[1].content[1].type).toBe('image_url');
    expect(calls[2].messages[1].content[1].type).toBe('text');
    expect(calls[2].messages.at(-1).content[1].type).toBe('image_url');
});

test('tight browser output budget keeps an address and a usable continuation',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    let turns=0;
    const reply=(name,args)=>({choices:[{finish_reason:'tool_calls',message:{role:'assistant',tool_calls:[
        {id:name,type:'function',function:{name,arguments:JSON.stringify(args)}}],
    }}]});
    await page.route('**/tight-budget/**',async route=>{
        const body=route.request().postDataJSON(),last=body.messages.at(-1).content;
        if(turns++===0)return route.fulfill({json:reply('read',{files:[{path:'budget.txt'}]})});
        if(turns===2){
            const id=last.match(/^\[Tool output ([^:]+): use read_tool_output\]$/u)?.[1];
            expect(id).toBeTruthy();
            return route.fulfill({json:reply('read_tool_output',{id,limit:3072})});
        }
        const excerpt=JSON.parse(last);
        expect(new TextEncoder().encode(last).length).toBeLessThanOrEqual(80);
        expect(new TextEncoder().encode(excerpt.text).length).toBe(excerpt.next_offset);
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}]}});
    });
    await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js'),fs=await import('/platform.js');
        await fs.opfsWrite(await fs.opfsOpen(),'budget.txt',new TextEncoder().encode('证据'.repeat(500)));
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>false,()=>{},async()=>{});
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/tight-budget',model:'fixture',stream:false,
                context_budget:{context_window:32000,compact_ratio:0.01,tool_output_ratio:0.0025}}));
            await agent.run('Read the output.');
        }finally{await agent.close();agent.free();}
    });
    expect(turns).toBe(3);
});

test('browser budgets are model scoped and approval is checkpointed before an effect', async ({page}) => {
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const counts=new Map(),contexts=[];
    const tool=(name,args)=>({choices:[{finish_reason:'tool_calls',message:{role:'assistant',tool_calls:[
        {id:name,type:'function',function:{name,arguments:JSON.stringify(args)}}],
    }}]});
    await page.route('**/scoped-budget/**',async route=>{
        const body=route.request().postDataJSON();
        const n=counts.get(body.model)??0;counts.set(body.model,n+1);
        let reply;
        if(body.model==='known'&&n===0)reply=tool('write',{path:'denied.txt',content:'no'});
        else if(n===(body.model==='known'?1:0))reply=tool('runtime_status',{});
        else {
            contexts.push(JSON.parse(body.messages.at(-1).content).context);
            reply={choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}]};
        }
        await route.fulfill({json:reply});
    });
    const statuses=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        const statuses=[];
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>{statuses.push('prompt');return false;},()=>{},snapshot=>{
            const item=snapshot.journal?.calls?.find(item=>item.id==='write');
            if(item)statuses.push(item.status);
        });
        const base_url=location.origin+'/scoped-budget';
        const config={base_url,context_budget:{connections:{['direct:openai:'+base_url]:{known:32000}},
            compact_ratio:0.01,tool_output_ratio:0.1,fold_old_outputs:false,fold_old_replies:false},stream:false};
        try{
            agent.configure(JSON.stringify({...config,model:'known'}));await agent.run('Known window.');
            agent.configure(JSON.stringify({...config,model:'unknown'}));await agent.run('Unknown window.');
            agent.configure(JSON.stringify({...config,model:'known'}));
            let blocked=false;
            try{await agent.run('x'.repeat(40000));}catch(error){blocked=String(error).includes('context budget exhausted');}
            if(!blocked)throw new Error('Hard context limit did not block the request.');
            return statuses;
        }finally{await agent.close();agent.free();}
    });
    expect(statuses).toEqual(['pending','waiting_approval','prompt','finished']);
    expect(contexts[0]).toMatchObject({window:32000,fits:true,state:'fold_threshold',window_source:'configured'});
    expect(contexts[1]).toMatchObject({window:null,fits:null,source:'unknown_context_window'});
    expect(counts.get('known')).toBe(3);
});

test('browser harness pages task-local output and reports only actual capabilities', async ({page}) => {
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    let id;
    const calls = [];
    const tool = (id, name, args) => ({choices:[{finish_reason:'tool_calls',message:{
        role:'assistant',content:null,tool_calls:[{id,type:'function',function:{name,arguments:JSON.stringify(args)}}],
    }}],usage:{prompt_tokens:100,completion_tokens:10,prompt_tokens_details:{cached_tokens:25}}});
    const done = {choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}]};
    await page.route('**/lean-model/**', async route => {
        const body = route.request().postDataJSON();
        const index = calls.push(body) - 1;
        const last = body.messages.at(-1);
        let reply;
        if (index === 0) {
            reply = tool('read', 'read', {files:[{path:'large-output.txt'}]});
        } else if (index === 1) {
            id = last.content.match(/\[Tool output ([^:]+):/u)?.[1];
            expect(id, last.content.slice(0, 200)).toBeTruthy();
            expect(last.content).not.toContain('middle marker');
            reply = tool('page', 'read_tool_output', {id,offset:1024});
        } else if (index === 2) {
            expect(JSON.parse(last.content).text).toContain('middle marker');
            reply = tool('status', 'runtime_status', {});
        } else if (index === 3) {
            expect(JSON.parse(last.content)).toMatchObject({
                runtime:'browser-wasm',os:null,shell:null,native_processes:false,context:null,
                task_usage:{responses:3,input:{tokens:300},cache_hit:{basis_points:2500,paired_responses:3}},
            });
            reply = tool('fold', 'context_history', {action:'fold',batch:2,note:'Read the fixture.'});
        } else if (index === 4) {
            expect(body.messages[3].content).toContain('[Folded tool batch 2;');
            expect(body.messages[3].content).not.toContain('x'.repeat(100));
            reply = tool('unfold', 'context_history', {action:'unfold',batch:2});
        } else if (index === 5) {
            expect(body.messages[3].content).toContain('x'.repeat(100));
            reply = done;
        } else if (index === 6) {
            reply = tool('expired', 'read_tool_output', {id});
        } else {
            expect(last.content).toContain('output unavailable in this task');
            reply = done;
        }
        await route.fulfill({json:reply});
    });
    const {approvals, phases} = await page.evaluate(async () => {
        const {BrowserAgent} = await import('/pkg/i.js');
        const fs = await import('/platform.js');
        const text = 'x'.repeat(1490) + 'middle marker' + 'x'.repeat(4000);
        await fs.opfsWrite(await fs.opfsOpen(), 'large-output.txt', new TextEncoder().encode(text));
        let approvals = 0;
        const phases = [];
        const agent = await BrowserAgent.create_workspace('default', event => {
            if (event.type === 'lifecycle') phases.push(event.phase);
        }, () => { approvals++; return false; }, () => {}, async () => {});
        try {
            agent.configure(JSON.stringify({base_url:`${location.origin}/lean-model`,model:'fixture',stream:false}));
            agent.set_system_prompt('Custom task rules.');
            await agent.run('Read the output.');
            await agent.run('Check expiration from the prior task.');
            return {approvals, phases};
        } finally {
            await agent.close();
            agent.free();
        }
    });
    expect(approvals).toBe(0);
    expect(phases.slice(-8)).toEqual([
        'turn.started','model.requested','model.completed','tool.started','tool.completed',
        'model.requested','model.completed','turn.completed',
    ]);
    expect(calls).toHaveLength(8);
    expect(calls[0].messages[0].content).toContain('Custom task rules.\nExecution: browser-wasm.');
    expect(calls[0].tools.map(tool => tool.function.name)).toEqual(expect.arrayContaining(['runtime_status','read_tool_output']));
    expect(calls[0].tools.map(tool => tool.function.name)).not.toContain('shell');
});
