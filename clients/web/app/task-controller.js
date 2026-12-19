import {claimTurn,withWorkspaceLock} from './state/store.js';
import {connectionIdentity} from './sessions.js';
import {composeDraft,imageDataUrls} from './composer.js';
import {enqueueMessage,removeMessage} from './pending.js';
import {summarizeChanges} from './rewind.js';
import {runPluginTask} from './plugins/agent.js';
import {interruptToolViews} from './state/records.js';
import {reviewGoal} from './goal.js';

export class TaskController {
    #current;
    #approval;
    #question;
    #draining=false;
    #queueSending;
    #view;
    #lock;

    constructor(view,lock=withWorkspaceLock){this.#view=view;this.#lock=lock;}
    get runningId(){return this.#current?.record.id;}
    goalRunning(id){return this.runningId===id&&this.#current?.goal===true&&!this.#current.signal.aborted;}
    goalCandidate(record){
        const task=this.#current;
        if(task?.record!==record||task.phase!=='running'||!task.requestStarted||!task.goalText||task.goal||
            task.signal.aborted||!task.pluginAbort||task.pluginAbort.signal.aborted||task.unsentContext||this.#queueSending)return;
        // A checkpoint can outlive this run. Never mark a later task in the same session.
        return {text:task.goalText,commit:prompt=>{
            if(this.#current!==task||task.signal.aborted||!task.pluginAbort||task.pluginAbort.signal.aborted)return;
            task.goal=true;
            if(task.agent.notify_goal(prompt))task.goalPrompt=prompt;
        }};
    }
    get pendingApproval(){const {id,description}=this.#approval??{};return this.#approval&&{id,description};}
    get pendingQuestion(){const {id,spec}=this.#question??{};return this.#question&&{id,spec};}
    get queueSending(){return this.#queueSending;}
    composerBlocked(id){const task=this.#current;return !!task&&task.record.id===id&&(task.phase==='preparing'||task.phase==='admitting'||!task.message);}
    activity(id,event){
        const task=this.#current;if(task?.record.id!==id)return;
        if(event.type==='resources'&&!event.internal)task.resources=event.data;
        if(event.type==='tool'){
            task.intent=null;
            if(event.name==='shell'){
                try{
                    const args=typeof event.arguments==='string'?JSON.parse(event.arguments):event.arguments;
                    if(typeof args?.description==='string')task.intent=args.description.replace(/\s+/gu,' ').trim().slice(0,120);
                }catch{}
            }
            task.activity=`Tool running: ${event.name}`;
        }
        if(event.type==='tool_result')task.activity=null;
        if(event.type==='stream_start')task.activity='Waiting for model';
        if(event.type==='assistant_delta'||event.type==='reasoning_delta')task.activity='Receiving model response';
        if(event.type==='stream_end'||event.type==='stream_error')task.activity=null;
    }
    sessionActivity(record){
        const current=this.#current?.record.id===record.id?this.#current:null;
        const phase=current?(['question','approval'].includes(current.phase)?current.phase:'running'):'idle';
        return {phase,queued:record.pendingMessages?.length??0};
    }
    jobs(record){
        const task=this.#current;
        const {phase,queued}=this.sessionActivity(record);
        if(phase==='idle')return record.status==='interrupted'
            ?'No live job. Previous execution was interrupted; it was not reattached.':'No live job in this conversation.';
        const descriptions={approval:'Waiting for approval',question:'Waiting for your answer',preparing:'Preparing task',admitting:'Preparing model request',finishing:'Saving result'};
        const seconds=Math.floor((performance.now()-task.started)/1000),minutes=Math.floor(seconds/60);
        return `${descriptions[task.phase]??task.activity??'Working'} · ${minutes?minutes+'m ':''}${seconds%60}s · ${queued} queued`+(task.intent?' · '+task.intent:'');
    }
    ask(id,spec){
        const task=this.#current;
        if(task?.record.id!==id||task.signal.aborted||this.#question||this.#approval)return null;
        task.phase='question';
        return new Promise(resolve=>{this.#question={id,spec,resolve};this.#view.changed();});
    }
    settleQuestion(id,response=null){
        const question=this.#question;
        if(question?.id!==id)return;
        if(response!==null){
            if(response.choice!==undefined&&(!Number.isInteger(response.choice)||response.choice<0||response.choice>=(question.spec.options?.length??0)))return;
            if(response.choice===undefined||response.text!==undefined){
                if(typeof response.text!=='string'||!response.text.trim()||new TextEncoder().encode(response.text.trim()).length>2048||/\p{Cc}/u.test(response.text.trim()))return;
            }
        }
        this.#question=null;
        const task=this.#current;
        if(task?.record.id===id)task.phase='running';
        question.resolve(task?.signal.aborted?null:response);
        this.#view.changed();
    }

    async approve(id,description,{force=false}={}){
        const task=this.#current;
        if(!task||task.record.id!==id||task.signal.aborted||task.pluginAbort?.signal.aborted||task.phase==='approval')return false;
        const {record}=task,sessions=this.#view.sessions();
        if(record.mode==='auto'&&!force&&!record.recoveryApproval){await sessions.save(record);return !task.signal.aborted&&!task.pluginAbort?.signal.aborted;}
        record.status='approval';task.phase='approval';
        await sessions.save(record);
        if(task.signal.aborted||task.pluginAbort?.signal.aborted)return false;
        return new Promise(resolve=>{this.#approval={id,description,resolve};this.#view.changed();});
    }
    settleApproval(allowed,id){
        const approval=this.#approval;
        if(!approval||(id!==undefined&&id!==approval.id))return;
        this.#approval=null;
        const task=this.#current;
        if(task?.record.id===approval.id){task.record.status='running';task.phase='running';}
        approval.resolve(allowed&&!task?.signal.aborted);this.#view.changed();
    }
    adapterCancelled(id){
        const task=this.#current;
        if(task?.record.id!==id||!task?.pluginAbort)return;
        // Adapter retirement also emits this event; only cancel the current plugin invocation.
        task.pluginAbort.abort();this.settleApproval(false,id);
    }
    cancel(id,{pause=false}={}){
        const task=this.#current;
        if(!task||task.record.id!==id||task.signal.aborted)return;
        task.abort.abort();
        if(task.goal&&task.record.goal)task.record.goal.halt='Goal paused. Use /goal resume to continue.';
        task.agent?.cancel();
        if(pause){task.record.queuePaused=true;this.#view.sessions().later(task.record);}
        this.settleApproval(false,id);this.settleQuestion(id);this.#view.changed();
    }

    async run(record,fn,{readOnly=false,runQueue=false,message=false,preparing=false}={}){
        const view=this.#view,sessions=view.sessions();
        if(this.#current||view.blocked())throw new Error('Finish or stop the current task first.');
        if(sessions.conflicts.has(record.id)&&!readOnly)throw new Error('Saving failed. Download a ZIP backup, then reload before running more tools.');
        const abort=new AbortController(),task={record,abort,signal:abort.signal,message,phase:preparing?'preparing':'running',started:performance.now()};
        this.#current=task;view.changed();
        let release;
        try {
            release=await claimTurn(record.id);
            if(!release)throw new Error('This workspace is in use in another window.');
        }catch(error){this.#current=null;view.changed();throw error;}
        try{return await this.#execute(task,fn,{readOnly,runQueue});}
        finally{release();}
    }

    async #execute(task,fn,{readOnly,runQueue}){
        const {record,abort}=task,view=this.#view,sessions=view.sessions();
        record.status='running';view.changed();let succeeded=false;
        try{
            if(!readOnly)await sessions.save(record);
            task.signal.throwIfAborted();
            await this.#lock(record.workspaceId,async()=>{
                if(!readOnly)await sessions.flush(record.id);
                task.signal.throwIfAborted();
                task.agent=await sessions.agent(record);
                task.signal.throwIfAborted();
                await fn(task.agent,task.signal);
            });
            succeeded=!task.signal.aborted;
            if(succeeded&&!readOnly)delete record.recoveryApproval;
        }catch(error){
            if(task.goal&&record.goal&&!task.signal.aborted)record.goal.halt='Task failed. Review the error before /goal resume.';
            record.queuePaused=true;abort.abort();view.append(record,`Error: ${error.message??error}`,'error');
        }
        finally{
            this.settleApproval(false,record.id);this.settleQuestion(record.id);task.phase='finishing';record.status='idle';
            interruptToolViews(record);view.transcriptChanged?.(record);
            if(!readOnly)try{await sessions.save(record);}catch(error){succeeded=false;record.queuePaused=true;view.report(error);}
            if(!task.signal.aborted)try{await view.refresh(task.signal);}catch(error){view.report(error);}
            const backgroundRefresh=task.signal.aborted;
            abort.abort();this.#current=null;view.changed();view.transcriptChanged?.(record);view.focus(record);
            if(backgroundRefresh)view.refresh().catch(view.report);
            if(runQueue&&succeeded&&!record.queuePaused)setTimeout(()=>this.drain(record).catch(view.report),0);
        }
        return succeeded;
    }

    async enqueue(record,text){
        const view=this.#view,{id,config}=view.connection();
        enqueueMessage(record,text,{connectionId:id,connectionIdentity:connectionIdentity(config)});
        this.#clearDraft(record);view.changed();
        try{await view.sessions().save(record);}catch(error){record.queuePaused=true;throw error;}finally{view.changed();}
    }
    async submit(record,text,memoryAttachment=null){
        if(this.#view.blocked()||this.composerBlocked(record.id))throw new Error('Wait for the active operation.');
        if(this.#current&&this.runningId!==record.id)throw new Error('Another conversation is running.');
        if(this.#current||record.pendingMessages?.length){
            if(memoryAttachment)throw new Error('Private memory can only be sent in a new task when the queue is empty.');
            await this.enqueue(record,text);return true;
        }
        if(/^[\/!]/u.test(text.trimStart()))return false;
        await this.send(record,text,structuredClone(record.composerBlocks??[]),null,memoryAttachment);return true;
    }
    async resume(record){
        const sessions=this.#view.sessions();
        if(sessions.conflicts.has(record.id)||record.pendingMessages?.some(entry=>entry.editDraft!=null))return;
        record.queuePaused=false;
        try{await sessions.save(record);}catch(error){record.queuePaused=true;throw error;}finally{this.#view.changed();}
        if(!this.#current)await this.drain(record);
    }
    async pause(record){
        record.queuePaused=true;
        try{await this.#view.sessions().save(record);}finally{this.#view.changed();}
    }
    async drain(record){
        const view=this.#view,sessions=view.sessions();
        if(this.#draining||this.#current||view.blocked())return;
        this.#draining=true;
        try{
            while(!record.queuePaused&&record.pendingMessages?.length&&!this.#current){
                const entry=record.pendingMessages[0];
                if(entry.editDraft!=null){record.queuePaused=true;await sessions.save(record);break;}
                this.#queueSending={id:record.id,messageId:entry.id};view.changed();
                let succeeded=false;
                try{succeeded=await this.send(record,entry.visible,entry.blocks,entry);}
                catch(error){record.queuePaused=true;view.append(record,`Error: ${error.message??error}`,'error');}
                finally{this.#queueSending=null;}
                if(!succeeded){record.queuePaused=true;await sessions.save(record);break;}
            }
        }finally{this.#draining=false;this.#queueSending=null;view.changed();}
    }

    #clearDraft(record){record.draft='';record.composerBlocks=[];this.#view.draftCleared(record);}
    async send(record,visible,blocks,entry=null,memoryAttachment=null,completionPlan=null,{goal=false}={}){
        const view=this.#view,sessions=view.sessions(),composed=composeDraft({composerBlocks:blocks},visible);
        if(!entry)view.title(record,composed.text||'Image');
        if(!view.online())throw new Error('Offline: the unsent message and attachments are retained.');
        view.validateConnection?.();
        return this.run(record,async(_agent,signal)=>{
            this.#current.goal=goal;
            const {id,config}=view.connection();
            if(entry&&(entry.connectionId!==id||entry.connectionIdentity!==connectionIdentity(config)))throw new Error('Queued message belongs to another connection/model. Select its original connection before continuing.');
            const agent=await sessions.configure(record,config,id);this.#current.agent=agent;record.connectionId=id;
            const images=await imageDataUrls(composed.images);
            let manager,store;
            try{({manager,store}=await view.plugins());}catch{view.append(record,'Plugin storage is unavailable; installed plugin tools are disabled.','error');}
            signal.throwIfAborted();
            const memory=memoryAttachment?.take({id,config},view.connection())??[];
            const {draft,composerBlocks}=record;
            if(entry)removeMessage(record,entry.id);
            else{record.queuePaused=false;record.draft='';record.composerBlocks=[];}
            const line={type:'user',text:view.redact(`> ${visible}`)};record.transcript.push(line);
            try{await sessions.save(record);}catch(error){
                record.transcript=record.transcript.filter(item=>item!==line);
                if(entry)(record.pendingMessages??=[]).unshift(entry);
                else{record.draft=draft;record.composerBlocks=composerBlocks;}
                throw error;
            }
            this.#current.phase='admitting';
            if(!entry)view.draftCleared(record);
            view.transcriptChanged(record);if(entry)view.title(record,composed.text||'Image');view.changed();signal.throwIfAborted();
            const task=this.#current;
            if(goal)task.goalPrompt=composed.text;
            else if(!entry&&!memoryAttachment&&completionPlan===null)task.goalText=composed.text;
            const invoke=async(text,attachments=[],notes=[])=>{
                // Adapter disposal cancels its own plugins even after a successful turn.
                const controller=new AbortController();task.pluginAbort=controller;
                const previous=record.fileChanges?.at(-1)?.turn;
                try{
                    await runPluginTask({agent,manager,store,record,text,images:attachments,memory:notes,completionPlan,
                        signal:AbortSignal.any([signal,controller.signal]),
                        approve:(description,options)=>this.approve(record.id,description,options),
                        beforeEffect:()=>sessions.flush(record.id),onUnavailable:id=>view.append(record,`Plugin unavailable: ${id}`,'error')});
                }finally{
                    controller.abort();task.pluginAbort=null;
                    summarizeChanges(record,previous,view.redact);
                }
            };
            try{await invoke(composed.text,images,memory);}
            catch(error){
                if(task.unsentContext){
                    record.transcript=record.transcript.filter(item=>item!==line);
                    if(entry)(record.pendingMessages??=[]).unshift(entry);
                    else{record.draft=draft;record.composerBlocks=composerBlocks;view.draftRestored?.(record);}
                    if(memory.length)view.append(record,'Private memory was not restored. Select it again before sending.','system');
                    view.transcriptChanged(record);
                }
                throw error;
            }
            if(task.goalPrompt)await reviewGoal({record,task,sessions,config,signal,
                canContinue:()=>this.#current===task&&task.phase==='running'&&!record.journal&&!record.queuePaused&&
                    !record.pendingMessages?.length&&!view.blocked()&&view.online()&&view.connection().id===id,
                run:(text,next)=>{
                    view.append(record,`Goal turn ${next.turn}/${next.turns}`,'system');
                    return invoke(text);
                },
            });
        },{runQueue:true,message:true,preparing:true});
    }

    draftContextLimit(id){
        if(this.#current?.record.id===id)this.#current.unsentContext=true;
    }
    requestStarted(id){
        if(this.#current?.record.id===id&&this.#current.phase==='admitting'){
            this.#current.requestStarted=true;
            this.#current.phase='running';this.#view.changed();
        }
    }
}
