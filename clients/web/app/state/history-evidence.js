// Archive handles are host-owned. A serialized record cannot choose a
// different session's evidence or supply an executable history reader.
const handles=new WeakMap();
const encoder=new TextEncoder();
const digest=async bytes=>Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',bytes)),
    b=>b.toString(16).padStart(2,'0')).join('');
const invalid=()=>new Error('Invalid saved session.');
const key=id=>[id,'evidence',0];

export function evidenceReader(record){
    const handle=handles.get(record);
    if(!handle)return;
    return async editing=>{
        const data=await handle.read();
        if(editing)handle.pending=JSON.parse(data);
        return data;
    };
}

export function acceptOriginals(record){
    const handle=handles.get(record);
    if(!handle?.pending)return false;
    if(!Object.entries(handle.pending).every(([i,text])=>record.history[i]?.content===text))return false;
    forgetEvidence(record);
    return true;
}

async function transform(record,archive){
    const {default:init,BrowserAgent}=await import('../pkg/i.js');
    await init();
    return JSON.parse(BrowserAgent.split_history(JSON.stringify(record.history),
        JSON.stringify(record.contextFolds??{}),archive));
}

export async function originals(record,previousHistory=record.history){
    const handle=handles.get(record);
    if(!handle)return record;
    const {history,folds}=await transform({...record,history:previousHistory},
        handle.pending?JSON.stringify(handle.pending):await handle.read());
    return {...record,history,contextFolds:folds};
}

export async function replaceWorking(record,source,save){
    const handle=handles.get(record),previous=record.history;
    record.history=source.history;
    forgetEvidence(record);
    try{await save();}
    catch(error){
        record.history=previous;
        if(handle)handles.set(record,handle);
        throw error;
    }
}

export function forgetEvidence(record){
    handles.delete(record);
}

function workingRows(record,indexes){
    return indexes.map(index=>{
        const row=record.history[index];
        if(!Number.isSafeInteger(index)||index<1||!row)throw invalid();
        return [index,row.role,row.tool_call_id,row.content];
    });
}

function seal(record,indexes){
    return digest(encoder.encode(JSON.stringify([record.id,record.workspaceId,record.contextFolds,workingRows(record,indexes)])));
}

export async function openEvidence(db,record,lazy){
    if(!Object.hasOwn(record,'_evidence'))return;
    const manifest=record._evidence;
    delete record._evidence;
    const {id}=record;
    const {indexes,bytes,root,working}=manifest;
    if(!Array.isArray(indexes)||!indexes.length||indexes.length>record.history.length||
        !Number.isSafeInteger(bytes)||bytes<=0||bytes>64*1024*1024||
        working!==await seal(record,indexes))throw invalid();
    const read=async()=>{
        const payload=await new Promise((resolve,reject)=>{
            const tx=db.transaction('session_pages');
            const get=tx.objectStore('session_pages').get(key(id));
            tx.oncomplete=()=>resolve(get.result);tx.onabort=()=>reject(tx.error);
        });
        if(!(payload instanceof Uint8Array)||payload.length!==bytes||await digest(payload)!==root)throw invalid();
        return new TextDecoder('utf-8',{fatal:true}).decode(payload);
    };
    handles.set(record,{read,manifest,rows:workingRows(record,indexes)});
    if(!lazy){
        Object.assign(record,await originals(record));
        forgetEvidence(record);
    }
}

export function needsEvidence(record){
    return handles.has(record)||!!(record.status==='idle'&&!record.journal&&record.contextFolds&&Object.keys(record.contextFolds).length);
}

export async function prepareEvidence(record,copy,clear){
    delete copy._evidence;
    if(clear)return;
    const handle=handles.get(record);
    if(handle){
        const {manifest}=handle;
        if(JSON.stringify(workingRows(copy,manifest.indexes))!==JSON.stringify(handle.rows))throw invalid();
        copy._evidence={...manifest,working:await seal(copy,manifest.indexes)};
        return;
    }
    if(copy.status!=='idle'||copy.journal||!copy.contextFolds||!Object.keys(copy.contextFolds).length)return;
    let chars=0;
    for(const row of copy.history){
        if((row?.role==='tool'||row?.role==='assistant')&&typeof row.content==='string')chars+=row.content.length;
    }
    if(chars<16384)return;
    // Legacy projections may not be valid against this history. A cache miss
    // must not prevent a complete original checkpoint.
    let split;
    try{split=await transform(copy);}catch{return;}
    if(!split.evidence)return;
    const payload=encoder.encode(JSON.stringify(split.evidence));
    if(payload.length<64*1024)return;
    const indexes=Object.keys(split.evidence).map(Number);
    copy.history=split.history;
    copy.contextFolds=split.folds;
    const working=await seal(copy,indexes);
    copy._evidence={indexes,bytes:payload.length,root:await digest(payload),working};
    return payload;
}

export function writeEvidence(store,copy,previous,payload,history,clear,fail){
    const address=key(copy.id);
    if(copy._evidence&&previous?._evidence?.root===copy._evidence.root){
        const check=store.getKey(address);
        check.onsuccess=()=>{if(check.result===undefined)fail(invalid());};
        return;
    }
    // A cloned working record loses its host-owned handle. Never let a
    // placeholder overwrite the authoritative text, even on a valid revision.
    if(previous?._evidence&&!clear){
        const check=store.get(address);
        check.onsuccess=()=>{
            try{
                const evidence=JSON.parse(new TextDecoder('utf-8',{fatal:true}).decode(check.result));
                for(const index of previous._evidence.indexes){
                    if(typeof evidence[index]!=='string'||evidence[index]!==history[index]?.content)throw invalid();
                }
            }catch{fail(invalid());}
        };
    }
    if(payload)store.put(payload,address);
    else if(copy._evidence)fail(invalid());
    else if(previous?._evidence)store.delete(address);
}

export function deleteEvidence(store,id){store.delete(key(id));}
