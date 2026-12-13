import {test,expect} from './fixtures.mjs';

test('a stale clear cannot delete other sessions, images or archived evidence',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore,SessionRevisionConflict}=await import('/state/store.js');
        const store=await openStateStore(),other=await openStateStore();
        const image={type:'image_url',image_url:{url:'data:image/png;base64,YQ=='}};
        const row={name:'Saved',workspaceId:'default',connectionId:'',connectionIdentity:'',
            draft:'',status:'idle',revision:0,history:[{role:'user',content:[image]}],transcript:[]};
        for(const id of ['a','b'])await store.commitSession({...row,id},0);
        await store.outputAction('a',{action:'commit',entries:[{id:'a-b-0',tool:'shell',text:'proof',original_bytes:5}]});
        const snapshot=await store.load();
        await other.commitSession({...row,id:'b',draft:'new draft'},1);
        const conflict=await store.deleteSessions(snapshot.sessions).then(()=>false,e=>e instanceof SessionRevisionConflict);
        const kept=await other.load();
        const proof=await other.outputAction('a',{action:'page',id:'a-b-0'});
        await other.commitSession({...row,id:'c'},0);
        await store.deleteSessions(kept.sessions);
        const after=await other.load(),archive=await other.outputAction('a',{action:'list'});
        store.close();other.close();
        return {conflict,kept:kept.sessions.map(s=>[s.id,s.draft]),proof:proof.text,
            remaining:after.sessions.map(s=>s.id),archive:archive.outputs};
    });
    expect(result).toEqual({conflict:true,kept:[['a',''],['b','new draft']],proof:'proof',remaining:['c'],archive:[]});
});

test('Clear saved conversations refuses a newer draft from another window',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    const id=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore(),[row]=(await store.load()).sessions;
        await store.commitSession({...row,draft:'saved elsewhere'},row.revision);
        store.close();return row.id;
    });
    const clear=async()=>{
        await page.locator('#settings-btn').click();
        await page.locator('[data-settings-tab="recovery"]').click();
        page.once('dialog',dialog=>dialog.accept());
        await page.locator('#btn-clear-history').click();
    };
    await clear();
    await expect(page.locator('#settings-modal')).not.toBeVisible();
    await expect(page.locator('#global-error')).toContainText('Session changed in another window');
    expect(await page.evaluate(async id=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore(),saved=await store.readSession(id);
        store.close();return saved.draft;
    },id)).toBe('saved elsewhere');
    await page.reload();
    await expect(page.locator('#status')).toHaveText('Ready');
    await clear();
    await expect.poll(()=>page.evaluate(async id=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore(),{sessions}=await store.load();
        store.close();return sessions.length===1 && sessions[0].id!==id && sessions[0].draft==='';
    },id)).toBe(true);
});
