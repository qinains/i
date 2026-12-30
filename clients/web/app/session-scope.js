import {Service} from './plugins/vendor/cordis.js';
import {hasAdmissionReceipt,holdMessage,releaseMessage} from './event-inbox.js';

export class WorkspaceService extends Service {
    constructor(ctx,{id,Agent}){super(ctx,'workspace');this._state={id,Agent};}
    open(...callbacks){return this._state.Agent.create_workspace(this._state.id,...callbacks);}
}

const OperationComponent={
    name:'browser-operation',inject:['adapter'],
    apply(ctx,{state,method,args,completion,cancellable}){
        completion.started=true;
        let operation;
        try{
            if(state.scope.isClosing()||state.model.revision!==state.scope.revision)throw new Error('Session adapter is closing or retired.');
            operation=Promise.resolve(state.agent[method](...args));
        }catch(error){operation=Promise.reject(error);}
        ctx.effect(()=>()=>{if(cancellable)state.agent.cancel();return operation.catch(()=>{});});
        operation.then(completion.resolve,completion.reject);
    },
};

class AdapterService extends Service {
    constructor(ctx,state){super(ctx,'adapter');this._state=state;}
    _assert(){
        const {scope,model,agent}=this._state;
        if(!agent||scope.isClosing()||model.revision!==scope.revision)throw new Error('Session adapter is closing or retired.');
    }
    _invoke(method,args){this._assert();return this._state.agent[method](...args);}
    async _operation(method,args,cancellable=false){
        this._assert();
        const completion=Promise.withResolvers();completion.promise.catch(()=>{});
        const fiber=this.ctx.use(OperationComponent,{state:this._state,method,args,completion,cancellable});
        try{
            await fiber;
            if(!completion.started)throw new Error('Session adapter is closing or retired.');
            return await completion.promise;
        }finally{await fiber.dispose();}
    }
    run(...args){return this._operation('run',args,true);}
    run_message(...args){return this._operation('run_message',args,true);}
    run_with_memory(...args){return this._operation('run_with_memory',args,true);}
    run_verified(...args){return this._operation('run_verified',args,true);}
    reflect(...args){return this._operation('reflect',args,true);}
    cancel(){this._state.agent?.cancel();}
    set_async_question_handler(callback){
        this._assert();
        this._state.agent.set_async_question_handler?.(callback);
    }
    export_history(){return this._state.agent?this._state.agent.export_history():JSON.stringify(this._state.scope.record.history);}
    forget_credentials(){
        this._invoke('forget_credentials',[]);
        this._state.model.config=null;this._state.scope.configuration=null;
    }
}
for(const method of ['import_history','import_context','validate_projection','new_session','set_plugin_tools','set_system_prompt','set_request_audit',
    'notify_goal','goal_snapshot','goal_review','goal_limits','revise_goal','inject_input','answer_async']){
    Object.defineProperty(AdapterService.prototype,method,{value(...args){return this._invoke(method,args);}});
}
for(const method of ['upload','list_files','export_zip','rewind_file','review_changes']){
    Object.defineProperty(AdapterService.prototype,method,{value(...args){return this._operation(method,args);}});
}

import {historyCheckpoint,rememberProjection} from './state/history-checkpoint.js';
import {acceptOriginals,evidenceReader,originals} from './state/history-evidence.js';

const SessionComponent={
    name:'browser-session',inject:['workspace','sessionRecord','model'],
    async apply(ctx,{scope}){
        const record=ctx.sessionRecord,model=ctx.model;
        let state;
        await ctx.effect(async()=>{
            const agent=await ctx.workspace.open(
                event=>scope.hooks.event(record.id,event),
                (description,force)=>scope.hooks.approve(record.id,description,{force:force===true}),
                archive=>scope.hooks.download(record.id,archive),
                historyCheckpoint(record,async(snapshot,previous)=>{
                    const next=snapshot.context_folds??null,old=record.contextFolds??null;
                    const admission=record.admission;
                    if(admission&&!hasAdmissionReceipt(record)){
                        record.history=previous;
                        throw new Error('Message checkpoint identity mismatch.');
                    }
                    // Retain original evidence hashes, not the packed working placeholders.
                    if(JSON.stringify(old)!==JSON.stringify(next))
                        rememberProjection(record,(await originals(record,previous)).contextFolds??null,next);
                    acceptOriginals(record);
                    record.journal=snapshot.journal;
                    record.contextFolds=next;
                    if(!record.journal)scope.hooks.committed?.(record);
                    if(admission)releaseMessage(record);
                    try{await scope.save(record);}
                    catch(error){
                        if(admission){
                            record.history=previous;record.contextFolds=old;
                            const event=record.eventInbox.find(row=>row.event_id===admission.eventId);
                            holdMessage(record,event,admission.message,admission.queued);
                        }
                        throw error;
                    }
                }),
            );
            state={agent,model,scope};scope.owned.add(state);
            return async()=>{
                try{
                    await agent.close();
                    try{await scope.flush(record.id);}catch(error){scope.errors.push(String(error?.message??error));}
                    agent.free();state.agent=null;model.config=null;scope.owned.delete(state);
                    if(scope.state===state){scope.state=null;scope.onReleased();}
                }catch(error){scope.errors.push(String(error?.message??error));}
            };
        });
        if(scope.isClosing()||model.revision!==scope.revision||ctx.fiber.uid===null)return;
        if(model.config)state.agent.configure(JSON.stringify(model.config));
        if(scope.outputArchive&&typeof state.agent.set_output_archive==='function')
            state.agent.set_output_archive(scope.outputArchive);
        if(scope.hooks.question&&typeof state.agent.set_question_handler==='function')
            state.agent.set_question_handler(spec=>scope.hooks.question(record.id,spec));
        // The host gives each invocation a distinct object, including retries
        // and queued turns. Never infer a group from the last visible message.
        const turns=new WeakMap();
        if(typeof state.agent.set_file_history==='function')state.agent.set_file_history(async (change,marker)=>{
            if(marker){
                if(!turns.has(marker))turns.set(marker,{id:crypto.randomUUID().replaceAll('-',''),next:0});
                const turn=turns.get(marker);
                change={...change,turn:turn.id,position:turn.next++};
            }
            record.fileChanges=[...(record.fileChanges??[]),change].slice(-8);
            await scope.save(record);
        });
        if(record.history.length){
            const history=JSON.stringify(record.history);
            if(typeof state.agent.import_context==='function')state.agent.import_context(history,JSON.stringify(record.contextFolds??null));
            else state.agent.import_history(history);
            const read=evidenceReader(record);
            if(read)state.agent.set_history_reader(read);
        }
        else{record.history=JSON.parse(state.agent.export_history());await scope.save(record);}
        if(scope.isClosing()||model.revision!==scope.revision||ctx.fiber.uid===null)return;
        new AdapterService(ctx,state);scope.state=state;scope.context=ctx;
    },
};

export class SessionScope {
    constructor(parent,{record,hooks,save,flush,isClosing,onReleased,outputArchive}){
        Object.assign(this,{record,hooks,save,flush,onReleased,outputArchive});
        this.parentClosing=isClosing;this.closed=false;this.revision=0;this.configuration=null;
        this.owned=new Set();this.errors=[];this.state=null;
        this.view=parent.isolate('sessionRecord',Symbol(record.id)).isolate('model',Symbol(record.id)).isolate('adapter',Symbol(record.id));
        this.recordLease=this.view.provide('sessionRecord',record);
        this.modelLease=this.view.provide('model',{revision:0,config:null});
        this.fiber=this.view.use(SessionComponent,{scope:this});
    }
    isClosing(){return this.closed||this.parentClosing();}
    async ready(){
        await this.view.fiber.await();
        await this.fiber;
        if(this.isClosing()||this.fiber.uid===null)throw new Error('Session is closing.');
        if(!this.state)throw new Error('Session adapter is not ready.');
        return this.context.adapter;
    }
    async configure(config){
        if(this.isClosing())throw new Error('Session is closing.');
        const serialized=JSON.stringify(config);
        let revision=this.revision;
        if(serialized!==this.configuration||this.fiber.state===3){
            this.cancel();revision=++this.revision;
            const retiring=this.modelLease();
            this.modelLease=this.view.provide('model',{revision:this.revision,config:structuredClone(config)});
            this.configuration=serialized;
            try{
                await Promise.all([this.fiber.update({scope:this}),retiring]);
            }catch(error){
                if(error?.code==='UPDATE_SUPERSEDED'&&revision!==this.revision)throw new Error('Session configuration was superseded.',{cause:error});
                throw error;
            }
        }
        const agent=await this.ready();
        if(revision!==this.revision)throw new Error('Session configuration was superseded.');
        return agent;
    }
    cancel(){for(const state of this.owned)state.agent?.cancel();}
    close(){
        if(this.closing)return this.closing;
        this.closed=true;this.cancel();
        this.closing=(async()=>{
            await this.fiber.dispose();await this.modelLease();await this.recordLease();
            try{await this.flush(this.record.id);}catch(error){this.errors.push(String(error?.message??error));}
            return {closed:this.owned.size===0,errors:[...this.errors],retained:this.owned.size?[this.record.id]:[]};
        })();
        return this.closing;
    }
}
