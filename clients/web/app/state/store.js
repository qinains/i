const DB='harness_state';
import {validateSession} from './records.js';
import {archiveBatch,archiveFits,archiveWarns,archiveList,archiveMetadata,archivePage,archiveSearch} from './output-archive.js';
import {detachHistoryImages,historyImageReferences,restoreHistoryImage} from './history-images.js';
const LIMIT=64*1024*1024;
const MiB=1024*1024;
async function prepareImages(record,budget){
    validateSession(record);
    const draft=record.composerBlocks??[],queued=record.pendingMessages??[];
    if(!Array.isArray(draft))throw new Error('Invalid saved attachments.');
    const groups=[draft,...queued.map(entry=>entry.blocks)],images=[];let bytes=0;
    for(const [index,blocks]of groups.entries()){
        let count=0,total=0;
        for(const block of blocks){
            if(!block||typeof block.token!=='string'||!block.token||!['image','text'].includes(block.kind)||block.kind==='text'&&typeof block.text!=='string')throw new Error('Invalid saved attachment.');
            if(block.kind!=='image')continue;
            if(!(block.blob instanceof Blob)||block.blob.size>8*MiB)throw new Error('Invalid or oversized saved image.');
            count++;total+=block.blob.size;bytes+=block.blob.size;images.push(block);
        }
        if(index===0&&(count>8||total>16*MiB))throw new Error('Saved draft images exceed the size limit.');
    }
    if(bytes>budget)throw new Error('Saved images exceed the restore memory budget.');
    const copies=[];
    // WebKit may retire IDB-backed blobs when autosave replaces their record.
    for(const block of images)copies.push(new Blob([await block.blob.arrayBuffer()],{type:block.blob.type}));
    for(const [index,block]of images.entries())block.blob=copies[index];
    return {record,bytes};
}
export class SessionRevisionConflict extends Error {
    constructor(){super('Session changed in another window. Reload before continuing; your draft is not overwritten.');}
}
function checked(record,logicalImageBytes) {
    const bytes=new Blob([JSON.stringify(record)]).size+logicalImageBytes;
    if(bytes>LIMIT) throw new Error('Session exceeds 64 MiB; previous checkpoint retained. Start a new conversation.');
    return bytes;
}
export async function openStateStore() {
    const db=await new Promise((resolve,reject)=>{
        const request=indexedDB.open(DB,4);
        request.onupgradeneeded=event=>{
            const database=request.result;
            if(event.oldVersion<1){
                database.createObjectStore('workspaces',{keyPath:'id'});
                const sessions=database.createObjectStore('sessions',{keyPath:'id'});sessions.createIndex('workspaceId','workspaceId');
                database.createObjectStore('ui',{keyPath:'key'});
            }
            if(event.oldVersion<2){
                const outputs=database.createObjectStore('outputs',{keyPath:['sessionId','id']});
                outputs.createIndex('sessionId','sessionId');
            }
            if(event.oldVersion<3){
                const metadata=database.createObjectStore('output_metadata',{keyPath:['sessionId','id']});
                metadata.createIndex('sessionId','sessionId');
                if(event.oldVersion===2){
                    const scan=request.transaction.objectStore('outputs').openCursor();
                    scan.onsuccess=()=>{
                        const cursor=scan.result;
                        if(cursor){metadata.add(archiveMetadata(cursor.value));cursor.continue();}
                    };
                }
            }
            if(event.oldVersion<4){
                const images=database.createObjectStore('history_images',{keyPath:['sessionId','hash']});
                images.createIndex('sessionId','sessionId');
            }
        };
        request.onsuccess=()=>{request.result.onversionchange=()=>request.result.close();resolve(request.result);};
        request.onerror=()=>reject(new Error('Cannot open browser state storage.'));
        request.onblocked=()=>reject(new Error('Close other app windows to upgrade storage.'));
    });
    async function write(name,fn) {
        return new Promise((resolve,reject)=>{
            const tx=db.transaction(name,'readwrite');let failure,result;
            tx.oncomplete=()=>resolve(result);
            tx.onabort=()=>reject(failure ?? tx.error ?? new Error('State transaction aborted.'));
            tx.onerror=()=>{};
            try{fn(tx.objectStore(Array.isArray(name)?name[0]:name),value=>{result=value;},error=>{failure=error;tx.abort();},tx);}catch(error){failure=error;tx.abort();}
        });
    }
    async function all(name) {
        return new Promise((resolve,reject)=>{const tx=db.transaction(name);const request=tx.objectStore(name).getAll();tx.oncomplete=()=>resolve(request.result);tx.onabort=()=>reject(tx.error);});
    }
    async function readSessions(id){
        const checks=new Map(),invalid=new Set();
        const rows=await new Promise((resolve,reject)=>{
            const tx=db.transaction(['sessions','history_images']),sessions=tx.objectStore('sessions'),images=tx.objectStore('history_images');
            const request=id===undefined?sessions.getAll():sessions.get(id);
            request.onsuccess=()=>{
                const rows=id===undefined?request.result:request.result?[request.result]:[];
                for(const row of rows){
                    let refsByHash;
                    try{refsByHash=historyImageReferences(row);}
                    catch{invalid.add(row);continue;}
                    const entries=[];
                    for(const [hash,refs] of refsByHash){
                        const blob=images.get([row.id,hash]);
                        entries.push({hash,refs,blob});
                    }
                    if(entries.length)checks.set(row,entries);
                }
            };
            tx.oncomplete=()=>resolve(request.result);tx.onabort=()=>reject(tx.error);
        });
        // Verify after the IDB transaction; don't hold it open for crypto or
        // allocate a second encoded copy of every session image at once.
        for(const [row,entries] of checks){
            try{
                for(const {hash,refs,blob} of entries)await restoreHistoryImage(hash,refs,blob.result);
            }catch{invalid.add(row);}
        }
        if(id===undefined)return {sessions:rows.filter(row=>!invalid.has(row)),invalidImages:invalid.size};
        if(invalid.size)throw new Error('Session image blob is missing or invalid.');
        return rows;
    }
    const readSession=id=>readSessions(id);
    function fetchOutputs(name,requestFor){
        return new Promise((resolve,reject)=>{
            const tx=db.transaction(name),request=requestFor(tx.objectStore(name));
            tx.oncomplete=()=>resolve(request.result);tx.onabort=()=>reject(tx.error);
        });
    }
    function removeOutputs(tx,id){
        for(const name of ['outputs','output_metadata']){
            const store=tx.objectStore(name),request=store.index('sessionId').openKeyCursor(IDBKeyRange.only(id));
            request.onsuccess=()=>{
                const cursor=request.result;
                if(cursor){store.delete(cursor.primaryKey);cursor.continue();}
            };
        }
    }
    function removeHistoryImages(tx,id,keep=new Set()){
        const store=tx.objectStore('history_images'),request=store.index('sessionId').openKeyCursor(IDBKeyRange.only(id));
        request.onsuccess=()=>{
            const cursor=request.result;
            if(cursor){
                if(!keep.has(cursor.primaryKey[1]))store.delete(cursor.primaryKey);
                cursor.continue();
            }
        };
    }
    // Fork the snapshot and its evidence in the same transaction. A quota
    // error or a concurrent change must never expose an incomplete branch.
    function forkOutputs(tx,source,target,fail){
        const sessions=tx.objectStore('sessions'),get=sessions.get(source.id);
        get.onsuccess=()=>{
            if(!get.result||get.result.revision!==source.revision||get.result.workspaceId!==target.workspaceId){
                fail(new SessionRevisionConflict());return;
            }
            const outputs=tx.objectStore('outputs'),metadata=tx.objectStore('output_metadata');
            for(const id of new Set(source.outputs)){
                const entry=outputs.get([source.id,id]);
                entry.onsuccess=()=>{
                    if(!entry.result){fail(new Error('Cannot fork: referenced tool output is missing.'));return;}
                    const copy={...entry.result,sessionId:target.id};
                    outputs.add(copy);metadata.add(archiveMetadata(copy));
                };
            }
        };
    }
    return {
        async load(){const [workspaces,saved,ui]=await Promise.all([all('workspaces'),readSessions(),all('ui')]);return {workspaces,...saved,ui:ui.find(r=>r.key==='main') ?? null};},
        readSession,
        listSessionTargets(){
            return new Promise((resolve,reject)=>{
                const tx=db.transaction('sessions'),request=tx.objectStore('sessions').openCursor(),targets=[];
                request.onsuccess=()=>{const cursor=request.result;if(cursor){const {id,name,workspaceId}=cursor.value;targets.push({id,name,workspaceId});cursor.continue();}};
                tx.oncomplete=()=>resolve(targets);tx.onabort=()=>reject(tx.error);
            });
        },
        async prepareSession(record,budget){
            try{return await prepareImages(record,budget);}
            catch(error){
                if(error.name!=='NotFoundError')throw error;
                const fresh=await readSession(record.id);
                if(!fresh||fresh.revision!==record.revision)throw error;
                return prepareImages(fresh,budget);
            }
        },
        async commitSession(snapshot,expectedRevision,{clearOutputs=false,onNearLimit,fork}={}){
            validateSession(snapshot);
            if(fork&&(expectedRevision!==0||clearOutputs||!fork.id||fork.id===snapshot.id||
                !Array.isArray(fork.outputs)||fork.outputs.length>1024||
                !fork.outputs.every(id=>typeof id==='string'&&/^[a-f0-9-]{1,96}$/u.test(id))))
                throw new Error('Invalid archive fork.');
            const copy=structuredClone(snapshot);
            const {blobs,logicalBytes}=await detachHistoryImages(copy);
            const bytes=checked(copy,logicalBytes);
            return write(clearOutputs||fork?['sessions','history_images','outputs','output_metadata']:['sessions','history_images'],(store,result,fail,tx)=>{
                const get=store.get(copy.id);get.onsuccess=()=>{
                    if((get.result?.revision ?? 0)!==expectedRevision||fork&&get.result){fail(new SessionRevisionConflict());return;}
                    if(fork)forkOutputs(tx,fork,copy,fail);
                    if(clearOutputs){
                        removeOutputs(tx,copy.id);
                        removeHistoryImages(tx,copy.id,new Set(blobs.map(blob=>blob.hash)));
                    }
                    const images=tx.objectStore('history_images');
                    for(const blob of blobs){
                        const exists=images.getKey([copy.id,blob.hash]);
                        exists.onsuccess=()=>{if(exists.result===undefined)images.add(blob);};
                    }
                    copy.revision=expectedRevision+1;copy.updatedAt=Date.now();store.put(copy);result(copy.revision);
                };
            }).then(revision=>{if(bytes>=LIMIT*0.8)onNearLimit?.();return revision;});
        },
        createWorkspace(record){return write('workspaces',store=>store.add(structuredClone(record)));},
        commitWorkspace(record){return write('workspaces',store=>store.put(structuredClone(record)));},
        commitUi(ui){return write('ui',store=>store.put({...structuredClone(ui),key:'main'}));},
        deleteSessions(records){
            // Only delete the revisions the user saw. Check one snapshot at a
            // time; aborting also rolls back earlier deletes and their blobs.
            const targets=records.map(({id,workspaceId,revision})=>({id,workspaceId,revision}));
            return write(['sessions','outputs','output_metadata','history_images'],(sessions,_result,fail,tx)=>{
                function next(index){
                    if(index===targets.length)return;
                    const {id,workspaceId,revision}=targets[index],get=sessions.get(id);
                    get.onsuccess=()=>{
                        if(!get.result||get.result.revision!==revision||get.result.workspaceId!==workspaceId){
                            fail(new SessionRevisionConflict());return;
                        }
                        sessions.delete(id);removeOutputs(tx,id);removeHistoryImages(tx,id);
                        next(index+1);
                    };
                }
                next(0);
            });
        },
        async outputAction(id,{action,entries,start,id:outputId,offset,limit,query,tail}){
            if(action==='list'||action==='outputs'){
                return archiveList(await fetchOutputs('output_metadata',store=>store.index('sessionId').getAll(id)),start);
            }
            if(action==='page'||action==='search_outputs'){
                if(typeof outputId!=='string'||!/^[a-f0-9-]{1,96}$/u.test(outputId))return null;
                const entry=await fetchOutputs('outputs',store=>store.get([id,outputId]));
                return action==='page'?archivePage(entry,offset,limit,tail):archiveSearch(entry,query,offset);
            }
            if(action==='commit'){
                const batch=archiveBatch(id,entries);
                return write(['outputs','sessions','output_metadata'],(store,result,fail,tx)=>{
                    const session=tx.objectStore('sessions').getKey(id);
                    session.onsuccess=()=>{
                        if(session.result==null){fail(new Error('The saved session no longer exists.'));return;}
                        const metadata=tx.objectStore('output_metadata'),get=metadata.index('sessionId').getAll(id);
                        get.onsuccess=()=>{
                            if(!archiveFits(get.result,batch)){fail(new Error('Tool output archive is full.'));return;}
                            for(const entry of batch){store.add(entry);metadata.add(archiveMetadata(entry));}
                            result({near_limit:archiveWarns(get.result,batch)});
                        };
                    };
                });
            }
            throw new Error('Unsupported output archive operation.');
        },
        close(){db.close();},
    };
}
export async function withWorkspaceLock(id,fn) {
    if(!navigator.locks?.request) throw new Error('This browser does not support safe workspace locking.');
    return navigator.locks.request(`harness:workspace:${id}`,{ifAvailable:true},lock=>{
        if(!lock) throw new Error('This workspace is in use in another window.');return fn();
    });
}
