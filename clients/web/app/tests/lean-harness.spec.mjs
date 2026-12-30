import {test, expect} from './fixtures.mjs';
import {rates,samples,verifyMeter} from '../../../../tests/fixtures/provider-meter.mjs';
import {trackedReads} from '../../../../tests/fixtures/tracked-reads.mjs';

test('browser loads file schemas on demand and restores disclosure only for the same history',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/file-discovery/**',route=>{
        calls.push(route.request().postDataJSON().tools);
        const first=calls.length===1;
        const message=first?{role:'assistant',content:null,tool_calls:[{id:'load',type:'function',
            function:{name:'runtime_status',arguments:'{"file_tools":true}'}}]}:{role:'assistant',content:'Done.'};
        return route.fulfill({json:{choices:[{finish_reason:first?'tool_calls':'stop',message}]}});
    });
    await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>true,()=>{},()=>{});
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/file-discovery',model:'fixture',stream:false}));
            await agent.run('Load');
            await agent.run('Same session');
            agent.new_session();
            await agent.run('Independent');
        }finally{await agent.close();agent.free();}
    });
    expect(calls.map(tools=>tools.some(t=>t.function.name==='search'))).toEqual([false,true,true,false]);
    expect(calls.flat().map(t=>t.function.name)).not.toContain('shell');
    expect(calls[1].slice(0,calls[0].length)).toEqual(calls[0]);
    expect(calls[2]).toEqual(calls[1]);
    expect(calls[3]).toEqual(calls[0]);
});

for(const rejected of [false,'invalid_request_error','context_length_exceeded']) test(`virtual working history survives reload only after acceptance (${rejected})`,async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/working-edit/**',async route=>{
        calls.push(route.request().postDataJSON());
        if(calls.length===1) return route.fulfill({json:{choices:[{finish_reason:'tool_calls',message:{
            role:'assistant',content:null,tool_calls:[{id:'edit01',type:'function',function:{name:'context_history',
                arguments:JSON.stringify(rejected?{action:'edit',end:3,items:[{text:'Condensed evidence.'}]}:
                    {action:'edit',end:3,format:'chat',items:[{role:'assistant',content:'Condensed evidence.'}]})}}]
        }}]}});
        if(rejected&&calls.length===2) return route.fulfill({status:400,json:{error:{type:'invalid_request_error',code:rejected,param:'messages[1].content',message:'missing field PRIVATE_PAYLOAD'}}});
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}]}});
    });
    const checkpoint=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        const {historyCheckpoint}=await import('/state/history-checkpoint.js');
        let saved;
        const record={},frames=[];
        const commit=historyCheckpoint(record,state=>{saved={...state,history:record.history};});
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>true,()=>{},state=>{
            frames.push({full:Array.isArray(state.history),added:state.history_append?.length,journal:!!state.journal});
            return commit(state);
        });
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/working-edit',model:'fixture',stream:false}));
            agent.import_context(JSON.stringify([{role:'system',content:'Fixture'},{role:'user',content:'Original source.'},{role:'assistant',content:'Original answer.'}]),'{}');
            await agent.run('Current request.');
            const checkpoint={...saved,frames:frames.slice()};
            agent.new_session();
            agent.import_context(JSON.stringify(saved.history),JSON.stringify(saved.context_folds));
            await agent.run('Next request.');
            return checkpoint;
        }finally{await agent.close();agent.free();}
    });
    expect(calls).toHaveLength(rejected?4:3);
    expect(calls[1].messages[1].content).toBe('Condensed evidence.');
    expect(calls[1].messages[2].content).toBe('Current request.');
    expect(calls[1].messages[4].tool_call_id).toBe('edit01');
    expect(JSON.parse(calls[1].messages[4].content).edit).toMatchObject({
        items_before:2,items_after:1,removed:2,added:1,images_before:0,images_after:0
    });
    expect(checkpoint.frames[0].full).toBe(true);
    expect(checkpoint.frames.slice(1).every(frame=>!frame.full)).toBe(true);
    expect(checkpoint.frames.some(frame=>frame.journal&&frame.added===0)).toBe(true);
    expect(checkpoint.frames.some(frame=>!frame.journal&&frame.added===2)).toBe(true);
    expect(checkpoint.history[1].content).toBe('Original source.');
    expect(Boolean(checkpoint.context_folds.working_edit)).toBe(!rejected);
    expect(calls.at(-1).messages[1].content).toBe(rejected?'Original source.':'Condensed evidence.');
    if(rejected) expect(JSON.stringify(calls[2])).toContain('rejected your transcript edit');
    if(rejected==='invalid_request_error'){
        expect(JSON.stringify(calls[2])).toContain('HTTP 400 at messages[1]: missing required field');
        expect(JSON.stringify(calls[2])).not.toContain('PRIVATE_PAYLOAD');
    }
});

test('reply seal rechecks input during the final checkpoint and closes before publication',async({page})=>{
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/reply-seal/**',route=>{
        calls.push(route.request().postDataJSON());
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',
            content:calls.length===1?'Obsolete proposal.':'Replanned.'}}]}});
    });
    const observed=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        let turn,accepted;
        const replies=[],late=[];
        const agent=await BrowserAgent.create_workspace('default',event=>{
            if(event.type==='live_input')turn=event.turn;
            if(event.type==='assistant'){
                replies.push(event.text);
                late.push(agent.inject_input(turn,'Too late.',true),agent.notify_goal('Session goal: too late'));
            }
        },()=>false,()=>{},async snapshot=>{
            if(snapshot.history.at(-1)?.content==='Obsolete proposal.'){
                await Promise.resolve();
                accepted=agent.inject_input(turn,'New instructions.',true,Promise.resolve('receipt'));
            }
        });
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/reply-seal',model:'fixture',stream:false}));
            await agent.run('Current request.');
            return {replies,late,accepted,history:agent.export_history()};
        }finally{await agent.close();agent.free();}
    });
    expect(observed.accepted).toBe(true);
    expect(observed.replies).toEqual(['Replanned.']);
    expect(observed.late).toEqual([false,false]);
    expect(observed.history).not.toContain('Obsolete proposal.');
    expect(calls).toHaveLength(2);
    expect(calls[1].messages.at(-1).content).toBe('New instructions.');
    expect(JSON.stringify(calls[1])).not.toContain('Obsolete proposal.');
});

test('a late steering message replaces the stale retry after a rejected working edit',async({page})=>{
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/working-retry/**',async route=>{
        calls.push(route.request().postDataJSON());
        if(calls.length===1)return route.fulfill({json:{choices:[{finish_reason:'tool_calls',message:{
            role:'assistant',content:null,tool_calls:[{id:'edit01',type:'function',function:{name:'context_history',
                arguments:JSON.stringify({action:'edit',end:3,items:[{text:'Rejected edit.'}]})}}]
        }}]}});
        if(calls.length===2){
            expect(await page.evaluate(()=>window.steer())).toBe(true);
            return route.fulfill({status:400,json:{error:{type:'invalid_request_error',code:'invalid_request_error',
                param:'messages[1].content',message:'missing field'}}});
        }
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}]}});
    });
    await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        let turn;
        const agent=await BrowserAgent.create_workspace('default',event=>{
            if(event.type==='live_input')turn=event.turn;
        },()=>true,()=>{},()=>{});
        window.steer=()=>agent.inject_input(turn,'Updated request.',true,Promise.resolve('receipt'));
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/working-retry',model:'fixture',stream:false}));
            agent.import_context(JSON.stringify([{role:'system',content:'Fixture'},{role:'user',content:'Original source.'},
                {role:'assistant',content:'Original answer.'}]),'{}');
            await agent.run('Current request.');
        }finally{delete window.steer;await agent.close();agent.free();}
    });
    expect(calls).toHaveLength(3);
    expect(calls[1].messages[1].content).toBe('Rejected edit.');
    expect(calls[2].messages.filter(row=>row.role==='user'&&row.content==='Updated request.')).toHaveLength(1);
    expect(calls[2].messages.at(-1).content).toContain('rejected your transcript edit');
    expect(calls[2].messages[1].content).toBe('Original source.');
});

test('tracked reads send deltas only inside their original task',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const {task,reply}=trackedReads();
    let calls=0;
    await page.route('**/tracked-read/**',route=>route.fulfill({json:reply(route.request().postDataJSON(),calls++)}));
    await page.evaluate(async task=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>true,()=>{},()=>{});
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/tracked-read',model:'fixture',stream:false}));
            for(const [path,text] of Object.entries(task.files)) await agent.upload(path,new TextEncoder().encode(text));
            await agent.run(task.text);
            await agent.run(task.text);
        }finally{await agent.close();agent.free();}
    },task);
    expect(calls).toBe(7);
});

test('browser drops a refusal even with a valid tool call',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    let calls=0;
    await page.route('**/decline/**',route=>{
        calls++;
        if(calls>1) return route.abort();
        return route.fulfill({json:{choices:[{finish_reason:'tool_calls',message:{
            role:'assistant',content:null,refusal:'PRIVATE_REFUSAL',
            tool_calls:[{id:'refused01',type:'function',function:{name:'runtime_status',arguments:'{}'}}]
        }}]}});
    });
    const result=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js'),saved=[];
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>false,()=>{},snapshot=>saved.push(snapshot.history));
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/decline',model:'fixture',stream:false}));
            await agent.run('Check status');
            return {failed:false};
        }catch(error){return {failed:true,history:JSON.stringify(saved)};}
        finally{await agent.close();agent.free();}
    });
    expect(result.failed).toBe(true);
    expect(result.history).not.toMatch(/PRIVATE_REFUSAL|refused01/);
    expect(calls).toBe(1);
});

test('browser reports request phase without replaying unknown, rejected or partial responses',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const cases=[
        [null,'model_submission_unknown'],
        [{status:400,json:{error:{code:'bad_parameter'}}},'provider_http_error'],
        [{status:200,body:'{'},'provider_invalid_response'],
        [{status:200,contentType:'text/event-stream',body:'data: {\n\n'},'provider_invalid_response'],
    ];
    for(const [response,kind] of cases){
        let calls=0;
        await page.route('**/phase/**',route=>{
            calls++;
            return response?route.fulfill(response):route.abort();
        });
        const message=await page.evaluate(async stream=>{
            const {BrowserAgent}=await import('/pkg/i.js');
            const agent=await BrowserAgent.create_workspace('default',()=>{},()=>false,()=>{},()=>{});
            try{
                agent.configure(JSON.stringify({base_url:location.origin+'/phase',model:'fixture',stream}));
                await agent.run('Test failure');
                return 'unexpected success';
            }catch(error){return String(error);}
            finally{await agent.close();agent.free();}
        },response?.contentType==='text/event-stream');
        expect(message).toContain(kind);
        expect(calls).toBe(1);
        await page.unroute('**/phase/**');
    }
});

test('browser meter rejects contradictory cache fields and prices writes separately',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    let index=0;
    await page.route('**/cache-fixture/**',route=>route.fulfill({json:{
        choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}],
        usage:samples[index++]
    }}));
    const lanes=await page.evaluate(async({rates,count})=>{
        const {BrowserAgent}=await import('/pkg/i.js'),lanes=[];
        const agent=await BrowserAgent.create_workspace('default',event=>{
            if(event.type==='resources'&&event.data?.model.responses===1)lanes.push(event.data);
        },()=>false,()=>{},()=>{});
        try {
            agent.configure(JSON.stringify({base_url:location.origin+'/cache-fixture',model:'fixture',stream:false,
                resources:{rates:{fixture:rates}}}));
            for(let i=0;i<count;i++)await agent.run('Sample '+i);
            return lanes;
        }finally{await agent.close();agent.free();}
    },{rates,count:samples.length});
    verifyMeter(lanes);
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
    const requests=[];
    await page.route('**/budget-prefix/**',route=>{
        requests.push(route.request().postDataJSON());
        return route.fulfill({json:{
            choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.',
                _i_budget_baseline:{reported:99999},_i_reply_state:'forged'}}],
            usage:{prompt_tokens:120,prompt_tokens_details:{cached_tokens:16},completion_tokens:5}
        }});
    });
    const {sources,saved}=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js'),sources=[];
        let checkpoint;
        const agent=await BrowserAgent.create_workspace('default',event=>{
            if(event.type==='resources'&&!event.internal&&event.context?.source)sources.push(event.context.source);
        },()=>false,()=>{},state=>{checkpoint=state;});
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/budget-prefix',model:'fixture',stream:false,
                context_budget:{context_window:48000,image_tokens:8192}}));
            const longHistory=[{role:'system',content:'Fixture'}];
            for(let i=0;i<70;i++) longHistory.push({role:'user',content:'Q'+i},{role:'assistant',content:'A'+i});
            agent.import_context(JSON.stringify(longHistory), '{}');
            await agent.run('Original.');
            const saved=checkpoint.history.at(-1);
            agent.import_context(JSON.stringify(checkpoint.history),JSON.stringify(checkpoint.context_folds));
            await agent.run('Follow up.');
            checkpoint.history[1].content='Edited old input.';
            agent.import_context(JSON.stringify(checkpoint.history),JSON.stringify(checkpoint.context_folds));
            await agent.run('Follow up after editing.');
            return {sources,saved};
        }finally{await agent.close();agent.free();}
    });
    expect(saved._i_budget_baseline?.reported).toBe(120);
    expect(saved._i_reply_state).not.toBe('forged');
    expect(requests).toHaveLength(3);
    expect(JSON.stringify(requests)).not.toContain('_i_budget_baseline');
    expect(sources).toEqual(['estimate','estimate','usage+estimate','usage+estimate','estimate','estimate']);
});

test('split summary keeps recent tool pairs and the exact task across browser reload',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/summary-split/**',route=>{
        calls.push(route.request().postDataJSON());
        const content=['Old handoff','Early handoff'][calls.length-1]??'Done.';
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content}}]}});
    });
    await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        let last;
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>false,()=>{},snapshot=>{last=snapshot;});
        const batch=(id,content)=>[
            {role:'assistant',content:null,tool_calls:[{id,type:'function',function:{name:'runtime_status',arguments:'{}'}}]},
            {role:'tool',tool_call_id:id,content},
        ];
        try {
            const config={base_url:location.origin+'/summary-split',model:'fixture',stream:false,max_tokens:2048,
                resources:{max_requests:3},context_budget:{context_window:120000,compaction:{strategy:'hybrid',enabled:true,threshold_tokens:5000,keep_recent_tokens:200,summary_model:'small-handoff'}}};
            agent.configure(JSON.stringify(config));
            agent.import_history(JSON.stringify([{role:'system',content:'rules'},{role:'user',content:'Earlier evidence. '+'x'.repeat(22000)},
                {role:'assistant',content:'Earlier answer.'},{role:'user',content:'Exact goal'},
                ...batch('one','Early result '+'y'.repeat(12000)),...batch('two','Recent result '+'z'.repeat(2048)),
                {role:'assistant',content:'Previous answer'}]));
            await agent.run('Continue');
            agent.new_session();
            agent.configure(JSON.stringify({...config,context_budget:{context_window:120000,auto_summary:false}}));
            agent.import_context(JSON.stringify(last.history),JSON.stringify(last.context_folds));
            await agent.run('Resume');
        } finally {await agent.close();agent.free();}
    });
    expect(calls).toHaveLength(4);
    expect(calls.map(c=>c.model)).toEqual(['small-handoff','small-handoff','fixture','fixture']);
    expect(JSON.stringify(calls[0])).not.toContain('Early result');
    expect(JSON.stringify(calls[1])).toContain('Early result');
    expect(JSON.stringify(calls[1])).not.toContain('Recent result');
    for (const request of calls.slice(2)) {
        expect(request.messages[1].content).toContain('Early handoff');
        expect(request.messages[2].content).toBe('Exact goal');
        expect(request.messages[3].tool_calls[0].id).toBe('two');
        expect(request.messages[4].tool_call_id).toBe('two');
    }
});

test('model-managed leaves fitting evidence alone even past a soft summary threshold',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/manual-context/**',route=>{
        calls.push(route.request().postDataJSON());
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}]}});
    });
    await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>false,()=>{},()=>{});
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/manual-context',model:'fixture',stream:false,
                max_tokens:2048,context_budget:{context_window:120000,compaction:{strategy:'model-managed',threshold_tokens:5000}}}));
            agent.import_history(JSON.stringify([{role:'system',content:'rules'},{role:'user',content:'x'.repeat(32000)},
                {role:'assistant',content:'Previous answer.'}]));
            await agent.run('Continue');
        }finally{await agent.close();agent.free();}
    });
    expect(calls).toHaveLength(1);
    expect(calls[0].messages[1].content).toBe('x'.repeat(32000));
});

test('switching to a smaller window reserves the last request for continuation',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/switched/**',route=>{
        calls.push(route.request().postDataJSON());
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content:'Done.'}}]}});
    });
    await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>false,()=>{},()=>{});
        const configure=(model,context_window)=>agent.configure(JSON.stringify({base_url:location.origin+'/switched',
            model,stream:false,max_tokens:2048,resources:{max_requests:1},context_budget:{context_window}}));
        try{
            configure('large',120000);
            agent.import_history(JSON.stringify([{role:'system',content:'rules'},{role:'user',content:'old '+'x'.repeat(32000)},
                {role:'assistant',content:'Previous answer.'}]));
            configure('small',23000);
            await agent.run('Keep this intact.');
        }finally{await agent.close();agent.free();}
    });
    expect(calls).toHaveLength(1);
    expect(calls[0].model).toBe('small');
    expect(calls[0].messages[1].content).toContain('Local excerpts only');
    expect(calls[0].messages.at(-1).content).toBe('Keep this intact.');
});

for(const status of [200,503,400,401,429]) test(`browser summarizes once under pressure, preserves originals and protects current input (HTTP ${status})`,async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/summary-budget/**',async route=>{
        const request=route.request().postDataJSON();calls.push(request);
        if(calls.length===1&&status!==200)
            return route.fulfill({status,json:{error:{code:status===400?'context_length_exceeded':'other'}}});
        const text=calls.length===1?'Summarized evidence.':'Done.';
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content:text}}]}});
    });
    const saved=await page.evaluate(async stop=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        let last;
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>false,()=>{},snapshot=>{last=snapshot;});
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/summary-budget',model:'fixture',stream:false,max_tokens:2048,
                resources:{max_requests:2},context_budget:{context_window:23000}}));
            const history=[{role:'system',content:'rules'},{role:'user',content:'Earlier evidence. '+'x'.repeat(32000)},{role:'assistant',content:'Earlier answer.'}];
            agent.import_history(JSON.stringify(history));
            try{await agent.run('Current input.');}
            catch(error){if(stop)return String(error);throw error;}
            agent.import_context(JSON.stringify(last.history),JSON.stringify(last.context_folds));
            await agent.run('Resume after restoring the saved projection.');
            return last;
        }finally{await agent.close();agent.free();}
    },status===401||status===429);
    if(status===401||status===429){
        expect(calls).toHaveLength(1);
        expect(String(saved)).toMatch(/context|budget/i);
        return;
    }
    expect(calls).toHaveLength(3);
    expect(calls[0].tools).toBeUndefined();
    expect(calls[0].max_tokens).toBe(1024);
    expect(JSON.stringify(calls[0])).not.toContain('Current input.');
    expect(calls[1].messages.at(-1).content).toBe('Current input.');
    const marker=status===200?'Summarized evidence.':'Local excerpts only';
    expect(calls[1].messages[1].content).toContain(marker);
    expect(calls[2].messages[1].content).toContain(marker);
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

test('oversized browser input uses tool-free segments and preserves the exact saved task',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const calls=[];
    await page.route('**/draft-segments/**',route=>{
        const body=route.request().postDataJSON();
        calls.push(body);
        const content=body.model==='summary'?'note-'+calls.length:'Done.';
        return route.fulfill({json:{choices:[{finish_reason:'stop',message:{role:'assistant',content}}]}});
    });
    const original=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        const agent=await BrowserAgent.create_workspace('default',()=>{},()=>false,()=>{},()=>{});
        const task='First marker '+'文'.repeat(14000)+' Last marker';
        try{
            agent.configure(JSON.stringify({base_url:location.origin+'/draft-segments',model:'fixture',stream:false,
                max_tokens:2048,context_budget:{context_window:32000,compaction:{summary_model:'summary'}}}));
            await agent.run(task);
            return JSON.parse(agent.export_history()).some(m=>m.role==='user'&&m.content===task);
        }finally{await agent.close();agent.free();}
    });
    expect(original).toBe(true);
    expect(calls.length).toBeGreaterThanOrEqual(3);
    expect(calls.length).toBeLessThanOrEqual(9);
    for(const body of calls.slice(0,-1)){
        expect(body.model).toBe('summary');
        expect(body.tools??[]).toHaveLength(0);
    }
    expect(calls.at(-1).model).toBe('fixture');
    const submitted=JSON.stringify(calls.at(-1).messages);
    for(const marker of ['First marker','Last marker','note-1','note-2'])expect(submitted).toContain(marker);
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
        else if(n===(body.model==='known'?1:0))reply=tool('runtime_status',body.model==='known'?{meter:false}:{});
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
            compact_ratio:0.01,auto_summary:false,tool_output_ratio:0.1,fold_old_outputs:false,fold_old_replies:false},stream:false};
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
        const afterTools = index !== 0 && index !== 7;
        const notes = body.messages.filter(m => typeof m.content === 'string' && m.content.includes('[meter step '));
        expect(notes).toHaveLength(afterTools ? 1 : 0);
        if (afterTools) expect(body.messages.at(-1).content).toContain('last cache 25.00%');
        const last = body.messages.at(afterTools ? -2 : -1);
        if (afterTools) expect(last.role).toBe('tool');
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
            const status=JSON.parse(last.content);
            expect(status).toMatchObject({
                runtime:'browser-wasm',os:null,shell:null,native_processes:false,context:null,
                task_usage:{responses:3,input:{tokens:300},cached_input:{tokens:75},output:{tokens:30},
                    cache_hit:{basis_points:2500,paired_responses:3},
                    resources:{requests:3,request_limit:10,remaining_requests:7,unpriced_requests:3}},
            });
            expect(status.task_usage.resources).not.toHaveProperty('prefix');
            expect(status.task_usage.resources).not.toHaveProperty('model');
            expect(last.content.length).toBeLessThan(1100);
            reply = tool('fold', 'context_history', {action:'fold',batch:2,note:'Read the fixture.'});
        } else if (index === 4) {
            expect(body.messages[3].content).toContain('[Folded tool batch 2;');
            expect(body.messages[3].content).not.toContain('x'.repeat(100));
            reply = tool('unfold', 'context_history', {action:'unfold',batch:2});
        } else if (index === 5) {
            expect(body.messages[3].content).toContain('x'.repeat(100));
            reply = tool('search', 'context_history', {action:'search_outputs',id,query:'middle marker'});
        } else if (index === 6) {
            const found=JSON.parse(last.content);
            expect(found.matches).toHaveLength(1);
            expect(found.matches[0].preview).toContain('middle marker');
            expect(found.next_offset).toBeNull();
            reply = done;
        } else if (index === 7) {
            reply = tool('expired', 'read_tool_output', {id});
        } else {
            expect(last.content).toContain('output unavailable in this task');
            reply = done;
        }
        await route.fulfill({json:reply});
    });
    const {approvals, phases, folds} = await page.evaluate(async () => {
        const {BrowserAgent} = await import('/pkg/i.js');
        const fs = await import('/platform.js');
        const text = 'x'.repeat(1490) + 'middle marker' + 'x'.repeat(4000);
        await fs.opfsWrite(await fs.opfsOpen(), 'large-output.txt', new TextEncoder().encode(text));
        let approvals = 0;
        let folds;
        const phases = [];
        const agent = await BrowserAgent.create_workspace('default', event => {
            if (event.type === 'resources' && event.data?.fold_stats) folds = event.data.fold_stats;
            if (event.type === 'lifecycle') phases.push(event.phase);
        }, () => { approvals++; return false; }, () => {}, async () => {});
        try {
            agent.configure(JSON.stringify({base_url:`${location.origin}/lean-model`,model:'fixture',stream:false,
                resources:{max_requests:10}}));
            agent.set_system_prompt('Custom task rules.');
            await agent.run('Read the output.');
            await agent.run('Check expiration from the prior task.');
            return {approvals, phases, folds};
        } finally {
            await agent.close();
            agent.free();
        }
    });
    expect(folds).toMatchObject({changes:2, measured:2, paired_cache_reads:2, observed_read_decrease:0});
    expect(folds.estimated_reduced).toBeGreaterThan(0);
    expect(folds.estimated_restored).toBe(folds.estimated_reduced);
    expect(approvals).toBe(0);
    expect(phases.slice(-8)).toEqual([
        'turn.started','model.requested','model.completed','tool.started','tool.completed',
        'model.requested','model.completed','turn.completed',
    ]);
    expect(calls).toHaveLength(9);
    expect(calls[0].messages[0].content).toContain('Custom task rules.\nExecution: browser-wasm.');
    expect(calls[0].tools.map(tool => tool.function.name)).toEqual(expect.arrayContaining(['runtime_status','read_tool_output']));
    expect(calls[0].tools.map(tool => tool.function.name)).not.toContain('shell');
});
