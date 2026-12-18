import {test,expect} from './fixtures.mjs';

test('closing a live owner recovers the checkpoint once without replaying the queue',async({page,context})=>{
    await page.goto('/commands.json');
    const id=await page.evaluate(async()=>{
        const {openStateStore,claimTurn}=await import('/state/store.js');
        const {Context}=await import('/plugins/vendor/cordis.js');
        const {SessionController}=await import('/sessions.js');
        const owner=new SessionController(null,await openStateStore(),{},new Context());
        const record=await owner.create('default','Crash');
        window.lease=await claimTurn(record.id);
        record.status='running';
        record.transcript.push({type:'assistant',text:'partial',pending:true});
        await owner.save(record);
        return record.id;
    });
    const observer=await context.newPage();
    await observer.goto(page.url());
    await observer.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const {Context}=await import('/plugins/vendor/cordis.js');
        const {SessionController}=await import('/sessions.js');
        const store=await openStateStore();
        window.peer=new SessionController(null,store,{},new Context());
        await peer.restore((await store.load()).sessions);
    });
    expect(await observer.evaluate(()=>peer.records.size)).toBe(0);
    await page.close();
    await expect.poll(()=>observer.evaluate(id=>peer.records.get(id)?.status,id)).toBe('interrupted');
    const saved=await observer.evaluate(id=>peer.store.readSession(id),id);
    expect(saved.transcript[0].text).toContain('interrupted');
    expect(saved.transcript).toHaveLength(2);
    expect(saved.revision).toBe(3);
    await observer.close();
});

test('another tab cannot recover a live turn and idle observers adopt only committed state',async({page,context})=>{
    await page.goto('/commands.json');
    await page.evaluate(async()=>{
        const {openStateStore,claimTurn}=await import('/state/store.js');
        const {Context}=await import('/plugins/vendor/cordis.js');
        const {SessionController}=await import('/sessions.js');
        const store=await openStateStore();
        const owner=new SessionController(null,store,{},new Context());
        owner.observeCommits(()=>{});
        const record=await owner.create('default','Shared');
        await store.commitUi({openedSessionIds:[record.id],activeSessionId:record.id,activeWorkspaceId:'default'});
        const release=await claimTurn(record.id);
        record.history=[{role:'system',content:'rules'}];
        record.status='running';await owner.save(record);
        window.finish=async()=>{
            record.status='idle';record.transcript.push({type:'assistant',text:'Committed answer'});
            await owner.save(record);release();
        };
        window.saved=()=>store.readSession(record.id);
        window.update=async()=>{
            record.transcript.push({type:'assistant',text:'Next committed answer'});
            await owner.save(record);
        };
    });
    const observer=await context.newPage();
    await observer.goto(page.url());
    await observer.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const {Context}=await import('/plugins/vendor/cordis.js');
        const {SessionController}=await import('/sessions.js');
        const store=await openStateStore();
        const controller=new SessionController({validate_history(){}},store,{},new Context());
        controller.observeCommits(()=>{});
        const {sessions}=await store.load();
        await controller.restore(sessions);
        window.controller=controller;
    });
    expect(await observer.evaluate(()=>window.controller.records.size)).toBe(0);
    expect((await page.evaluate(()=>window.saved())).status).toBe('running');
    await page.evaluate(()=>window.finish());
    await expect.poll(()=>observer.evaluate(()=>window.controller.records.size)).toBe(1);
    await observer.goto('/');
    await expect(observer.locator('#status')).toHaveText('Ready');
    await expect(observer.locator('#output')).toContainText('Committed answer');
    await page.evaluate(()=>window.update());
    await expect(observer.locator('#output')).toContainText('Next committed answer');
    await observer.locator('#input').fill('local draft');
    await expect(observer.locator('#input')).toHaveValue('local draft');
    await observer.close();
});

test('startup skips inactive pages, recovers interrupted work and opens a tab only once',async({page})=>{
    await page.goto('/commands.json');
    await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        const ids=['active','cold','interrupted','draft'];
        for(const id of ids){
            await store.commitSession({id,workspaceId:'default',name:id,titleSource:'manual',
                connectionId:'',connectionIdentity:'',draft:id==='draft'?'unsent':'',revision:0,
                history:[],transcript:[{type:'assistant',text:id+' evidence '+'x '.repeat(34000)}],
                status:id==='interrupted'?'running':'idle'},0);
        }
        await store.commitUi({openedSessionIds:ids,activeSessionId:'active',activeWorkspaceId:'default'});
        store.close();
    });
    await page.addInitScript(()=>{
        window.pageReads=[];
        const getAll=IDBObjectStore.prototype.getAll;
        IDBObjectStore.prototype.getAll=function(...args){
            if(this.name==='session_pages')window.pageReads.push(args[0].lower[0]);
            return getAll.apply(this,args);
        };
    });
    await page.goto('/');
    await expect(page.locator('#input')).toBeEnabled();
    await expect(page.locator('#output')).toContainText('active evidence');
    expect(await page.evaluate(()=>window.pageReads.sort())).toEqual(['active','draft','interrupted']);
    await page.locator('[data-session-id="cold"]').click();
    await expect(page.locator('#output')).toContainText('cold evidence');
    await page.locator('[data-session-id="interrupted"]').click();
    await expect(page.locator('#output')).toContainText('Task interrupted by reload');
    await page.locator('[data-session-id="cold"]').click();
    await expect(page.locator('#output')).toContainText('cold evidence');
    expect(await page.evaluate(()=>window.pageReads.filter(id=>id==='cold'))).toEqual(['cold']);
});

test('large browser sessions append only changed pages, survive aborts, and clean up',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore,SessionRevisionConflict}=await import('/state/store.js');
        const url='data:image/png;base64,iVBORw0KGgo=';
        const record={id:'one',workspaceId:'default',name:'test',connectionId:'',connectionIdentity:'',
            draft:'',revision:0,history:[{role:'system',content:'host'},{role:'user',content:[
                {type:'text',text:'大🙂'.repeat(150000)},{type:'image_url',image_url:{url}}]}],
            transcript:[{type:'assistant',text:'x'.repeat(1024*1024)}],status:'idle'};
        let store=await openStateStore();
        record.revision=await store.commitSession(record,0);
        store.close();
        store=await openStateStore();
        const restored=await store.readSession(record.id);
        const same=JSON.stringify(restored.history)===JSON.stringify(record.history);
        const put=IDBObjectStore.prototype.put;
        let written=0,heads=0,abort=false;
        IDBObjectStore.prototype.put=function(value,...keys){
            if(this.name==='session_pages')written+=value.byteLength;
            if(this.name==='sessions'){
                heads+=JSON.stringify(value).length;
                if(abort){this.transaction.abort();return;}
            }
            return put.call(this,value,...keys);
        };
        record.draft='hello';
        record.revision=await store.commitSession(record,record.revision);
        const idle=written;
        for(let i=0;i<32;i++){
            record.history.push({role:'assistant',content:'x'.repeat(1024)+i});
            record.transcript.push({type:'assistant',text:'y'.repeat(1024)+i});
            record.revision=await store.commitSession(record,record.revision);
        }
        const payload=written;
        const latest=await store.readSession(record.id);
        let conflict=false;
        try{await store.commitSession(restored,restored.revision);}
        catch(error){conflict=error instanceof SessionRevisionConflict;}
        record.history[3].content='uncommitted';
        abort=true;
        let failed=false;
        try{await store.commitSession(record,record.revision);}catch{failed=true;}
        IDBObjectStore.prototype.put=put;
        const previous=await store.readSession(record.id);
        const intact=JSON.stringify(previous)===JSON.stringify(latest);
        const branch={...previous,id:'branch',revision:0};
        branch.revision=await store.commitSession(branch,0,{fork:{id:record.id,revision:record.revision,outputs:[]}});
        const forked=await store.readSession(branch.id);
        const forkOK=JSON.stringify(forked.history)===JSON.stringify(previous.history);
        record.history=[];record.transcript=[];
        record.revision=await store.commitSession(record,record.revision,{clearOutputs:true});
        const empty=await store.readSession(record.id);
        await store.deleteSessions([forked]);
        store.close();
        const count=await new Promise((resolve,reject)=>{
            const open=indexedDB.open('harness_state');
            open.onerror=()=>reject(open.error);
            open.onsuccess=()=>{
                const db=open.result,req=db.transaction('session_pages').objectStore('session_pages').count();
                req.onsuccess=()=>{db.close();resolve(req.result);};
            };
        });
        return {same,idle,payload,heads,conflict,failed,intact,forkOK,empty:empty.history.length,count,
            messages:latest.history.length,last:latest.transcript.at(-1).text.slice(-2)};
    });
    console.log('IDB changed pages (payload bytes, excludes filesystem metadata)',result.payload);
    expect(result).toMatchObject({same:true,idle:0,conflict:true,failed:true,intact:true,forkOK:true,empty:0,count:0,messages:34,last:'31'});
    expect(result.payload).toBeGreaterThan(65536);
    expect(result.payload).toBeLessThan(3*1024*1024);
    expect(result.heads).toBeLessThan(64*1024);
});

test('missing or altered history pages isolate only the affected sessions',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        for(const id of ['missing','damaged','healthy']){
            await store.commitSession({id,workspaceId:'default',name:id,connectionId:'',connectionIdentity:'',
                draft:'',revision:0,history:[{role:'user',content:'x'.repeat(128*1024)}],transcript:[],status:'idle'},0);
        }
        await new Promise((resolve,reject)=>{
            const open=indexedDB.open('harness_state');
            open.onerror=()=>reject(open.error);
            open.onsuccess=()=>{
                const db=open.result,tx=db.transaction('session_pages','readwrite'),pages=tx.objectStore('session_pages');
                pages.delete(['missing','history',0]);
                pages.put(new Uint8Array(32768).fill(121),['damaged','history',1]);
                tx.oncomplete=()=>{db.close();resolve();};
                tx.onabort=()=>reject(tx.error);
            };
        });
        const {sessions,invalidPages}=await store.load();
        const targets=await store.listSessionTargets();
        let rejected=false;
        try{await store.readSession('damaged');}catch{rejected=true;}
        store.close();
        return {sessions:sessions.map(s=>s.id),invalidPages,rejected,targets:targets.length};
    });
    expect(result).toEqual({sessions:['healthy'],invalidPages:2,rejected:true,targets:3});
});
