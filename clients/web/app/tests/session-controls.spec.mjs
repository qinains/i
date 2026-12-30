import {test,expect} from './fixtures.mjs';

test('tool batches have nested previews with arguments, results and a real edit diff',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const bodies=[];
    const call=(id,name,args)=>({id,type:'function',function:{name,arguments:JSON.stringify(args)}});
    await page.route('**/tool-details-model/**',async route=>{
        bodies.push(route.request().postDataJSON());
        const reply=bodies.length===1?{finish_reason:'tool_calls',message:{role:'assistant',tool_calls:[
            call('new','write',{path:'notes.txt',content:'first\nBEFORE\nlast\n'}),
            call('change','edit',{path:'notes.txt',edits:[{old:'BEFORE',new:'AFTER'}]})
        ]}}:{finish_reason:'stop',message:{role:'assistant',content:'Finished edits.'}};
        await route.fulfill({json:{choices:[reply]}});
    });
    await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill(new URL('/tool-details-model/v1',page.url()).href);
    await page.locator('#model').fill('fixture');
    await page.locator('#stream').uncheck();
    await page.locator('#save-config').click();
    await page.locator('#close-settings').click();
    await page.locator('#input').fill('Update the notes.');
    await page.locator('#input').press('Enter');
    await expect(page.locator('#approval-description')).toContainText('TOOL write');
    const oldButtons=await page.locator('#approval-panel button').elementHandles();
    await page.locator('#approve').click();
    await expect(page.locator('#approval-description')).toContainText('TOOL edit');
    for(const button of oldButtons)await button.evaluate(node=>node.click());
    await expect(page.locator('#approval-panel')).toBeVisible();
    expect(bodies).toHaveLength(1);
    await expect(page.locator('.tool-diff').filter({hasText:'[preview]'}).locator('.diff-add')).toContainText('AFTER');
    await page.locator('#approve').click();
    await expect(page.locator('#output')).toContainText('Finished edits.');
    expect(JSON.stringify(bodies)).not.toContain('_i_admission_id');
    const group=page.locator('.tool-group');
    await expect(group.locator(':scope > summary')).toContainText('2 tool calls');
    await expect(group.locator(':scope > summary')).toContainText('Step 1');
    await expect(group).toHaveAttribute('open','');
    const edit=group.locator('.tool-entry').filter({hasText:'edit · notes.txt'});
    await expect(edit.locator('.diff-add')).toBeVisible();
    await edit.locator('summary').click();
    await expect(edit.locator('.diff-add')).toBeHidden();
    await edit.locator('summary').click();
    await expect(edit.locator('.diff-remove')).toContainText('BEFORE');
    await expect(edit.locator('.diff-add')).toContainText('AFTER');
    await expect(edit.locator('.diff-add .tool-diff-line').last()).toHaveText('2');
    await expect(edit.locator('pre').first()).toContainText('"old": "BEFORE"');
    await expect(edit.locator('pre').last()).toContainText('Edited');
    const wire=bodies[1].messages.filter(message=>message.role==='tool');
    expect(wire).toHaveLength(2);
    expect(wire[1].content).toContain('Edited');
    expect(wire[1].content).not.toContain('BEFORE');
    await expect(page.locator('#status')).toHaveText('Ready');
    const summary=page.locator('#output .turn-changes');
    await summary.getByRole('button',{name:'Changes · 1'}).click();
    const preview=page.locator('dialog.rewind-review');
    await expect(preview.locator('h1')).toHaveText(/^\/rewind turn-[a-f0-9]{32}-2$/u);
    await expect(preview.locator('pre')).toContainText('+++ /dev/null');
    await expect(preview.locator('pre')).toContainText('-AFTER');
    await page.keyboard.press('Escape');
    await summary.getByRole('button',{name:'notes.txt'}).click();
    await expect(preview.locator('pre')).toContainText('+BEFORE');
    await preview.getByRole('button',{name:'Close'}).click();
    await expect(page.locator('#output')).not.toContainText('+++ /dev/null');
    await page.locator('#input').fill('/events approval');
    await page.locator('#input').press('Enter');
    await expect(page.locator('#output')).toContainText('approval_granted');
    const meter=page.locator('#resource-meter');
    await expect(meter).toContainText('fixture · unverified · 2 tools finished · cost unknown');
    await page.reload();
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(meter).toContainText('fixture · unverified · 2 tools finished · cost unknown');
    expect(bodies).toHaveLength(2);
    await page.locator('#input').fill('/fork');
    await page.locator('#input').press('Enter');
    await expect(page.locator('#output')).toContainText('Session forked.');
    await page.reload();
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(page.locator('#output')).toContainText('Session forked.');
    await expect(page.locator('#output')).toContainText('Finished edits.');
    expect(bodies).toHaveLength(2);
});

test('a model question waits independently of approval; jobs and export are local',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const requests=[];
    await page.route('**/question-model/**',async route=>{
        requests.push(route.request().postDataJSON());
        const spec=requests.length===5?{question:'Which city?'}:{question:'Which route?',options:['Short','Scenic']};
        const response=requests.at(-1).messages.at(-1).role!=='tool'
            ?{finish_reason:'tool_calls',message:{role:'assistant',tool_calls:[{id:'ask',type:'function',
                function:{name:'ask_user',arguments:JSON.stringify(spec)}}]}}
            :{finish_reason:'stop',message:{role:'assistant',content:'Route chosen.'}};
        await route.fulfill({json:{choices:[response]}});
    });
    await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill(new URL('/question-model/v1',page.url()).href);
    await page.locator('#model').fill('fixture');
    await page.locator('#stream').uncheck();
    await page.locator('#save-config').click();
    await page.locator('#close-settings').click();
    await page.locator('#btn-new-session').click();
    await expect(page.getByRole('tab')).toHaveCount(2);
    const submit=async text=>{await page.locator('#input').fill(text);await page.locator('#input').press('Enter');};
    await submit('Pick the route.');
    await expect(page.locator('#question-panel')).toBeVisible();
    await expect(page.locator('.question-alert')).toHaveText('!');
    await expect(page.locator('#approval-panel')).toBeHidden();
    await submit('/jobs');
    await expect(page.locator('#output')).toContainText('Waiting for your answer');
    expect(requests).toHaveLength(1);
    await page.locator('#question-custom').fill('Custom route');
    await page.locator('#question-answer button').click();
    await expect(page.locator('#output')).toContainText('Route chosen.');
    await expect(page.locator('#status')).toHaveText('Ready');
    expect(JSON.parse(requests[1].messages.at(-1).content)).toEqual({answer:'Custom route'});
    await submit('/export preview');
    await expect(page.locator('#session-export')).toBeVisible();
    await expect(page.locator('#session-export-text')).toContainText('Pick the route.');
    await expect(page.locator('#session-export-text')).not.toContainText('Custom route');
    await page.locator('#session-export').getByRole('button',{name:'Close'}).click();
    await submit('Pick with details.');
    const custom=page.locator('#question-custom');
    await custom.fill('汉'.repeat(700));
    await page.locator('#question-options button').first().click();
    await expect(custom).toBeFocused();
    expect(requests).toHaveLength(3);
    await custom.fill('avoid traffic');
    await page.getByRole('tab').first().click();
    await expect(page.locator('#question-panel')).toBeHidden();
    await expect(custom).toHaveValue('');
    await page.getByRole('tab').filter({has:page.locator('.question-alert')}).click();
    await expect(custom).toHaveValue('avoid traffic');
    await custom.press('ArrowDown');
    await page.keyboard.press('b');
    await expect(page.locator('#question-options button').last()).toBeFocused();
    await page.keyboard.press('Enter');
    await expect(page.locator('#status')).toHaveText('Ready');
    expect(JSON.parse(requests[3].messages.at(-1).content)).toEqual({choice:2,answer:'Scenic',supplement:'avoid traffic'});
    await expect(page.locator('#output')).toContainText('Scenic · avoid traffic');
    await expect(page.locator('#output .dialogue.question').last()).toContainText('A. Short');
    await expect(page.locator('#output .dialogue.question').last()).toContainText('B. Scenic');
    await expect(page.locator('#output .dialogue.answer').last()).toContainText('↪ Re: Which route?');
    await expect(page.locator('#output')).not.toContainText('"choice":2');
    await submit('Ask for the city.');
    await expect(page.locator('#question-text')).toHaveText('Which city?');
    await expect(page.locator('#question-options button')).toHaveCount(0);
    await expect(custom).toHaveValue('');
    await custom.fill('上海');
    await custom.press('Enter');
    await expect(page.locator('#status')).toHaveText('Ready');
    expect(JSON.parse(requests[5].messages.at(-1).content)).toEqual({answer:'上海'});
    await submit('Ask again.');
    await expect(page.locator('#question-panel')).toBeVisible();
    await page.locator('#question-stop').click();
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(page.locator('#question-panel')).toBeHidden();
    expect(requests).toHaveLength(7);
    await submit('Cancel by keyboard.');
    await expect(custom).toBeVisible();
    await custom.press('Escape');
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(page.locator('#question-panel')).toBeHidden();
    expect(requests).toHaveLength(8);
    await submit('Interrupt by reload.');
    await expect(custom).toBeVisible();
    await custom.fill('unsent private draft');
    await page.reload();
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(page.locator('#question-panel')).toBeHidden();
    await expect(page.locator('#output')).toContainText('B. Scenic');
    await expect(page.locator('#output')).toContainText('No answer saved');
    await expect(page.locator('#output .dialogue.answer')).toHaveCount(3);
    await expect(page.locator('#output .dialogue.answer').nth(1)).toContainText('Scenic · avoid traffic');
    await expect(page.locator('#output .dialogue.answer').last()).toContainText('上海');
    await expect(page.locator('#output')).not.toContainText('unsent private draft');
    expect(requests).toHaveLength(9);
});

test('decision questions preserve the original choices and quote replies separately across reload',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const requests=[];
    await page.route('**/async-question-model/**',async route=>{
        requests.push(route.request().postDataJSON());
        const call=(id,name,args)=>({id,type:'function',function:{name,arguments:JSON.stringify(args)}});
        const response=requests.length===1?
            {finish_reason:'tool_calls',message:{role:'assistant',content:null,tool_calls:[
                call('route','ask_user_async',{question:'Which route?',options:['Short','Scenic <b>view</b>']}),
                call('city','ask_user_async',{question:'Which city?'}),
                call('work','list',{}),
            ]}}:
            {finish_reason:'stop',message:{role:'assistant',content:requests.length<4?'Premature final':'Finished.'}};
        await route.fulfill({json:{choices:[response]}});
    });
    await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill(new URL('/async-question-model/v1',page.url()).href);
    await page.locator('#model').fill('fixture');
    await page.locator('#stream').uncheck();
    await page.locator('#save-config').click();
    await page.locator('#close-settings').click();
    await page.locator('#btn-new-session').click();
    await expect(page.getByRole('tab')).toHaveCount(2);
    const draft=page.locator('#input'),output=page.locator('#output');
    await draft.fill('Choose the route.');await draft.press('Enter');
    await expect(page.locator('#async-title')).toContainText('Waiting for your answer');
    expect(requests).toHaveLength(2);
    expect(requests[0].tools.map(tool=>tool.function.name)).toContain('ask_user_async');
    expect(requests[1].messages.at(-1).tool_call_id).toBe('work');
    const question=output.locator('.dialogue.question'),reply=output.locator('.dialogue.answer');
    await expect(question).toHaveCount(2);
    await expect(question.first()).toContainText('B. Scenic <b>view</b>');
    await expect(question.locator('b')).toHaveCount(0);
    page.once('dialog',dialog=>dialog.accept());
    await draft.press('Shift+Tab');
    await expect(page.locator('#execution-mode')).toHaveValue('auto');
    await draft.fill('/questions');await draft.press('Enter');
    await expect(output).toContainText('[Pending] Which city?');
    await draft.fill('Unsent next task');
    const cards=page.locator('#async-cards form');
    await cards.first().locator('input').fill('avoid traffic');
    await page.getByRole('tab').first().click();
    await expect(page.locator('#async-panel')).toBeHidden();
    await page.getByRole('tab').filter({has:page.locator('.question-alert')}).click();
    await expect(cards.first().locator('input')).toHaveValue('avoid traffic');
    await cards.first().getByRole('button',{name:/Scenic/}).click();
    await expect(reply.first()).toContainText('↪ Re: Which route?');
    await expect(reply.first()).toContainText('Scenic <b>view</b> · avoid traffic');
    await expect(page.locator('#async-title')).toContainText('Waiting for your answer');
    expect(requests).toHaveLength(3);
    const answer=JSON.parse(requests[2].messages.at(-1).content);
    expect(answer).toEqual({type:'question_answered',choice:2,question_id:expect.any(String),text:'avoid traffic'});
    await cards.first().getByRole('button',{name:'Skip'}).click();
    await expect(output).toContainText('Finished.');
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(draft).toHaveValue('Unsent next task');
    await expect(output).not.toContainText('Premature final');
    expect(JSON.parse(requests[3].messages.at(-1).content).type).toBe('question_skipped');
    await page.reload();
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(question).toHaveCount(2);
    await expect(reply).toHaveCount(2);
    await expect(reply.last()).toContainText('↪ Re: Which city?');
    await expect(reply.last()).toContainText('Skipped');
    await draft.fill('/questions');await draft.press('Enter');
    await expect(output).toContainText('[Skipped] Which city?');
    await expect(output).toContainText('[Answered] Which route?');
    await draft.fill('/events question');await draft.press('Enter');
    await expect(output).toContainText('question_skipped');
    await expect(output).not.toContainText('question_id');
    await expect(output).toContainText('Model responded after 1 live message');
    await expect(cards).toHaveCount(0);
    expect(requests).toHaveLength(4);
});

test('turn rewind after reload pages lazily and refuses all files when one has changed',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    let requests=0;
    await page.route('**/turn-rewind/**',route=>{
        const reply=++requests===1?{finish_reason:'tool_calls',message:{role:'assistant',tool_calls:
            ['a.txt','z.txt'].map(path=>({id:path,type:'function',function:{name:'write',arguments:JSON.stringify({
                path,content:Array.from({length:35},(_,i)=>path+' line '+i+'\n').join(''),
            })}}))}}:{finish_reason:'stop',message:{role:'assistant',content:'Done.'}};
        return route.fulfill({json:{choices:[reply]}});
    });
    await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill(new URL('/turn-rewind/v1',page.url()).href);
    await page.locator('#model').fill('fixture');await page.locator('#stream').uncheck();
    await page.locator('#save-config').click();await page.locator('#close-settings').click();
    const send=async text=>{await page.locator('#input').fill(text);await page.locator('#input').press('Enter');};
    await send('Write the files.');
    for(const file of ['a.txt','z.txt']){
        await expect(page.locator('#approval-description')).toContainText(file);await page.locator('#approve').click();
    }
    await expect(page.locator('#output .turn-changes')).toBeVisible();
    await expect(page.locator('#status')).toHaveText('Ready');
    await page.reload();await expect(page.locator('#status')).toHaveText('Ready');
    await page.locator('#output .turn-changes').getByRole('button',{name:'Changes · 2'}).click();
    const dialog=page.locator('dialog.rewind-review');
    await expect(dialog.locator('pre')).toContainText('-a.txt line 0');
    await expect(dialog.locator('pre')).not.toContainText('line 16');
    const command=await dialog.locator('h1').textContent();
    await dialog.getByRole('button',{name:'→'}).click();
    await expect(dialog.locator('pre')).toContainText('-z.txt line 16');
    await expect(dialog.locator('pre')).not.toContainText('-a.txt line 0');
    await page.keyboard.press('Escape');
    await send(command+'@3');
    await expect(dialog.locator('pre')).toContainText('-a.txt line 34');
    await page.keyboard.press('Escape');
    const result=await page.evaluate(async command=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        const {BrowserAgent}=await import('/pkg/i.js'),fs=await import('/platform.js');
        const record=(await store.load()).sessions.find(item=>item.fileChanges?.length===2);
        store.close();
        const root=await fs.opfsOpenWorkspace(record.workspaceId);
        const agent=await BrowserAgent.create_workspace(record.workspaceId,()=>{},()=>true,()=>{},async()=>{});
        const rows=JSON.stringify(record.fileChanges),id=command.split(' ')[1];
        const check=async (records,target)=>{
            try{await agent.review_changes(records,target,true);return 'unexpected success';}
            catch(error){return String(error);}
        };
        try{
            const partial=await check(JSON.stringify(record.fileChanges.slice(1)),id);
            const page=await check(rows,id+'@2');
            const original=await fs.opfsRead(root,'z.txt',4096);
            await fs.opfsWrite(root,'z.txt',new TextEncoder().encode('external'));
            const conflict=await check(rows,id);
            const read=async name=>new TextDecoder().decode(await fs.opfsRead(root,name,4096));
            const a=await read('a.txt'),z=await read('z.txt');
            await fs.opfsWrite(root,'z.txt',original);
            return {partial,page,conflict,a,z};
        }finally{await agent.close();agent.free();}
    },command);
    expect(result.partial).toContain('incomplete');
    expect(result.page).toContain('preview only');
    expect(result.conflict).toContain('changed');
    expect(result.a).toContain('a.txt line 0');expect(result.z).toBe('external');
    page.once('dialog',d=>d.accept());
    await send(command.replace('/rewind ','/rewind apply '));
    await expect(page.locator('#input')).toHaveValue('');
    await send(command);
    await expect(page.locator('#global-error')).toContainText('file is missing');
    expect(requests).toBe(2);
});

test('session branching and structured rewind never change the source implicitly',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    let calls=0;
    await page.route('**/rewind-model/**',route=>{
        const reply=++calls===1?{finish_reason:'tool_calls',message:{role:'assistant',tool_calls:[{
            id:'change',type:'function',function:{name:'edit',arguments:JSON.stringify({path:'file.txt',edits:[{old:'old',new:'new'}]})}
        }]}}:{finish_reason:'stop',message:{role:'assistant',content:'Done.'}};
        return route.fulfill({json:{choices:[reply]}});
    });
    const result=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js'),fs=await import('/platform.js');
        const id=crypto.randomUUID(),root=await fs.opfsOpenWorkspace(id),path='file.txt';
        const bytes=text=>new TextEncoder().encode(text),read=async()=>new TextDecoder().decode(await fs.opfsRead(root,path,1024));
        await fs.opfsWrite(root,path,bytes('old\n'));
        const changes=[],agent=await BrowserAgent.create_workspace(id,()=>{},()=>true,()=>{},async()=>{});
        try{
            agent.set_file_history(async change=>changes.push(change));
            agent.configure(JSON.stringify({base_url:location.origin+'/rewind-model',model:'fixture',stream:false}));
            await agent.run('Edit evidence.');
            const history=agent.export_history(),full=JSON.parse(BrowserAgent.fork_history(history,'null'));
            const cut=JSON.parse(BrowserAgent.fork_history(history,'null',1));
            const context=JSON.parse(BrowserAgent.inspect_context(history,'null',false));
            const change=JSON.stringify(changes[0]),diff=await agent.rewind_file(change,false),beforeRead=await read();
            await fs.opfsWrite(root,path,bytes('manual\n'));
            let conflict=false;
            try{await agent.rewind_file(change,true);}catch(error){conflict=String(error).includes('changed');}
            const preserved=await read();
            await fs.opfsWrite(root,path,bytes('new\n'));
            await agent.rewind_file(change,true);
            return {beforeRead,preserved,conflict,diff,restored:await read(),unchanged:agent.export_history()===history,
                full:full.history.length,cut:cut.history.length,original:context.original_messages,changes:changes.length};
        }finally{await agent.close();agent.free();}
    });
    expect(result).toMatchObject({beforeRead:'new\n',preserved:'manual\n',conflict:true,restored:'old\n',unchanged:true,cut:1,changes:1});
    expect(result.diff).toContain('+old');
    expect(result.full).toBe(result.original);
    expect(calls).toBe(2);
});
