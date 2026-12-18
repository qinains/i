import {test, expect} from '@playwright/test';
import {test as workspaceTest} from './fixtures.mjs';

test('a stale fork or a missing output leaves no session, image or partial archive',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore,SessionRevisionConflict}=await import('/state/store.js');
        const store=await openStateStore(),other=await openStateStore();
        const image={type:'image_url',image_url:{url:'data:image/png;base64,YQ=='}};
        const row={id:'source',name:'Source',workspaceId:'default',connectionId:'',connectionIdentity:'',
            draft:'',status:'idle',revision:0,history:[{role:'user',content:[image]}],transcript:[]};
        await store.commitSession(row,0);
        await store.outputAction(row.id,{action:'commit',entries:[{id:'a-b-0',tool:'shell',text:'proof',original_bytes:5}]});
        const fork=(id,revision,outputs)=>store.commitSession({...row,id},0,{fork:{id:row.id,revision,outputs}});
        await other.commitSession(row,1);
        const stale=await fork('stale',1,['a-b-0']).then(()=>false,e=>e instanceof SessionRevisionConflict);
        const missing=await fork('missing',2,['a-b-0','dead']).then(()=>false,e=>e.message.includes('missing'));
        await fork('ok',2,['a-b-0','a-b-0']);
        const saved=await store.load();
        const partial=await store.outputAction('missing',{action:'list'});
        await other.deleteSessions([await other.readSession(row.id)]);
        const proof=await store.outputAction('ok',{action:'page',id:'a-b-0'});
        const images=await new Promise((resolve,reject)=>{
            const request=indexedDB.open('harness_state');
            request.onsuccess=()=>{
                const db=request.result,tx=db.transaction('history_images'),keys=tx.objectStore('history_images').getAllKeys();
                tx.oncomplete=()=>{db.close();resolve(keys.result.map(([id])=>id));};
                tx.onabort=()=>reject(tx.error);
            };
        });
        store.close();other.close();
        return {stale,missing,ids:saved.sessions.map(row=>row.id),partial:partial.outputs,proof:proof.text,images};
    });
    expect(result).toEqual({stale:true,missing:true,ids:['ok','source'],partial:[],proof:'proof',images:['ok']});
});

workspaceTest('a changed or absent image blocks only its own session and does not erase it',async({page})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        for(const id of ['healthy','changed','absent']){
            const image={type:'image_url',image_url:{url:'data:image/png;base64,YQ=='}};
            await store.commitSession({id,name:id,workspaceId:'default',connectionId:'',connectionIdentity:'',
                draft:'',status:'idle',revision:0,history:id==='healthy'?[]:[{role:'user',content:[image]}],transcript:[]},0);
        }
        await new Promise((resolve,reject)=>{
            const request=indexedDB.open('harness_state');
            request.onsuccess=()=>{
                const db=request.result,tx=db.transaction('history_images','readwrite'),images=tx.objectStore('history_images');
                const all=images.getAll();
                all.onsuccess=()=>{
                    for(const row of all.result){
                        if(row.sessionId==='changed')images.put({...row,url:'data:image/png;base64,Yg=='});
                        if(row.sessionId==='absent')images.delete([row.sessionId,row.hash]);
                    }
                };
                tx.oncomplete=()=>{db.close();resolve();};tx.onabort=()=>reject(tx.error);
            };
        });
        const {sessions,invalidImages}=await store.load();
        const rejected=await store.readSession('changed').then(()=>false,e=>e.message.includes('invalid'));
        const count=(await store.listSessionTargets()).length;
        store.close();
        return {loaded:sessions.map(s=>s.id),invalidImages,rejected,count};
    });
    expect(result).toEqual({loaded:['healthy'],invalidImages:2,rejected:true,count:3});
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(page.locator('[role=tab][aria-selected=true]')).toHaveAttribute('data-session-id','healthy');
    await expect(page.locator('#global-error')).toContainText('missing or invalid images: 2');
});

test('history images are saved once per session and output search pages by UTF-8 offset',async({page})=>{
    await page.goto('/commands.json');
    const data=await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js');
        const url='data:image/png;base64,iVBORw0KGgo=',image={type:'image_url',image_url:{url}};
        const record={id:'saved',workspaceId:'default',name:'Saved',connectionId:'',connectionIdentity:'',
            draft:'',revision:0,history:[{role:'user',content:[image,image]}],transcript:[],status:'idle'};
        const store=await openStateStore();
        await store.commitSession(record,0);
        await store.commitSession(record,1);
        const restored=await store.readSession(record.id);
        const persisted=await new Promise((resolve,reject)=>{
            const request=indexedDB.open('harness_state');
            request.onerror=()=>reject(request.error);
            request.onsuccess=()=>{
                const db=request.result,tx=db.transaction(['sessions','history_images']);
                const session=tx.objectStore('sessions').get(record.id),blobs=tx.objectStore('history_images').count();
                tx.oncomplete=()=>{resolve({raw:session.result,blobs:blobs.result});db.close();};
            };
        });
        const query='证据 found',offset=65534;
        const prefix='x'.repeat(offset)+query.repeat(6)+'x'.repeat(1024*1024);
        const text=prefix+query+' end',encoder=new TextEncoder(),last=encoder.encode(prefix).length;
        await store.outputAction(record.id,{action:'commit',entries:[{id:'a-b-0',tool:'shell',text,original_bytes:encoder.encode(text).length}]});
        const search=(q,offset=0)=>store.outputAction(record.id,{action:'search_outputs',id:'a-b-0',query:q,offset});
        const first=await search(query),found=await search(query,first.next_offset);
        const missing=await search('absent'),end=await search('found end');
        const span=await store.outputAction(record.id,{action:'page',id:'a-b-0',offset:found.matches[0].offset});
        store.close();
        return {restored,persisted,first,found,span,url,last,missing,end};
    });
    expect(data.restored.history[0].content.map(x=>x.image_url.url)).toEqual([data.url,data.url]);
    expect(data.persisted.blobs).toBe(1);
    expect(JSON.stringify(data.persisted.raw)).not.toContain(data.url);
    expect(data.first.matches).toHaveLength(6);
    expect(data.first.matches[0].offset).toBe(65534);
    expect(data.first.next_offset).toBe(data.last);
    expect(data.found.matches[0].offset).toBe(data.last);
    expect(data.found.next_offset).toBeNull();
    expect(data.missing.matches).toEqual([]);
    expect(data.missing.next_offset).toBeNull();
    expect(data.end.matches[0].offset).toBe(data.last+7);
    expect(data.end.next_offset).toBeNull();
    expect(data.span.text).toBe('证据 found end');
});

for(const oldVersion of [1,2,3,4,5])test(`upgrading a v${oldVersion} browser session preserves history and isolates archive batches`, async ({page,browserName})=>{
    await page.goto('/commands.json');
    const result=await page.evaluate(async({oldVersion,browserName})=>{
        const row={id:'saved',workspaceId:'default',name:'Saved',connectionId:'',connectionIdentity:'',
            draft:'',revision:1,history:[{role:'user',content:'original input'}],transcript:[],status:'idle'};
        await new Promise((resolve,reject)=>{
            const request=indexedDB.open('harness_state',oldVersion);
            request.onupgradeneeded=()=>{
                const db=request.result;
                db.createObjectStore('workspaces',{keyPath:'id'});
                const sessions=db.createObjectStore('sessions',{keyPath:'id'});
                sessions.createIndex('workspaceId','workspaceId');
                sessions.add(row);
                db.createObjectStore('ui',{keyPath:'key'});
                if(oldVersion>=5)db.createObjectStore('session_pages');
                if(oldVersion>=2){
                    const outputs=db.createObjectStore('outputs',{keyPath:['sessionId','id']});
                    outputs.createIndex('sessionId','sessionId');
                    const payload=new TextEncoder().encode('legacy');
                    const stored=browserName==='webkit'?{payload}:{blob:new Blob([payload])};
                    const legacy={sessionId:row.id,id:'a-b-2',tool:'read',bytes:6,original_bytes:6,createdAt:0,order:0};
                    outputs.add({...legacy,...stored});
                    if(oldVersion>=3){
                        const metadata=db.createObjectStore('output_metadata',{keyPath:['sessionId','id']});
                        metadata.createIndex('sessionId','sessionId');metadata.add(legacy);
                    }
                    if(oldVersion>=4){
                        const images=db.createObjectStore('history_images',{keyPath:['sessionId','hash']});
                        images.createIndex('sessionId','sessionId');
                    }
                }
            };
            request.onsuccess=()=>{request.result.close();resolve();};
            request.onerror=()=>reject(request.error);
        });
        const {openStateStore}=await import('/state/store.js');
        let store=await openStateStore();
        await store.outputAction(row.id,{action:'commit',entries:[
            {id:'a-b-0',tool:'read',text:'archive-only evidence',original_bytes:21},
            {id:'a-b-1',tool:'search',text:'second text',original_bytes:11},
        ]});
        store.close();
        store=await openStateStore();
        const original=await store.readSession(row.id);
        const archive=await store.outputAction(row.id,{action:'list'});
        const other=await store.outputAction('other',{action:'page',id:'a-b-0'});
        const page=await store.outputAction(row.id,{action:'page',id:'a-b-0'});
        const legacy=await store.outputAction(row.id,{action:'page',id:'a-b-2'});
        try{await store.commitSession(original,0,{clearOutputs:true});}catch{}
        const afterConflict=await store.outputAction(row.id,{action:'list'});
        await store.deleteSessions([original]);
        const afterDelete=await store.outputAction(row.id,{action:'list'});
        store.close();
        return {original,archive,other,page,legacy,afterConflict,afterDelete};
    },{oldVersion,browserName});
    expect(result.original.history).toEqual([{role:'user',content:'original input'}]);
    expect(result.archive.outputs).toHaveLength(oldVersion===1?2:3);
    expect(JSON.stringify(result.archive)).not.toContain('archive-only evidence');
    expect(result.other).toBeNull();
    expect(result.page.text).toBe('archive-only evidence');
    expect(result.legacy).toEqual(oldVersion>=2?{text:'legacy',next_offset:null}:null);
    expect(result.afterConflict).toEqual(result.archive);
    expect(result.afterDelete.outputs).toEqual([]);
});
