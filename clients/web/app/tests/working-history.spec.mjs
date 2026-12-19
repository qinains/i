import {test,expect} from './fixtures.mjs';

test('draft saves neither copy nor rewrite the eight retained rewind bodies',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore(),body='x'.repeat(128*1024-1);
        const record={id:'rewind',workspaceId:'default',name:'test',titleSource:'manual',
            connectionId:'',connectionIdentity:'',draft:'',revision:0,transcript:[],history:[],status:'idle',
            fileChanges:Array.from({length:8},(_,i)=>({id:String(i),path:i+'.txt',before:body+i}))};
        const save=async()=>{record.revision=await store.commitSession(record,record.revision,{trackCheckpoints:true});};
        const clone=window.structuredClone,encode=JSON.stringify,put=IDBObjectStore.prototype.put;
        const stats={clones:0,encodes:0,pages:0,inline:0};
        let drafts,modified;
        try{
            await save();
            window.structuredClone=function(data,...rest){
                if(data?.fileChanges?.length||data?.[0]?.before)stats.clones++;
                return clone(data,...rest);
            };
            JSON.stringify=function(data,...rest){
                if(data?.fileChanges?.length||data?.[0]?.before)stats.encodes++;
                return encode(data,...rest);
            };
            IDBObjectStore.prototype.put=function(data,key){
                if(this.name==='session_pages'&&key[1]==='fileChanges')stats.pages++;
                if(this.name==='sessions'&&data.fileChanges?.length)stats.inline++;
                return put.apply(this,arguments);
            };
            for(let i=0;i<8;i++){record.draft='draft '+i;await save();}
            drafts={...stats};
            record.fileChanges=record.fileChanges.map((row,i)=>i===4?{...row,before:body+'!'}:row);
            await save();
            modified={...stats};
        }finally{
            window.structuredClone=clone;JSON.stringify=encode;IDBObjectStore.prototype.put=put;
        }
        const saved=await store.readSession(record.id);
        record.fileChanges=[];await save();
        const cleared=await store.readSession(record.id);
        store.close();
        return {drafts,modified,ok:saved.fileChanges[4].before===body+'!',draft:saved.draft,cleared:cleared.fileChanges};
    });
    expect(result).toEqual({drafts:{clones:0,encodes:0,pages:0,inline:0},
        modified:{clones:0,encodes:1,pages:1,inline:0},ok:true,draft:'draft 7',cleared:[]});
});

test('sealed transcript pages are not reserialized while streaming or editing a draft',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const {setDisclosure}=await import('/state/transcript-checkpoint.js');
        const store=await openStateStore();
        const old={type:'tool',text:'read',calls:[{id:'one',label:'read',arguments:'{}',pending:false}]};
        const live={type:'assistant',text:'start',pending:true};
        const rows=[old,{type:'assistant',text:'中'.repeat(720000)},live];
        const record={id:'ui',workspaceId:'default',name:'test',titleSource:'manual',
            connectionId:'',connectionIdentity:'',draft:'',revision:0,transcript:rows,history:[{role:'system',content:'x'.repeat(80000)}],status:'running'};
        const save=async()=>{record.revision=await store.commitSession(record,record.revision,{trackCheckpoints:true});};
        await save();
        const copies=[],clone=window.structuredClone;
        try{
            window.structuredClone=function(data,...rest){
                if(data?.id==='ui')copies.push([data.transcript.length,data.history.length]);
                return clone(data,...rest);
            };
            live.text+=' end';delete live.pending;
            await save();
            record.draft='draft';
            await save();
            rows.push({type:'system',text:'finished'});
            await save();
        }finally{window.structuredClone=clone;}
        const frozen=Object.isFrozen(old.calls[0])&&!Object.getOwnPropertyDescriptor(rows,'0').writable;
        const persisted=await store.readSession(record.id);
        const changed=setDisclosure(record,old.calls[0],true);
        await save();
        const updated=await store.readSession(record.id);
        store.close();
        return {copies,frozen,changed,draft:persisted.draft,text:persisted.transcript.slice(-2).map(row=>row.text),
            length:persisted.transcript[1].text.length,expanded:updated.transcript[0].calls[0].expanded};
    });
    expect(result).toEqual({copies:[[1,0],[0,0],[1,0]],frozen:true,changed:true,draft:'draft',text:['start end','finished'],
        length:720000,expanded:true});
});

test('WASM checkpoint appends encode only the new rows and commit with the journal',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const {historyCheckpoint}=await import('/state/history-checkpoint.js');
        const store=await openStateStore();
        const record={id:'delta',workspaceId:'default',name:'test',titleSource:'manual',
            connectionId:'',connectionIdentity:'',draft:'',revision:0,transcript:[],status:'running'};
        const commit=historyCheckpoint(record,async state=>{
            record.journal=state.journal??null;
            record.revision=await store.commitSession(record,record.revision);
        });
        const prefix='😀'.repeat(540000);
        const image={type:'image_url',image_url:{url:'data:image/png;base64,AAAA'}};
        await commit({history:[{role:'system',content:prefix},{role:'user',content:[image]}]});
        const clone=window.structuredClone,encode=JSON.stringify,put=IDBObjectStore.prototype.put;
        const copies=[],serialized=[],pages=[];
        try{
            window.structuredClone=function(data,...rest){
                if(Array.isArray(data?.history))copies.push(data.history.length);
                return clone(data,...rest);
            };
            JSON.stringify=function(data,...rest){
                if(Array.isArray(data)&&data[0]?.role)serialized.push(data.length);
                return encode(data,...rest);
            };
            IDBObjectStore.prototype.put=function(data,key){
                if(this.name==='session_pages'&&key[1]==='history')pages.push(key[2]);
                return put.apply(this,arguments);
            };
            await commit({history_offset:2,history_append:[{role:'assistant',content:'新增'}],journal:{state:'pending'}});
            await commit({history_offset:3,history_append:[],journal:{state:'finished'}});
        }finally{
            window.structuredClone=clone;JSON.stringify=encode;IDBObjectStore.prototype.put=put;
        }
        const saved=await store.readSession(record.id);
        await commit({history:[{role:'system',content:'replacement'}]});
        const reset=await store.readSession(record.id);
        store.close();
        return {copies,serialized,pages,original:saved.history[0].content===prefix,
            url:saved.history[1].content[0].image_url.url,last:saved.history[2].content,
            journal:saved.journal,revision:saved.revision,reset:reset.history};
    });
    expect(result).toMatchObject({copies:[1,0],serialized:[1],original:true,url:'data:image/png;base64,AAAA',
        last:'新增',journal:{state:'finished'},revision:3,reset:[{role:'system',content:'replacement'}]});
    expect(result.pages).toHaveLength(1);
    expect(result.pages[0]).toBeGreaterThan(60);
});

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
            contextUndo:{folds:null},transcript:[{type:'assistant',text:'Prior reply'}],status:'idle'},0);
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
    await page.reload();
    await expect(page.locator('#output')).toContainText('THIRD_OK');
    await send('/context diff');
    const preview=page.locator('dialog.rewind-review');
    await expect(preview).toContainText('older evidence');
    await page.keyboard.press('Escape');
    await expect(preview).toHaveCount(0);
    await expect(page.locator('#output')).not.toContainText('"version": 1');
    await send('/context diff 2');
    await expect(preview).toContainText('"version": 2');
    await page.keyboard.press('Escape');
    await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill('http://127.0.0.1:4173/mock/v1');
    await page.locator('#model').fill('fixture');
    await page.locator('[data-settings-tab=connection]').click();
    await page.locator('summary').filter({hasText:'Harness controls'}).click();
    await page.locator('#harness-controls').fill(JSON.stringify({context_budget:{context_window:180000}}));
    await page.locator('#save-config').click();await page.locator('#close-settings').click();
    for(const depth of [1,0]){
        await send('/context undo');
        await expect(preview).toBeVisible();
        expect(JSON.parse(await preview.locator('pre').innerText()).undo_depth??0).toBe(depth);
        await page.keyboard.press('Escape');
        await expect(preview).toHaveCount(0);
    }
    expect(calls).toHaveLength(5);
});
