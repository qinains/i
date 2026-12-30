import {normalizeEndpoint} from './transport.js';
import {canDeferSession,interruptToolViews,validateSession} from './state/records.js';
import {claimTurn,SessionRevisionConflict} from './state/store.js';
import {isTemporaryWorkspace} from './workspaces.js';
import {initializeTitle} from './titles.js';
import {SessionScope,WorkspaceService} from './session-scope.js';
import {interruptedQuestion} from './question-history.js';
export function connectionIdentity(config){return JSON.stringify([normalizeEndpoint(config.base_url,config.protocol),config.model,config.protocol,config.transport]);}
export function checkSessionConnection(record,config,connectionId){
    const identity=connectionIdentity(config);
    if(!record.history.some(m=>m.role==='user'))return identity;
    if(record.connectionId!==connectionId)throw new Error('This conversation belongs to another or deleted connection. Use Settings to explicitly attach the selected connection, or create a new conversation.');
    if(record.connectionIdentity && record.connectionIdentity!==identity)throw new Error('This conversation belongs to another connection/model. Select its original connection or create a new conversation.');
    return identity;
}
export class SessionController {
    constructor(Agent,store,hooks,context){
        if(!context)throw new Error('SessionController requires an application context.');
        this.Agent=Agent;this.store=store;this.hooks=hooks;this.context=context;
        this.records=new Map();this.agents=new Map();this.agentStarts=new Map();this.scopes=new Map();this.workspaces=new Map();
        this.nearLimit=new WeakSet();
        this.reviewNotified=new WeakSet();
        this.deferred=new WeakSet();this.opening=new Map();
        this.remote=new Map();this.writes=new Set();this.hints=new Map();this.syncAbort=new AbortController();
        this.queues=new Map();this.timers=new Map();this.failed=new Map();this.conflicts=new Map();this.closing=false;this.closingSessions=new Set();this.closes=new Map();this.closeResults=new Map();this.shutdownPromise=null;
        context.effect(()=>()=>{this.closing=true;this.syncAbort.abort();clearTimeout(this.syncTimer);this.cancelAll();});
    }
    observeCommits(onChange,canRefresh=()=>true){
        this.onCommit=onChange;this.canRefresh=canRefresh;
        globalThis.addEventListener?.('focus',()=>this.checkHeads(),{signal:this.syncAbort.signal});
        if(typeof BroadcastChannel!=='function'||this.channel)return;
        const channel=this.channel=new BroadcastChannel('harness:session-commits');
        this.context.effect(()=>()=>{channel.close();this.channel=null;});
        channel.onmessage=({data})=>{
            if(typeof data?.id!=='string'||!Number.isSafeInteger(data.revision))return;
            this.hint(data.id,data.revision);
        };
    }
    async checkHeads(){
        if(!this.store.readSessionHead||this.closing||this.checking)return;
        this.checking=true;
        try{
            for(const [id,current] of this.records){
                if(this.closing)break;
                if(isTemporaryWorkspace(current.workspaceId)||this.writes.has(id))continue;
                const head=await this.store.readSessionHead(id);
                if(head?.revision>current.revision)this.hint(id,head.revision);
            }
        }catch(error){this.hooks.error?.(error);}
        finally{this.checking=false;}
    }
    hint(id,revision){
        const head=this.records.get(id)??this.remote.get(id);
        if(this.closing||!head||revision<=head.revision)return;
        this.hints.set(id,Math.max(revision,this.hints.get(id)??0));
        if(!this.syncTimer&&!this.syncing)void this.drainHints();
    }
    async drainHints(){
        this.syncTimer=null;this.syncing=true;
        for(const [id,revision] of [...this.hints]){
            this.hints.delete(id);
            if(this.closing)break;
            try{
                const changed=await this.refreshCommitted(id,revision,this.canRefresh,()=>{
                    if(!this.failed.has(id)&&!this.closingSessions.has(id))this.hint(id,revision);
                });
                if(changed)this.onCommit?.(changed);
            }catch(error){this.hooks.error?.(error);}
        }
        this.syncing=false;
        if(!this.closing&&this.hints.size)this.syncTimer=setTimeout(()=>this.drainHints(),1500);
    }
    #sameSettings(head,raw){
        if(raw.connectionId===head.connectionId&&raw.connectionIdentity===head.connectionIdentity&&
            (raw.mode??'ask')===(head.mode??'ask'))return true;
        if(!this.reviewNotified.has(head)){
            this.reviewNotified.add(head);
            this.hooks.error?.(new Error('A conversation changed connection or approval mode in another tab. Review unsaved work and reload to reopen it. Nothing was replayed.'));
        }
        return false;
    }
    async watchOwner(id,head,sanitize){
        // Wait without polling or holding a workspace lock. Once admitted,
        // read again: another observer may already have recovered the journal.
        const release=await claimTurn(id,this.syncAbort.signal);
        try{
            if(this.closing||this.remote.get(id)!==head||this.records.has(id))return;
            const raw=await this.store.readSession(id);
            if(!raw||raw.id!==id||raw.workspaceId!==head.workspaceId||raw.revision<head.revision||
                this.remote.get(id)!==head||this.closing||!this.#sameSettings(head,raw))return;
            await this.restore([raw],sanitize,[],id);
            const restored=this.records.get(id);
            if(restored){this.remote.delete(id);this.onCommit?.(restored);}
        }finally{release();}
    }
    async refreshCommitted(id,revision,canRefresh=()=>true,retry=()=>{}){
        const current=this.records.get(id),head=current??this.remote.get(id);
        if(!current||revision<=head.revision||isTemporaryWorkspace(head.workspaceId))return;
        const clean=()=>!this.closing&&!this.closingSessions.has(id)&&!this.writes.has(id)
            &&!this.failed.has(id)&&!this.timers.has(id)&&!this.agentStarts.has(id)&&!this.opening.has(id)
            &&this.records.get(id)===current&&(!current||this.deferred.has(current)||canDeferSession(current))
            &&canRefresh(id);
        if(!clean())return retry();
        // A notification is only a hint. Never trust a payload from another tab
        // for history, credentials, approvals, or the identity of a workspace.
        const lazy=this.deferred.has(current)&&this.store.readSessionHead;
        const raw=await (lazy||this.store.readWorkingSession||this.store.readSession)(id);
        if(!raw||raw.id!==id||raw.workspaceId!==head.workspaceId||raw.revision<=head.revision||
            !['idle','interrupted'].includes(raw.status)||raw.journal)return;
        if(!clean())return retry();
        if(!this.#sameSettings(head,raw))return;
        if(lazy){
            if(!raw.deferable)return;
            this.deferred.add(raw);this.records.set(id,raw);
            return raw;
        }
        validateSession(raw);
        const record=(await this.store.prepareSession?.(raw,128*1024*1024))?.record??raw;
        if(record.history.length)this.Agent.validate_history(JSON.stringify(record.history));
        if(!clean())return retry();
        if(record.revision<=head.revision)return;
        if(record.pendingMessages?.length)record.queuePaused=true;
        const scope=this.scopes.get(id);
        this.scopes.delete(id);this.agents.delete(id);
        this.records.set(id,record);this.remote.delete(id);
        if(scope)void scope.close().catch(error=>this.hooks.error?.(error));
        return record;
    }

    async save(record,options){
        if(this.records.has(record.id)&&this.records.get(record.id)!==record&&!this.deferred.has(this.records.get(record.id)))
            throw new SessionRevisionConflict();
        if(this.deferred.has(record))throw new Error('Invalid saved session.');
        // An explicit checkpoint already includes pending edits.
        clearTimeout(this.timers.get(record.id));this.timers.delete(record.id);
        if(isTemporaryWorkspace(record.workspaceId)){record.updatedAt=Date.now();this.hooks.saving?.(record.id,'Temporary — not saved');return;}
        this.hooks.saving?.(record.id,'Saving…');
        const previous=this.queues.get(record.id) ?? Promise.resolve();
        const next=previous.catch(()=>{}).then(async()=>{
            if(this.conflicts.has(record.id))throw this.conflicts.get(record.id);
            // The store snapshots synchronously before its first await.
            try{record.revision=await this.store.commitSession(record,record.revision,{...options,trackCheckpoints:true,
                onNearLimit:()=>this.nearLimit.add(record)});this.failed.delete(record.id);}
            catch(error){this.failed.set(record.id,error);if(error instanceof SessionRevisionConflict)this.conflicts.set(record.id,error);throw error;}
        });
        this.queues.set(record.id,next);
        this.writes.add(record.id);
        try{await next;this.hooks.saving?.(record.id,this.queues.get(record.id)===next&&!this.timers.has(record.id)?
            (this.nearLimit.has(record)?'Saved · Session nearing 64 MiB':'Saved'):'Saving…');}
        catch(error){if(this.queues.get(record.id)===next)this.hooks.saving?.(record.id,'Save failed');this.hooks.error?.(error);throw error;}
        finally{if(this.queues.get(record.id)===next)this.writes.delete(record.id);}
        if(!this.writes.has(record.id)&&canDeferSession(record))
            this.channel?.postMessage({id:record.id,revision:record.revision});
    }
    later(record){
        this.hooks.saving?.(record.id,'Saving…');clearTimeout(this.timers.get(record.id));
        this.timers.set(record.id,setTimeout(()=>{this.timers.delete(record.id);this.save(record).catch(()=>{});},150));
    }
    async flush(id){
        if(id){const record=this.records.get(id);if(this.timers.has(id)||(record&&this.failed.has(id)&&!this.conflicts.has(id))){clearTimeout(this.timers.get(id));this.timers.delete(id);await this.save(record);}await this.queues.get(id);}
        else await Promise.all([...this.records.keys()].map(key=>this.flush(key)));
    }
    async create(workspaceId,name,connectionId='',migration){
        if(this.closing)throw new Error('Session controller is closing.');
        const record={id:crypto.randomUUID(),workspaceId,name,titleSource:'default',connectionId,connectionIdentity:'',mode:'ask',history:[],transcript:[],draft:'',status:'idle',revision:0,journal:null,updatedAt:Date.now()};
        if(migration)record.goal=migration.goal;
        await this.save(record,migration&&{goalRows:migration.goalRows,archiveSource:migration.source});
        this.records.set(record.id,record);return record;
    }
    async fork(source,at,sanitize=()=> '[Saved message]'){
        if(this.closing)throw new Error('Session controller is closing.');
        await this.flush(source.id);
        const branch=JSON.parse(this.Agent.fork_history(JSON.stringify(source.history),JSON.stringify(source.contextFolds??null),at));
        const transcript=branch.history.filter(message=>
            message.role==='assistant'||message.role==='user'&&!message._i_tool_images&&!message._i_verification)
            .slice(-64).flatMap(message=>{
                const text=typeof message.content==='string'?message.content:(Array.isArray(message.content)?
                    message.content.map(part=>part.type==='text'?part.text:part.type==='image_url'?'[Image]':'').join(' '):'');
                return text?[{type:message.role,text:sanitize(text).slice(0,2048)}]:[];
            });
        transcript.push({type:'system',text:'Session forked. Workspace files are unchanged; no tools or approvals were replayed.'});
        const record={id:crypto.randomUUID(),workspaceId:source.workspaceId,name:`${source.name} (branch)`,titleSource:'manual',
            connectionId:source.connectionId,connectionIdentity:source.connectionIdentity,mode:'ask',history:branch.history,
            contextFolds:branch.folds,transcript,
            draft:'',status:'idle',revision:0,journal:null,updatedAt:Date.now()};
        if(source.taskCard!=null)record.taskCard=structuredClone(source.taskCard);
        try{
            await this.save(record,{fork:{id:source.id,revision:source.revision,outputs:branch.outputs}});
        }catch(error){
            this.queues.delete(record.id);this.failed.delete(record.id);this.conflicts.delete(record.id);
            throw error;
        }
        this.records.set(record.id,record);return record;
    }
    async openRecord(id){
        const head=this.records.get(id);
        if(!this.deferred.has(head))return head;
        if(this.opening.has(id))return this.opening.get(id);
        const pending=(async()=>{
            const record=await (this.store.readWorkingSession??this.store.readSession)(id);
            if(!record||record.id!==id||record.revision!==head.revision||record.workspaceId!==head.workspaceId||
                !canDeferSession(record))
                throw new SessionRevisionConflict();
            if(this.closing||this.closingSessions.has(id)||this.records.get(id)!==head)throw new Error('Session is closing.');
            await this.restore([record]);
            return this.records.get(id);
        })();
        this.opening.set(id,pending);
        try{return await pending;}finally{this.opening.delete(id);}
    }
    async restore(records,sanitize=value=>value,deferred=[],leasedId=null){
        for(const head of deferred){
            this.deferred.add(head);
            this.records.set(head.id,head);
        }
        let imageBudget=128*1024*1024;
        for(let record of records){
            let stage='metadata',release;
            try{
                validateSession(record);
                if(record.id!==leasedId&&(record.status==='running'||record.status==='approval'||record.journal)){
                    release=await claimTurn(record.id);
                    if(!release){
                        const {workspaceId,revision,connectionId,connectionIdentity,mode}=record;
                        const metadata={workspaceId,revision,connectionId,connectionIdentity,mode};
                        this.remote.set(record.id,metadata);
                        this.watchOwner(record.id,metadata,sanitize).catch(error=>{
                            if(!this.closing)this.hooks.error?.(error);
                        });
                        continue;
                    }
                }
                stage='attachments';
                const prepared=await this.store.prepareSession?.(record,imageBudget);
                if(prepared){record=prepared.record;imageBudget-=prepared.bytes;}
                if(this.closing||this.closingSessions.has(record.id))continue;
                if(typeof record.step==='string'){
                    const count=Number(/^\[step (\d+)\]$/u.exec(record.step)?.[1]);
                    if(Number.isSafeInteger(count))record.step=count;
                }
                if(record.pendingMessages?.length)record.queuePaused=true;
                // create() persists before lazy agent initialization supplies the system message.
                let recovered=record.history;
                if(record.journal){
                    stage='recovery';recovered=JSON.parse(this.Agent.recover_history(JSON.stringify(record.history),JSON.stringify(record.journal)));
                    if(record.journal.calls.some(call=>['started','executing','finished'].includes(call.status)))record.recoveryApproval=true;
                }else if(recovered.length){
                    stage='history';this.Agent.validate_history(JSON.stringify(recovered));
                }
                stage='title';
                const migrate=!record.titleSource;initializeTitle(record,text=>sanitize(text,record));
                stage='checkpoint';
                const unconfirmed=recoverInbox(record,sanitize);
                if(record.status==='running'||record.status==='approval'||record.journal){
                    const waiting=record.journal?.calls.find(call=>call.status==='waiting_user');
                    if(waiting){
                        const fn=record.journal.assistant.tool_calls.find(call=>call.id===waiting.id)?.function;
                        if(fn?.name==='ask_user'){
                            let spec;
                            try{spec=JSON.parse(fn.arguments);}catch{ /* A broken label must not block recovery. */ }
                            interruptedQuestion(record.transcript,spec,text=>sanitize(text,record));
                        }
                    }
                    record.history=recovered;record.journal=null;record.status='interrupted';
                    for(const line of record.transcript)if(line.pending){line.text+=' [interrupted]';delete line.pending;}
                    interruptToolViews(record);
                    record.transcript.push({type:'system',text:'Task interrupted by reload. No request, approval or tool was automatically repeated.'});await this.save(record);
                }else if(migrate||unconfirmed)await this.save(record);
                this.records.set(record.id,record);
            }catch(error){this.records.delete(record.id);this.hooks.error?.(new Error(`A saved session is invalid or could not be recovered. It was retained in storage, not opened. (stage: ${stage})`));}
            finally{release?.();}
        }
    }
    async agent(record){
        if(this.closing||this.closingSessions.has(record.id))throw new Error('Session is closing.');
        if(this.agents.has(record.id))return this.agents.get(record.id);
        if(this.agentStarts.has(record.id))return this.agentStarts.get(record.id);
        const pending=this.initializeAgent(record);this.agentStarts.set(record.id,pending);
        try{return await pending;}finally{if(this.agentStarts.get(record.id)===pending)this.agentStarts.delete(record.id);}
    }
    async initializeAgent(record){
        const agent=await this.scope(record).ready();
        if(this.closing||this.closingSessions.has(record.id))throw new Error('Session is closing.');
        this.agents.set(record.id,agent);return agent;
    }
    scope(record){
        if(this.deferred.has(record))throw new Error('Invalid saved session.');
        if(this.scopes.has(record.id))return this.scopes.get(record.id);
        if(this.closing||this.closingSessions.has(record.id))throw new Error('Session is closing.');
        if(!this.workspaces.has(record.workspaceId)){
            const view=this.context.isolate('workspace',Symbol(record.workspaceId));
            this.workspaces.set(record.workspaceId,view.use(WorkspaceService,{id:record.workspaceId,Agent:this.Agent}));
        }
        const parent=this.workspaces.get(record.workspaceId).ctx;
        const outputArchive=!isTemporaryWorkspace(record.workspaceId)&&typeof this.store.outputAction==='function'
            ?request=>this.store.outputAction(record.id,request):null;
        const scope=new SessionScope(parent,{record,hooks:this.hooks,save:record=>this.save(record),flush:id=>this.flush(id),outputArchive,
            isClosing:()=>this.closing||this.closingSessions.has(record.id),onReleased:()=>{
                if(this.scopes.get(record.id)===scope)this.agents.delete(record.id);
            }});
        this.scopes.set(record.id,scope);return scope;
    }
    async configure(record,config,connectionId=''){
        const identity=checkSessionConnection(record,config,connectionId);
        const agent=await this.scope(record).configure(config);
        this.agents.set(record.id,agent);
        record.connectionIdentity=identity;return agent;
    }
    cancelAll(){for(const scope of this.scopes.values())scope.cancel();}
    close(id){
        if(this.closes.has(id))return this.closes.get(id);
        this.closingSessions.add(id);
        const closing=(async()=>{
            const errors=[];
            const scope=this.scopes.get(id);
            if(scope)return scope.close();
            try{await this.flush(id);}catch(error){errors.push(String(error?.message??error));}
            return {closed:true,errors,retained:[]};
        })().then(report=>{this.closeResults.set(id,report);return report;});
        this.closes.set(id,closing);return closing;
    }
    shutdown({timeoutMs=10000}={}){
        this.syncAbort.abort();clearTimeout(this.syncTimer);
        if(this.shutdownPromise)return this.shutdownPromise;
        if(!Number.isSafeInteger(timeoutMs)||timeoutMs<1)throw new Error('Invalid shutdown timeout.');
        this.closing=true;
        const ids=new Set([...this.records.keys(),...this.scopes.keys(),...this.agents.keys(),...this.agentStarts.keys(),...this.timers.keys(),...this.queues.keys()]);
        const drained=Promise.all([...ids].map(id=>this.close(id))).then(reports=>({closed:reports.every(report=>report.closed),errors:reports.flatMap(report=>report.errors),retained:reports.flatMap(report=>report.retained)}));
        this.shutdownPromise=new Promise(resolve=>{
            const timer=setTimeout(()=>resolve({closed:false,errors:['Session shutdown timed out; in-use adapters were retained.'],retained:[...ids].filter(id=>!this.closeResults.get(id)?.closed)}),timeoutMs);
            drained.then(report=>{clearTimeout(timer);resolve(report);},error=>{clearTimeout(timer);resolve({closed:false,errors:[String(error?.message??error)],retained:[...ids].filter(id=>!this.closeResults.get(id)?.closed)});});
        });
        return this.shutdownPromise;
    }
}
import {recoverInbox} from './event-inbox.js';
