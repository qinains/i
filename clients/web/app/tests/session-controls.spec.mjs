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
    await page.locator('#approve').click();
    await expect(page.locator('#approval-description')).toContainText('TOOL edit');
    await page.locator('#approve').click();
    await expect(page.locator('#output')).toContainText('Finished edits.');
    const group=page.locator('.tool-group');
    await expect(group.locator(':scope > summary')).toContainText('2 tool calls');
    await expect(group.locator(':scope > summary')).toContainText('Step 1');
    await expect(group).not.toHaveAttribute('open','');
    await group.locator(':scope > summary').click();
    const edit=group.locator('.tool-entry').filter({hasText:'edit · notes.txt'});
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
    await expect(page.locator('#output')).not.toContainText('unsent private draft');
    expect(requests).toHaveLength(9);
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
