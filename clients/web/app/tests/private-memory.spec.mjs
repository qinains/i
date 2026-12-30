import {test,expect} from './fixtures.mjs';

test('WASM enforces privacy and goal origin checks without UI filtering',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const results=await page.evaluate(async()=>{
        const {BrowserAgent}=await import('/pkg/i.js');
        const evidence=JSON.stringify([['receipt','SYNTHETIC_PROOF']]);
        const task={role:'user',content:'Review pending changes'};
        return [undefined,false,true,null,0,'false',{}].map(flag=>{
            const user={...task,_i_private_context_used:flag};
            const shared={...task,_i_shared_input:flag};
            const dialogue=[user,{role:'assistant',content:'SYNTHETIC_REPLY'}];
            return {
                text:BrowserAgent.session_export(JSON.stringify(dialogue),evidence),
                goal:BrowserAgent.goal_from_message(JSON.stringify(user))??null,
                shared:BrowserAgent.goal_from_message(JSON.stringify(shared))??null,
            };
        });
    });
    for(const {text,goal,shared} of results.slice(0,2)){
        expect(text).toContain('Review pending changes');
        expect(text).toContain('SYNTHETIC_REPLY');
        expect(text).toContain('SYNTHETIC_PROOF');
        expect(goal).toBe('Review pending changes');
        expect(shared).toBe(goal);
    }
    for(const {text,goal,shared} of results.slice(2)){
        expect(text).toContain('withheld');
        expect(text).not.toMatch(/SYNTHETIC_|Review pending changes/);
        expect(goal).toBeNull();
        expect(shared).toBeNull();
    }
});

test('restored ambiguous privacy withholds exports and requires review before handoff',async({page})=>{
    await page.goto('/commands.json');
    await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore(),id='privacy-fixture';
        try{
            const history=[{role:'system',content:'fixture'},
                {role:'user',content:'SYNTHETIC_QUESTION',_i_private_context_used:null},
                {role:'assistant',content:'SYNTHETIC_REPLY'}];
            await store.commitSession({id,workspaceId:'default',name:id,titleSource:'manual',
                connectionId:'',connectionIdentity:'',draft:'',revision:0,history,transcript:[],status:'idle'},0);
            await store.commitSession({id:'recipient',workspaceId:'default',name:'Recipient',titleSource:'manual',
                connectionId:'',connectionIdentity:'',draft:'',revision:0,history:[],transcript:[],status:'idle'},0);
            await store.commitUi({openedSessionIds:[id,'recipient'],activeSessionId:id,activeWorkspaceId:'default'});
        }finally{store.close();}
    });
    await page.goto('/');
    await expect(page.locator('[role=tab][aria-selected=true]')).toHaveAttribute('data-session-id','privacy-fixture');
    await page.locator('#input').fill('/export preview');
    await page.locator('#input').press('Enter');
    await expect(page.locator('#session-export')).toBeVisible();
    const text=await page.locator('#session-export-text').textContent();
    expect.soft(text).toContain('withheld');
    expect.soft(text).not.toContain('SYNTHETIC_');
    await page.locator('#session-export').getByRole('button',{name:'Close'}).click();
    await page.locator('#btn-history').click();
    await page.locator('#history-handoffs').click();
    await page.locator('#handoff-message').fill('Review this handoff');
    await page.evaluate(()=>{window.confirm=message=>{window.reviewRequest=message;return false;};});
    await page.locator('#handoff-send').click();
    expect(await page.evaluate(()=>window.reviewRequest)).toContain('private memory');
    await expect(page.locator('#handoff-list li')).toHaveCount(0);
    await expect(page.locator('#handoff-message')).toHaveValue('Review this handoff');
});

test('composer attaches notes once, keeps raw notes out of saved history, and cancels safely',async({page})=>{
    const secret='SYNTHETIC_PRIVATE_PROOF_308';
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill(new URL('/private-fixture/v1',page.url()).href);
    await page.locator('#model').fill('fixture');
    await page.locator('#save-config').click();
    await page.locator('#close-settings').click();
    const bodies=[];
    let release;
    const paused=new Promise(resolve=>{release=resolve;});
    await page.route('**/private-fixture/v1/chat/completions',async route=>{
        bodies.push(route.request().postDataJSON());
        if(bodies.length===4){await paused;return route.abort().catch(()=>{});}
        return route.fulfill({contentType:'text/event-stream',body:`data: ${JSON.stringify({choices:[{index:0,delta:{role:'assistant',content:'Fixture reply'},finish_reason:'stop'}]})}\n\ndata: [DONE]\n\n`});
    });
    const send=async text=>{
        await page.locator('#input').fill(text);
        await page.locator('#btn-send').click();
    };
    const attach=async()=>{
        await page.locator('#memory-list input').check();
        await page.locator('#memory-use').click();
        await expect(page.locator('#memory-label')).toContainText('Private test note');
        await expect(page.locator('#memory-label')).not.toContainText(secret);
    };
    await send('/memory');
    await expect(page.locator('#memory-modal')).toBeVisible();
    await page.locator('#memory-title').fill('Private test note');
    await page.locator('#memory-text').fill(secret);
    await page.locator('#memory-create button').click();
    await page.locator('#memory-close').click();
    await send('Default request');
    await expect.poll(()=>bodies.length).toBe(1);
    await expect(page.locator('#status')).toHaveText('Ready');
    await send('/memory');
    await attach();
    await send('Explicit selection');
    await expect.poll(()=>bodies.length).toBe(2);
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(page.locator('#memory-attachment')).toBeHidden();
    await send('Normal follow-up');
    await expect.poll(()=>bodies.length).toBe(3);
    await expect(page.locator('#status')).toHaveText('Ready');
    await send('/memory');
    await attach();
    await send('Cancel this request');
    try{
        await expect.poll(()=>bodies.length).toBe(4);
        await page.locator('#btn-cancel').click();
    }finally{release();}
    await expect(page.locator('#status')).toHaveText('Ready');
    await send('Continue without the note');
    await expect.poll(()=>bodies.length).toBe(5);
    await expect(page.locator('#status')).toHaveText('Ready');
    expect(bodies.map(body=>JSON.stringify(body).includes(secret))).toEqual([false,true,false,true,false]);
    expect(bodies.every(body=>!JSON.stringify(body).includes('_i_private_context_used'))).toBeTruthy();
    const persisted=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        try{return (await store.load()).sessions;}finally{store.close();}
    });
    expect(JSON.stringify(persisted)).not.toContain(secret);
    expect(persisted.some(session=>session.history.some(message=>message._i_private_context_used))).toBeTruthy();

    const previous=await page.locator('[role=tab][aria-selected=true]').getAttribute('data-session-id');
    await send('/memory');
    await attach();
    await page.locator('#btn-new-session').click();
    await expect(page.locator('[role=tab][aria-selected=true]')).not.toHaveAttribute('data-session-id',previous);
    await expect(page.locator('#memory-attachment')).toBeHidden();
    await page.locator(`[role=tab][data-session-id="${previous}"]`).click();
    await expect(page.locator('#memory-attachment')).toBeHidden();
    await page.locator('#btn-history').click();
    await page.locator('#history-handoffs').click();
    await expect(page.locator('#handoff-modal')).toBeVisible();
    await expect(page.locator('#handoff-message')).toBeVisible();
    await expect(page.locator('#handoff-message')).toHaveValue('');
    await page.locator('#handoff-message').fill('Reviewed handoff text');
    await page.evaluate(()=>{
        window.confirm=message=>{window.lastMemoryConfirmation=message;return false;};
    });
    await page.locator('#handoff-send').click();
    await expect.poll(()=>page.evaluate(()=>window.lastMemoryConfirmation)).toContain('private memory');
    await expect(page.locator('#handoff-list li')).toHaveCount(0);
    await page.evaluate(()=>{window.confirm=()=>true;});
    await page.locator('#handoff-send').click();
    await expect(page.locator('#handoff-list .handoff-text')).toHaveText('Reviewed handoff text');
});
