const DB='harness_state';
import {openEvidence,prepareEvidence,writeEvidence,deleteEvidence,forgetEvidence,needsEvidence} from './history-evidence.js';
import {historyLineage,changeToken} from './history-checkpoint.js';
import {transcriptStart,sealTranscript} from './transcript-checkpoint.js';
import {documentParents,acceptedParent,acceptanceEvidence,invalidProof,canDeferSession,validateSession} from './records.js';
import {archiveBatch,archiveFits,archiveWarns,archiveList,archiveMetadata,archivePage,archiveSearch} from './output-archive.js';
import {detachHistoryImages,historyImageReferences,restoreHistoryImage} from './history-images.js';
import {paginate,readPages,writePages,verifyPages,removePages} from './session-pages.js';
// Versions are appended in order. Locate the first evidence segment even in legacy
// documents, without scanning history. Keep every lookup inside the caller's transaction.
function verifyAcceptance(pages,key,row,head,done){
    const id=row?.task?.id;
    if(!Number.isSafeInteger(id)||id<1||!acceptedParent(row,id,head.version)||!Number.isSafeInteger(head.count))return done(false);
    const version=row.accepted.version;
    function find(lo,hi){
        if(lo===hi){
            const range=IDBKeyRange.bound([key,'goal',lo],[key,'goal',head.count]);
            const read=pages.getAll(range,9);
            read.onsuccess=()=>{
                const end=read.result.findIndex(item=>item?.version!==version);
                const evidence=end<0?read.result:read.result.slice(0,end);
                done(lo+evidence.length<=head.count&&acceptanceEvidence(evidence,id,version,lo));
            };
            return;
        }
        const mid=lo+Math.floor((hi-lo)/2),read=pages.get([key,'goal',mid]);
        read.onsuccess=()=>{
            const item=read.result;
            if(item?.index!==mid||!Number.isSafeInteger(item.version))return done(false);
            if(item.version<version)find(mid+1,hi);
            else find(lo,mid);
        };
    }
    if(id>=head.count)return done(false);
    find(id,head.count);
}
const MiB=1024*1024;
const hasFileWrites=history=>Array.isArray(history)&&history.some(m=>m?.role==='tool'&&typeof m.content==='string'&&m.content.startsWith('Wrote '));
async function prepareImages(record,budget){
    validateSession(record);
    const draft=record.composerBlocks??[],queued=record.pendingMessages??[];
    if(!Array.isArray(draft))throw new Error('Invalid saved attachments.');
    const groups=[draft,...queued.map(entry=>entry.blocks)],images=[];let bytes=0;
    if(record.admission)groups.push(record.admission.message.blocks);
    for(const [index,blocks]of groups.entries()){
        let count=0,total=0;
        for(const block of blocks){
            if(!block||typeof block.token!=='string'||!block.token||!['image','text'].includes(block.kind)||block.kind==='text'&&typeof block.text!=='string')throw new Error('Invalid saved attachment.');
            if(block.kind!=='image')continue;
            if(!(block.blob instanceof Blob)||block.blob.size>8*MiB)throw new Error('Invalid or oversized saved image.');
            count++;total+=block.blob.size;bytes+=block.blob.size;images.push(block);
        }
        if((index===0||index>queued.length)&&(count>8||total>16*MiB))throw new Error('Saved draft images exceed the size limit.');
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
export async function openStateStore() {
    const db=await new Promise((resolve,reject)=>{
        const request=indexedDB.open(DB,6);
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
            if(event.oldVersion<5)database.createObjectStore('session_pages');
        };
        request.onsuccess=()=>{request.result.onversionchange=()=>request.result.close();resolve(request.result);};
        request.onerror=()=>reject(new Error('Cannot open browser state storage.'));
        request.onblocked=()=>reject(new Error('Close other app windows to upgrade storage.'));
    });
    const archiveRange=(id,key)=>IDBKeyRange.bound([id,'archive',key,0],[id,'archive',key,Number.MAX_SAFE_INTEGER]);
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
    const cache=new Map();
    function rememberPages(id,digest){
        cache.delete(id);
        cache.set(id,digest);
        if(cache.size>8)cache.delete(cache.keys().next().value);
    }
    async function readSessions(id,defer,lazy=false){
        const checks=new Map(),invalid=new Set(),broken=new Set(),pages=new Map();
        const rows=await new Promise((resolve,reject)=>{
            const tx=db.transaction(['sessions','history_images','session_pages']),sessions=tx.objectStore('sessions'),images=tx.objectStore('history_images');
            const request=id===undefined?sessions.getAll():sessions.get(id);
            request.onsuccess=()=>{
                const rows=id===undefined?request.result:request.result?[request.result]:[];
                for(const row of rows){
                    if(defer?.(row))continue;
                    readPages(tx.objectStore('session_pages'),row,verification=>{
                        if(verification.length)pages.set(row,verification);
                        let refsByHash;
                        try{refsByHash=historyImageReferences(row);}
                        catch{invalid.add(row);return;}
                        const entries=[];
                        for(const [hash,refs] of refsByHash){
                            const blob=images.get([row.id,hash]);
                            entries.push({hash,refs,blob});
                        }
                        if(entries.length)checks.set(row,entries);
                    },()=>broken.add(row));
                }
            };
            tx.oncomplete=()=>resolve(request.result);tx.onabort=()=>reject(tx.error);
        });
        for(const [row,verification] of pages){
            try{rememberPages(row.id,await verifyPages(verification));}
            catch{broken.add(row);}
            pages.delete(row);
        }
        // Verify after the IDB transaction; don't hold it open for crypto or
        // allocate a second encoded copy of every session image at once.
        for(const [row,entries] of checks){
            try{
                for(const {hash,refs,blob} of entries)await restoreHistoryImage(hash,refs,blob.result);
            }catch{invalid.add(row);}
        }
        for(const row of id===undefined?rows:rows?[rows]:[]){
            if(row._pages||invalid.has(row)||broken.has(row))continue;
            try{await openEvidence(db,row,lazy&&canDeferSession(row));}
            catch{broken.add(row);}
        }
        if(id===undefined)return {sessions:rows.filter(row=>!row._pages&&!invalid.has(row)&&!broken.has(row)),invalidImages:invalid.size,invalidPages:broken.size};
        if(broken.size)throw new Error('Invalid saved session.');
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
        async load({lazy=false}={}){
            const [workspaces,settings]=await Promise.all([all('workspaces'),all('ui')]);
            const ui=settings.find(r=>r.key==='main')??null,deferred=[];
            const saved=await readSessions(undefined,row=>{
                if(!lazy||!ui?.activeSessionId||row.id===ui.activeSessionId||!row._pages||!canDeferSession(row))return false;
                try{validateSession({...row,history:[],transcript:[]});}catch{return false;}
                const {id,workspaceId,revision,name,titleText,connectionId,connectionIdentity,mode,status,updatedAt}=row;
                const hasWrites=row._pages.history?row._pages.history.hasWrites!==false:hasFileWrites(row.history);
                deferred.push({id,workspaceId,revision,name,titleText,connectionId,connectionIdentity,mode,status,updatedAt,hasWrites});
                return true;
            },lazy);
            return {workspaces,...saved,ui,deferred};
        },
        readSession,
        // Only this generation of staging keys is protected by Web Locks.
        // A bare UUID may belong to a live importer in an older tab.
        async withGoalImport(id,revision,fn){
            if(!navigator.locks?.request)throw new Error('Safe archive locking unavailable.');
            return navigator.locks.request(`harness:goal-import:${id}`,{ifAvailable:true},async lock=>{
                if(!lock)throw new Error('Archive import active in another window.');
                await write(['sessions','session_pages'],(sessions,_,fail,tx)=>{
                    const read=sessions.get(id);
                    read.onsuccess=()=>{
                        if(!read.result||read.result.revision!==revision||read.result.goal){fail(new SessionRevisionConflict());return;}
                        const range=IDBKeyRange.bound([id,'archive','managed:'],[id,'archive','managed;'],false,true);
                        tx.objectStore('session_pages').delete(range);
                    };
                });
                return fn(`managed:${crypto.randomUUID()}`);
            });
        },
        stageGoal(id,key,revision,rows){
            return write(['sessions','session_pages'],(sessions,_,fail,tx)=>{
                const read=sessions.get(id);
                read.onsuccess=()=>{
                    if(read.result?.revision!==revision||read.result.goal){fail(new SessionRevisionConflict());return;}
                    const pages=tx.objectStore('session_pages');
                    for(const {index,version,text} of rows)pages.add({index,version,text},[id,'archive',key,index]);
                };
            });
        },
        discardGoal(id,key){
            return write(['sessions','session_pages'],(sessions,_,fail,tx)=>{
                const read=sessions.get(id);
                read.onsuccess=()=>{
                    if(read.result?.goal?.webDocument?.archive!==key)tx.objectStore('session_pages').delete(archiveRange(id,key));
                };
            });
        },
        goalRows(id,start,end,revision,archive){
            const prefix=archive?[id,'archive',archive]:[id,'goal'];
            const range=IDBKeyRange.bound([...prefix,start],[...prefix,end],false,true);
            // A different tab can clear and recreate a document under the same page keys.
            return new Promise((resolve,reject)=>{
                const tx=db.transaction(['sessions','session_pages']);
                const head=tx.objectStore('sessions').get(id);
                const pages=tx.objectStore('session_pages'),rows=pages.getAll(range,10);
                rows.onsuccess=()=>{
                    const doc=head.result?.goal?.webDocument;
                    if(!doc||archive||doc.archive||head.result.revision!==revision)return;
                    for(const row of rows.result){
                        if(acceptedParent(row,row?.task?.id,doc.version))verifyAcceptance(pages,id,row,doc,valid=>{
                            if(!valid)row[invalidProof]=true;
                        });
                    }
                };
                tx.onabort=()=>reject(tx.error);
                tx.oncomplete=()=>{
                    if(!head.result?.goal?.webDocument||head.result.goal.webDocument.archive!==archive||head.result.revision!==revision)reject(new SessionRevisionConflict());
                    else resolve(rows.result);
                };
            });
        },
        async readSessionHead(id){
            const row=await fetchOutputs('sessions',s=>s.get(id));
            if(!row)return;
            const {workspaceId,revision,name,titleText,connectionId,connectionIdentity,mode,status,updatedAt}=row;
            const hasWrites=row._pages?.history?row._pages.history.hasWrites!==false:hasFileWrites(row.history);
            return {id:row.id,workspaceId,revision,name,titleText,connectionId,connectionIdentity,mode,status,
                updatedAt,hasWrites,deferable:canDeferSession(row)};
        },
        readWorkingSession:id=>readSessions(id,undefined,true),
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
        async commitSession(snapshot,expectedRevision,{goalRows,acceptTask,archive,archiveSource,revision:importRevision,clearOutputs=false,onNearLimit,fork,trackCheckpoints=false}={}){
            const prior=cache.get(snapshot.id);
            const start=trackCheckpoints?transcriptStart(snapshot.transcript,prior?.transcript?.checkpoint,expectedRevision):0;
            const pending=start?snapshot.transcript.slice(start):snapshot.transcript;
            validateSession({...snapshot,transcript:pending});
            if(fork&&(expectedRevision!==0||clearOutputs||!fork.id||fork.id===snapshot.id||
                !Array.isArray(fork.outputs)||fork.outputs.length>1024||
                !fork.outputs.every(id=>typeof id==='string'&&/^[a-f0-9-]{1,96}$/u.test(id))))
                throw new Error('Invalid archive fork.');
            const view=trackCheckpoints?sealTranscript(snapshot.transcript,expectedRevision+1,start):undefined;
            const marker=historyLineage(snapshot.history,trackCheckpoints);
            const base=prior?.history?.checkpoint;
            const append=!!(marker&&base&&base.revision===expectedRevision&&!clearOutputs&&!fork&&!needsEvidence(snapshot)
                &&(marker.token===base.token||marker.parent===base.token&&marker.offset===base.length));
            const length=snapshot.history.length;
            const token=trackCheckpoints?changeToken(snapshot.fileChanges):undefined;
            const input={...snapshot,transcript:pending,history:append?snapshot.history.slice(base.length):snapshot.history};
            if(token)delete input.fileChanges;
            const copy=structuredClone(input);
            if(token)copy.fileChanges=snapshot.fileChanges;
            const original=copy.history;
            const evidence=await prepareEvidence(snapshot,copy,clearOutputs);
            const history=copy.history;
            const {blobs,logicalBytes,historyBytes}=await detachHistoryImages(copy);
            const retained=append?base.imageBytes:0;
            const hasWrites=(append&&base.hasWrites)||hasFileWrites(history);
            const checkpoint=marker&&!copy._evidence?{token:marker.token,revision:expectedRevision+1,length,
                append,imageBytes:retained+historyBytes,hasWrites}:undefined;
            const changes=token?{token,revision:expectedRevision+1}:undefined;
            const {plan,nearLimit}=await paginate(copy,logicalBytes+retained+(copy._evidence?.bytes??0),prior,checkpoint,view,changes);
            if(plan.history)copy._pages.history.hasWrites=hasWrites;
            let next;
            const stores=['sessions','history_images','session_pages'];
            if(clearOutputs||fork)stores.push('outputs','output_metadata');
            return write(stores,(store,result,fail,tx)=>{
                if(archiveSource){
                    const source=store.get(archiveSource.id);
                    source.onsuccess=()=>{
                        if(expectedRevision!==0||!archiveSource.archive||source.result?.goal?.webDocument?.archive!==archiveSource.archive||
                            source.result.revision!==archiveSource.revision||source.result.workspaceId!==copy.workspaceId)fail(new SessionRevisionConflict());
                    };
                }
                const get=store.get(copy.id);get.onsuccess=()=>{
                    if((get.result?.revision ?? 0)!==expectedRevision||fork&&get.result){fail(new SessionRevisionConflict());return;}
                    if((append&&(get.result?._pages?.history?.root!==prior.history.root||get.result?._evidence))||
                        (start&&get.result?._pages?.transcript?.root!==prior.transcript.root)||
                        (plan.fileChanges?.unchanged&&get.result?._pages?.fileChanges?.root!==prior.fileChanges.root)){
                        fail(new SessionRevisionConflict());return;
                    }
                    const pages=tx.objectStore('session_pages'),old=get.result?.goal?.webDocument,head=copy.goal?.webDocument;
                    if(archive){
                        if(get.result?.goal||importRevision!==expectedRevision||head?.archive!==archive||goalRows||!head.count){
                            fail(new SessionRevisionConflict());return;
                        }
                        // Publish the pointer and session revision only if staging is still complete.
                        const count=pages.count(archiveRange(copy.id,archive));
                        count.onsuccess=()=>{if(count.result!==head.count)fail(new SessionRevisionConflict());};
                    }else if(old?.archive&&!copy.goal)pages.delete(archiveRange(copy.id,old.archive));
                    else if(goalRows){
                        if(old?.archive||head?.archive){fail(new SessionRevisionConflict());return;}
                        if(head?.count!==(old?.count??0)+goalRows.length||head.version!==(old?.version??0)+1){
                            fail(new SessionRevisionConflict());return;
                        }
                        for(const row of goalRows)pages.add(row,[copy.id,'goal',row.index]);
                        // Recheck the same parents at the transaction boundary for both writes.
                        const checkParents=row=>{
                            const ids=documentParents(row.task);
                            if(!ids){
                                fail(new SessionRevisionConflict());return false;
                            }
                            for(const id of ids){
                                const prior=pages.get([copy.id,'goal',id-1]);
                                prior.onsuccess=()=>{
                                    if(prior.result?.task?.id!==id){fail(new SessionRevisionConflict());return;}
                                    verifyAcceptance(pages,copy.id,prior.result,old,valid=>{
                                        if(!valid)fail(new SessionRevisionConflict());
                                    });
                                };
                            }
                            return true;
                        };
                        // Consume resume eligibility atomically with the pre-send checkpoint.
                        const attempt=goalRows[0]?.review;
                        if(attempt?.kind==='attempt'){
                            const id=attempt.id,key=[copy.id,'goal',id-1],target=pages.get(key);
                            target.onsuccess=()=>{
                                const row=target.result;
                                if(row?.task?.id!==id||row.accepted!==undefined||goalRows.length!==1||goalRows[0].version!==head.version){
                                    fail(new SessionRevisionConflict());return;
                                }
                                if(checkParents(row))pages.put({...row,fresh:false},key);
                            };
                        }
                        if(acceptTask){
                            const {id,version}=acceptTask,key=[copy.id,'goal',id-1];
                            const target=pages.get(key);
                            target.onsuccess=()=>{
                                const row=target.result;
                                if(!Number.isSafeInteger(id)||id<1||id>old.count||row?.task?.id!==id||row.accepted!==undefined||version!==head.version||!goalRows.length||
                                    !acceptanceEvidence(goalRows,id,version,old.count)){
                                    fail(new SessionRevisionConflict());return;
                                }
                                if(checkParents(row))pages.put({...row,accepted:{id,version}},key);
                            };
                        }
                    }else if(old&&!copy.goal)pages.delete(IDBKeyRange.bound([copy.id,'goal',0],[copy.id,'goal',Number.MAX_SAFE_INTEGER]));
                    else if(JSON.stringify(old)!==JSON.stringify(head)){fail(new SessionRevisionConflict());return;}
                    writeEvidence(tx.objectStore('session_pages'),copy,get.result,evidence,original,clearOutputs,fail);
                    next=writePages(tx.objectStore('session_pages'),copy.id,plan,get.result,prior);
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
            }).then(revision=>{
                if(clearOutputs)forgetEvidence(snapshot);
                if(Object.keys(next).length)rememberPages(copy.id,next);
                else cache.delete(copy.id);
                if(nearLimit)onNearLimit?.();
                return revision;
            });
        },
        createWorkspace(record){return write('workspaces',store=>store.add(structuredClone(record)));},
        commitWorkspace(record){return write('workspaces',store=>store.put(structuredClone(record)));},
        commitUi(ui){return write('ui',store=>store.put({...structuredClone(ui),key:'main'}));},
        deleteSessions(records){
            // Only delete the revisions the user saw. Check one snapshot at a
            // time; aborting also rolls back earlier deletes and their blobs.
            const targets=records.map(({id,workspaceId,revision})=>({id,workspaceId,revision}));
            return write(['sessions','outputs','output_metadata','history_images','session_pages'],(sessions,_result,fail,tx)=>{
                function next(index){
                    if(index===targets.length)return;
                    const {id,workspaceId,revision}=targets[index],get=sessions.get(id);
                    get.onsuccess=()=>{
                        if(!get.result||get.result.revision!==revision||get.result.workspaceId!==workspaceId){
                            fail(new SessionRevisionConflict());return;
                        }
                        sessions.delete(id);removeOutputs(tx,id);removeHistoryImages(tx,id);
                        removePages(tx.objectStore('session_pages'),id);
                        tx.objectStore('session_pages').delete(IDBKeyRange.bound([id,'archive'],[id,'archive',[]]));
                        tx.objectStore('session_pages').delete(IDBKeyRange.bound([id,'goal',0],[id,'goal',Number.MAX_SAFE_INTEGER]));
                        deleteEvidence(tx.objectStore('session_pages'),id);
                        next(index+1);
                    };
                }
                next(0);
            }).then(()=>{for(const {id} of targets)cache.delete(id);});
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

// Unlike the workspace lock this covers the first and final checkpoints
// as well as model/tool execution. A crashed tab releases its lease.
export function claimTurn(id,signal) {
    if(!globalThis.navigator?.locks?.request)return Promise.resolve(()=>{});
    return new Promise((resolve,reject)=>{
        navigator.locks.request(`harness:turn:${id}`,signal?{signal}:{ifAvailable:true},lock=>{
            if(!lock){resolve(null);return;}
            return new Promise(release=>resolve(release));
        }).catch(reject);
    });
}
