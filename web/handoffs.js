export const handoffOutcomes=['completed','blocked','failed','cancelled'];
const encoder=new TextEncoder(),limit=8192;
const address=value=>typeof value==='string'&&value.length>0&&value.length<=128;
function validateText(text){
    if(typeof text!=='string'||!text.trim()||text.includes('\0')||encoder.encode(text).length>limit)throw new Error('Invalid handoff text.');
}
function open(){
    return new Promise((resolve,reject)=>{
        const request=indexedDB.open('harness_handoff',1);
        request.onupgradeneeded=()=>{
            const store=request.result.createObjectStore('tasks',{keyPath:'id'});
            store.createIndex('members','members',{multiEntry:true});
        };
        request.onsuccess=()=>{const db=request.result;db.onversionchange=()=>db.close();resolve(db);};
        request.onerror=()=>reject(request.error);
        request.onblocked=()=>reject(new Error('Handoff storage is unavailable.'));
    });
}
async function transaction(mode,operation){
    const db=await open();
    try{return await new Promise((resolve,reject)=>{
        const tx=db.transaction('tasks',mode),store=tx.objectStore('tasks');
        let value,failure;
        const result=result=>{value=result;};
        const perform=fn=>event=>{
            try{fn(event.target.result);}catch(error){failure=error;tx.abort();}
        };
        tx.oncomplete=()=>resolve(value);tx.onabort=()=>reject(failure??tx.error);
        try{operation(store,result,perform);}catch(error){failure=error;tx.abort();}
    });}finally{db.close();}
}
export function sendHandoff({from,to,text,id=crypto.randomUUID()}){
    validateText(text);
    if(!address(from)||!address(to)||from===to||!address(id)||id.length>64)throw new Error('Invalid handoff address.');
    return transaction('readwrite',(store,result,perform)=>{
        store.get(id).onsuccess=perform(previous=>{
            if(previous){
                if(previous.from!==from||previous.to!==to||previous.text!==text)throw new Error('Handoff ID already used.');
                result(previous);return;
            }
            store.count().onsuccess=perform(count=>{
                if(count>=2000)throw new Error('Handoff inbox is full.');
                const task={id,from,to,text,members:[from,to],status:'queued',created_at:Date.now()};
                store.add(task);result(task);
            });
        });
    });
}
export function listHandoffs(actor){
    if(!address(actor))throw new Error('Invalid handoff address.');
    return transaction('readonly',(store,result,perform)=>{
        store.index('members').getAll(actor).onsuccess=perform(tasks=>result(tasks.sort((a,b)=>b.created_at-a.created_at)));
    });
}
function update(id,actor,change){
    return transaction('readwrite',(store,result,perform)=>{
        store.get(id).onsuccess=perform(task=>{
            if(!task||task.to!==actor)throw new Error('Handoff not found in this inbox.');
            if(change(task))store.put(task);
            result(task);
        });
    });
}
export function acceptHandoff(id,actor){
    return update(id,actor,task=>{
        if(task.accepted_at!=null)return false;
        task.status='accepted';task.accepted_at=Date.now();return true;
    });
}
export function replyToHandoff(id,actor,outcome,text){
    validateText(text);
    if(!handoffOutcomes.includes(outcome))throw new Error('Invalid handoff outcome.');
    return update(id,actor,task=>{
        if(task.accepted_at==null)throw new Error('Accept the handoff before replying.');
        if(task.reply){
            if(task.reply.outcome!==outcome||task.reply.text!==text)throw new Error('Handoff already has a result.');
            return false;
        }
        task.status=outcome;task.reply={outcome,text};task.replied_at=Date.now();return true;
    });
}
