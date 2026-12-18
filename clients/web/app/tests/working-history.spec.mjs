import {test,expect} from './fixtures.mjs';

test('corrupt detached text cannot replace a different session or enter a fork',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        for(const id of ['one','two']){
            const history=[
                {role:'system',content:'Fixture'},
                {role:'user',content:'Task'},
                {role:'assistant',content:null,tool_calls:[{id:'one',type:'function',function:{name:'read',arguments:'{}'}}]},
                {role:'tool',tool_call_id:'one',content:'x'.repeat(70000)+id}
            ];
            await store.commitSession({id,workspaceId:'default',name:id,titleSource:'manual',
                connectionId:'',connectionIdentity:'',draft:'',revision:0,history,contextFolds:{2:{ids:['one'],note:'older evidence'}},
                transcript:[],status:'idle'},0);
        }
        const one=await store.readWorkingSession('one');
        let cloneBlocked=false;
        try{await store.commitSession(structuredClone(one),one.revision);}catch{cloneBlocked=true;}
        const original=await store.readSession('two');
        const db=await new Promise(resolve=>{
            const request=indexedDB.open('harness_state');
            request.onsuccess=()=>resolve(request.result);
        });
        await new Promise((resolve,reject)=>{
            const tx=db.transaction('session_pages','readwrite'),pages=tx.objectStore('session_pages');
            const get=pages.get(['two','evidence',0]);
            get.onsuccess=()=>pages.put(get.result,['one','evidence',0]);
            tx.oncomplete=resolve;tx.onabort=reject;
        });
        const {originals}=await import('/state/history-evidence.js');
        let failed=false;
        try{await originals(one);}catch{failed=true;}
        const loaded=await store.load();
        await store.deleteSessions([original]);
        const count=await new Promise(resolve=>{
            const request=db.transaction('session_pages').objectStore('session_pages').count(['two','evidence',0]);
            request.onsuccess=()=>resolve(request.result);
        });
        db.close();store.close();
        return {failed,cloneBlocked,count,size:one.history[3].content.length,broken:loaded.invalidPages,ids:loaded.sessions.map(s=>s.id)};
    });
    expect(result.size).toBeLessThan(1024);
    expect(result).toMatchObject({failed:true,cloneBlocked:true,count:0,broken:1,ids:['two']});
});

test('active session reads archived tool evidence only on demand and preserves the original index',async({page})=>{
    await page.goto('/commands.json');
    await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        const history=[
            {role:'system',content:'Fixture'},
            {role:'user',content:'Earlier task'},
            {role:'assistant',content:null,tool_calls:[{id:'one',type:'function',function:{name:'read',arguments:'{}'}}]},
            {role:'tool',tool_call_id:'one',content:'x'.repeat(1024)+'ORIGINAL_PROOF'+'文'.repeat(30000)},
            {role:'assistant',content:'Prior reply'}
        ];
        await store.commitSession({id:'hot',workspaceId:'default',name:'hot',titleSource:'manual',
            connectionId:'',connectionIdentity:'',draft:'',revision:0,history,contextFolds:{2:{ids:['one'],note:'older evidence'}},
            transcript:[{type:'assistant',text:'Prior reply'}],status:'idle'},0);
        await store.commitUi({openedSessionIds:['hot'],activeSessionId:'hot',activeWorkspaceId:'default'});
        store.close();
    });
    await page.addInitScript(()=>{
        window.evidenceReads=0;
        const get=IDBObjectStore.prototype.get;
        IDBObjectStore.prototype.get=function(key){
            if(this.name==='session_pages'&&key[1]==='evidence')window.evidenceReads++;
            return get.call(this,key);
        };
    });
    await page.goto('/');
    await expect(page.locator('#output')).toContainText('Prior reply');
    expect(await page.evaluate(()=>window.evidenceReads)).toBe(0);
    const calls=[];
    await page.route('**/mock/v1/chat/completions',async route=>{
        calls.push(route.request().postDataJSON().messages);
        const read=calls.length===2||calls.length===4;
        const args=calls.length===2?{action:'read',index:3,offset:1024}:{action:'unfold',batch:2};
        const message=read?{role:'assistant',content:null,tool_calls:[{id:'query'+calls.length,type:'function',
            function:{name:'context_history',arguments:JSON.stringify(args)}}]}:
            {role:'assistant',content:calls.length===1?'FIRST_OK':calls.length===3?'SECOND_OK':'THIRD_OK'};
        await route.fulfill({json:{choices:[{finish_reason:read?'tool_calls':'stop',message}]}});
    });
    await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill('http://127.0.0.1:4173/mock/v1');
    await page.locator('#model').fill('fixture');
    await page.locator('[data-settings-tab=connection]').click();
    await page.locator('#stream').uncheck();
    await page.locator('#save-config').click();await page.locator('#close-settings').click();
    const send=async text=>{
        await page.locator('#input').fill(text);
        await page.locator('#input').press('Enter');
    };
    await send('Continue');
    await expect(page.locator('#output')).toContainText('FIRST_OK');
    expect(await page.evaluate(()=>window.evidenceReads)).toBe(0);
    expect(JSON.stringify(calls[0])).toContain('older evidence');
    await send('Look up old evidence');
    await expect(page.locator('#output')).toContainText('SECOND_OK');
    expect(calls).toHaveLength(3);
    expect(JSON.stringify(calls[1])).not.toContain('ORIGINAL_PROOF');
    expect(JSON.stringify(calls[2].at(-1))).toContain('ORIGINAL_PROOF');
    expect(await page.evaluate(()=>window.evidenceReads)).toBe(1);
    await send('Unfold old batch');
    await expect(page.locator('#output')).toContainText('THIRD_OK');
    expect(calls).toHaveLength(5);
    expect(calls[3].find(row=>row.tool_call_id==='one').content).not.toContain('ORIGINAL_PROOF');
    expect(calls[4].find(row=>row.tool_call_id==='one').content).toContain('ORIGINAL_PROOF');
    // Unfold reads once to restore, then checks the authoritative text
    // inside the write transaction before replacing its detached copy.
    expect(await page.evaluate(()=>window.evidenceReads)).toBe(3);
    const original=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        try{return (await store.readSession('hot')).history[3].content.slice(1024,1038);}
        finally{store.close();}
    });
    expect(original).toBe('ORIGINAL_PROOF');
});
