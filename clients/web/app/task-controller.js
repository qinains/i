import {claimTurn,withWorkspaceLock} from './state/store.js';
import {checkSessionConnection,connectionIdentity} from './sessions.js';
import {composeDraft,imageDataUrls} from './composer.js';
import {enqueueMessage,removeMessage} from './pending.js';
import {summarizeChanges} from './rewind.js';
import {runPluginTask} from './plugins/agent.js';
import {interruptToolViews} from './state/records.js';
import {reviewGoal} from './goal.js';
import {answerText,questionText,questionSummary} from './question-history.js';
import {closeToolBatch,harnessEvent,holdMessage,releaseMessage} from './event-inbox.js';

export function liveCommand(text){
    return /^\/(steer|supplement)(?=\s|$)/u.exec(text.trimStart())?.[1];
}

export class TaskController {
    #current;
    #approval;
    #question;
    #draining=false;
    #queueSending;
    #view;
    #lock;

    constructor(view,lock=withWorkspaceLock){this.#view=view;this.#lock=lock;}
    #event(task,kind,data){
        if(kind==='approval_denied')task.denied=true;
        if(!task.private)return harnessEvent(task.record,task.turnId,kind,{
            goal:task.goal?(task.originalGoal??task.record.goal):null,
            callId:kind.startsWith('approval_')||kind==='question_created'?task.activeCall:null,toolName:task.toolName,...data,
        });
    }
    async #persistInput(task,kind,data,receipt){
        const {record,input}=task,view=this.#view;
        try{
            const event=this.#event(task,kind,data);
            input.pending.push(event);
            await view.sessions().save(record);
            receipt.resolve(event.event_id);
            return true;
        }catch(error){
            receipt.resolve(null);
            record.queuePaused=true;
            view.report(error);
            return false;
        }
    }
    network(online){
        const task=this.#current;
        if(!task?.input||task.signal.aborted)return;
        task.offlineSince=online?null:task.offlineSince??performance.now();
        this.#event(task,online?'network_restored':'network_lost');
        this.#view.sessions().later(task.record);
    }
    get runningId(){return this.#current?.record.id;}
    goalRunning(id){return this.runningId===id&&this.#current?.goal===true&&!this.#current.signal.aborted;}
    liveGoal(record){
        const task=this.#current;
        if(task?.record===record&&this.goalRunning(record.id)&&['running','question','approval'].includes(task.phase)&&
            task.requestStarted&&task.input?.turn&&task.pluginAbort&&!task.pluginAbort.signal.aborted&&!task.unsentContext&&
            !task.appendWrite&&!task.appendFailed&&task.goalPrompt&&!this.#view.sessions().conflicts.has(record.id)&&
            (task.extension?.updated??task.originalGoal)===record.goal)return task;
    }
    freezeGoal(record,task){
        if(task.revised)return;
        if(!task.agent.revise_goal?.(task.input.turn))
            throw new Error('Goal input closed. Review /goal before appending again.');
        task.revised=true;
        this.#revokeApproval(task);
        this.settleQuestion(record.id);
        this.#view.changed();
    }
    goalCandidate(record){
        const task=this.#current;
        if(task?.record!==record||task.phase!=='running'||!task.requestStarted||!task.goalText||task.goal||task.intervened||
            task.signal.aborted||!task.pluginAbort||task.pluginAbort.signal.aborted||task.unsentContext||this.#queueSending)return;
        // A checkpoint can outlive this run. Never mark a later task in the same session.
        return {text:task.goalText,commit:prompt=>{
            if(this.#current!==task||task.signal.aborted||!task.pluginAbort||task.pluginAbort.signal.aborted)return;
            task.goal=true;
            if(task.agent.notify_goal(prompt)){task.goalPrompt=prompt;task.originalGoal=record.goal;}
        }};
    }
    get pendingApproval(){return this.#approval?.request;}
    get pendingQuestion(){const {id,spec}=this.#question??{};return this.#question&&{id,spec};}
    #dialogue(record,spec,response,questionId=spec.id){
        const view=this.#view;
        const text=response?answerText(spec,response,view.skipped?.()):questionText(spec);
        const dialogueKey=this.#current.turnId+':'+questionId;
        view.append(record,view.redact(text),response?'user':'system',response?'answer':'question',
            response?.skip?{dialogueKey,skipped:true}:{dialogueKey});
    }
    questions(record){
        const task=this.#current,pending=new Set();
        if(task?.record===record){
            for(const spec of this.asyncQuestions(record))pending.add(task.turnId+':'+spec.id);
            if(this.#question)pending.add(task.turnId+':'+this.#question.questionId);
        }
        return questionSummary(record.transcript,pending);
    }
    asyncQuestions(record){
        const task=this.#current;
        if(!task?.input||task.record!==record||task.revised||task.signal.aborted||task.pluginAbort?.signal.aborted)return [];
        return task.input.questions.slice();
    }
    waitingForAnswers(record){
        return !!this.asyncQuestions(record).length&&this.#current.input.waiting===true;
    }
    answerAsync(record,spec,response){
        if(!this.asyncQuestions(record).includes(spec)||!response||typeof response!=='object')return false;
        const task=this.#current,{input,agent}=task;
        if(!input.stillSelected()||this.#view.sessions().conflicts.has(record.id))return false;
        const {choice,text,skip}=response;
        if(skip===true){
            if(Object.keys(response).length!==1)return false;
        }else{
            if(Object.keys(response).some(key=>key!=='choice'&&key!=='text'))return false;
            if(choice!==undefined&&(!Number.isInteger(choice)||choice<0||choice>=spec.options.length))return false;
            if((choice===undefined||text!==undefined)&&(typeof text!=='string'||!text.trim()||
                new TextEncoder().encode(text.trim()).length>2048||/\p{Cc}/u.test(text.trim())))return false;
        }
        const receipt=Promise.withResolvers();
        if(!agent.answer_async(spec.turn,spec.id,JSON.stringify(response),receipt.promise))return false;
        input.questions.splice(input.questions.indexOf(spec),1);
        if(spec.kind!=='optional')this.#revokeApproval(task);
        task.intervened=true;
        input.waiting=false;
        this.#dialogue(record,spec,response);
        this.#view.append(record,'Reply queued for the next safe input boundary.','system');
        this.#persistInput(task,skip?'question_skipped':'question_answered',{
            questionId:spec.id,interrupts:spec.kind!=='optional',text:this.#view.redact(answerText(spec,response,this.#view.skipped?.())),
        },receipt);
        this.#view.changed();
        return true;
    }
    get queueSending(){return this.#queueSending;}
    composerBlocked(id){const task=this.#current;return !!task&&task.record.id===id&&(task.phase==='preparing'||task.phase==='admitting'||!task.message);}
    activity(id,event){
        const task=this.#current;if(task?.record.id!==id)return;
        if(event.type==='await_answers'&&task.input?.turn===event.turn&&task.input){
            task.input.waiting=true;this.#view.changed();return;
        }
        if(event.type==='live_input'){
            const input=task.input;
            if(!input||!Number.isSafeInteger(event.turn)||event.turn<1)return;
            if(!input.turn&&event.included===0)input.turn=event.turn;
            if(event.turn===input.turn&&Number.isSafeInteger(event.included)&&event.included>0&&event.included<=input.pending.length){
                for(const row of input.pending.splice(0,event.included)){
                    row.status='included';row.consumed=true;input.included.push(row);
                }
                input.waiting=false;
                this.#view.append(task.record,`Included in local context: ${event.included} live message(s).`,'system');
            }else if(event.turn===input.turn&&event.responded===true&&input.included.length){
                this.#view.append(task.record,`Model responded after ${input.included.length} live message(s). Review the result.`,'system');
                for(const row of input.included.splice(0)){row.status='responded';delete task.record.liveInputs[row.event_id];}
            }
            return;
        }
        if(event.type==='resources'&&!event.internal)task.resources=event.data;
        if(event.type==='tool'){
            task.activeCall=event.id;
            task.grantedEpoch=null;
            task.toolName=event.name;
            task.intent=null;
            if(event.name==='shell'){
                try{
                    const args=typeof event.arguments==='string'?JSON.parse(event.arguments):event.arguments;
                    if(typeof args?.description==='string')task.intent=args.description.replace(/\s+/gu,' ').trim().slice(0,120);
                }catch{}
            }
            task.activity=`Tool proposed: ${event.name}`;
        }
        if(event.type==='harness_tool'){
            if(task.delivery){
                if(event.kind==='tool_finished')task.delivery.tools++;
                if(event.kind==='tool_failed')task.delivery.status='failed';
                if(event.kind==='tool_skipped'&&task.delivery.status==='unverified')task.delivery.status='blocked';
                if(event.kind==='tool_unknown'||event.kind==='tool_cancelled')task.uncertain=true;
            }
            if(event.kind==='tool_started'){
                // Synchronous WASM boundary after the executing journal has been saved.
                this.#checkGrant(task,event.id);
                task.activity=`Tool running: ${task.toolName}`;
            }
            this.#event(task,event.kind,{callId:event.id});
        }
        if(event.type==='tool_result'){
            task.activity=null;
            if(event.id)task.activeCall=null;
        }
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
        const label=task.input?.waiting?'Waiting for your answer':descriptions[task.phase]??task.activity??'Working';
        const parts=[label,`${minutes?minutes+'m ':''}${seconds%60}s`,queued+' queued'];
        const input=task.input;
        if(input?.pending.length)parts.push(input.pending.length+' live input pending');
        if(input?.included.length)parts.push(input.included.length+' awaiting model confirmation');
        if(task.offlineSince!=null)parts.push(`Offline ${Math.floor((performance.now()-task.offlineSince)/1000)}s · resending may cause duplicate charges`);
        if(task.intent)parts.push(task.intent);
        return parts.join(' · ');
    }
    ask(id,spec){
        const task=this.#current;
        if(task?.record.id!==id||task.revised||task.signal.aborted||this.#question||this.#approval)return null;
        task.phase='question';
        const questionId=crypto.randomUUID();
        this.#dialogue(task.record,spec,null,questionId);
        this.#event(task,'question_created',{questionId,questionKind:'blocking'});
        return new Promise(resolve=>{this.#question={id,spec,resolve,questionId};this.#view.changed();});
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
        if(response&&task?.record.id===id&&!task.signal.aborted){
            this.#event(task,'question_answered',{questionId:question.questionId,interrupts:true});
            this.#dialogue(task.record,question.spec,response,question.questionId);
        }
        this.#view.changed();
    }

    setMode(record,mode){
        if(mode!=='ask'&&mode!=='auto')throw new Error('Invalid execution mode.');
        if(record.mode===mode)return;
        record.mode=mode;
        const task=this.#current;
        if(task?.record!==record)return;
        task.modeEpoch++;
        // A pending prompt still needs a manual decision. Retire its DOM controls.
        if(this.#approval)this.#approval.request=Object.freeze({...this.#approval.request});
        this.#view.changed();
    }
    #checkGrant(task,beforeStart){
        if(task.grantedEpoch==null||task.grantedEpoch===task.modeEpoch)return;
        // Only this pre-start boundary proves no effect occurred. A plugin that
        // is already running may have committed earlier operations.
        if(beforeStart!=null){
            const call=task.record.journal?.calls.find(row=>row.id===beforeStart);
            if(call?.status==='executing')call.status='pending';
        }
        this.#event(task,'approval_superseded');
        throw new Error('Execution mode changed after approval. Review before retrying.');
    }
    #revokeApproval(task){
        task.approvalEpoch++;
        if(task.phase==='approval'){task.phase='running';task.record.status='running';}
        this.settleApproval(false,this.pendingApproval,true);
    }
    async approve(id,description,{force=false}={}){
        const task=this.#current;
        if(!task||task.record.id!==id||task.revised||task.signal.aborted||task.pluginAbort?.signal.aborted||task.phase==='approval')return false;
        const {record,approvalEpoch,modeEpoch}=task,sessions=this.#view.sessions();
        this.#event(task,'approval_requested');
        const current=()=>this.#current===task&&task.approvalEpoch===approvalEpoch&&!task.signal.aborted&&!task.pluginAbort?.signal.aborted;
        const automatic=()=>record.mode==='auto'&&!force&&!record.recoveryApproval;
        if(automatic()){
            await sessions.save(record);
            // A mode change or recovery barrier during the save revokes this decision.
            const granted=current()&&automatic()&&task.modeEpoch===modeEpoch;
            if(granted)task.grantedEpoch=modeEpoch;
            this.#event(task,granted?'approval_granted':'approval_superseded');
            return granted;
        }
        record.status='approval';task.phase='approval';
        await sessions.save(record);
        if(!current()){this.#event(task,'approval_superseded');return false;}
        // A request is an ephemeral capability. Two identical prompts never share it.
        return new Promise(resolve=>{this.#approval={request:Object.freeze({id,description}),resolve};this.#view.changed();});
    }
    settleApproval(allowed,request,superseded=false){
        const approval=this.#approval;
        if(!approval||request!==approval.request)return;
        this.#approval=null;
        const task=this.#current;
        if(task?.record.id===request.id){
            task.record.status='running';task.phase='running';
            if(allowed&&!task.signal.aborted)task.grantedEpoch=task.modeEpoch;
            this.#event(task,superseded||task.signal.aborted?'approval_superseded':allowed?'approval_granted':'approval_denied');
        }
        approval.resolve(allowed&&task?.record.id===request.id&&!task.signal.aborted);this.#view.changed();
    }
    adapterCancelled(id){
        const task=this.#current;
        if(task?.record.id!==id||!task?.pluginAbort)return;
        // Adapter retirement also emits this event; only cancel the current plugin invocation.
        task.pluginAbort.abort();this.settleApproval(false,this.pendingApproval,true);
    }
    cancel(id,{pause=false}={}){
        const task=this.#current;
        if(!task||task.record.id!==id||task.signal.aborted)return;
        this.#event(task,'cancellation_requested',{interrupts:true});
        if(task.goal)this.#event(task,'goal_paused',{interrupts:true});
        task.abort.abort();
        if(task.goal&&task.record.goal)task.record.goal.halt='Goal paused. Use /goal resume to continue.';
        task.agent?.cancel();
        if(pause){task.record.queuePaused=true;this.#view.sessions().later(task.record);}
        this.settleApproval(false,this.pendingApproval);this.settleQuestion(id);this.#view.changed();
    }

    async run(record,fn,{readOnly=false,runQueue=false,message=false,preparing=false}={}){
        const view=this.#view,sessions=view.sessions();
        if(this.#current||view.blocked())throw new Error('Finish or stop the current task first.');
        if(sessions.conflicts.has(record.id)&&!readOnly)throw new Error('Saving failed. Download a ZIP backup, then reload before running more tools.');
        const abort=new AbortController(),task={record,abort,signal:abort.signal,message,phase:preparing?'preparing':'running',
            started:performance.now(),approvalEpoch:0,modeEpoch:0,turnId:crypto.randomUUID()};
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
            if(succeeded&&!readOnly&&!task.revised&&!record.journal)delete record.recoveryApproval;
        }catch(error){
            if(task.goal&&record.goal&&!task.signal.aborted)record.goal.halt='Task failed. Review the error before /goal resume.';
            task.failed=!task.signal.aborted;
            record.queuePaused=true;abort.abort();view.append(record,`Error: ${error.message??error}`,'error');
        }
        finally{
            this.settleApproval(false,this.pendingApproval);this.settleQuestion(record.id);task.phase='finishing';record.status='idle';
            if(task.delivery){
                if(task.uncertain||task.revised||record.journal||record.admission||(!succeeded&&!task.failed))task.delivery.status='unknown';
                else if(task.failed)task.delivery.status='failed';
                else if(task.denied)task.delivery.status='blocked';
                record.lastDelivery=task.delivery;
            }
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
        const entry=enqueueMessage(record,text,{connectionId:id,connectionIdentity:connectionIdentity(config)});
        harnessEvent(record,entry.id,'user_follow_up');
        this.#clearDraft(record);view.changed();
        try{await view.sessions().save(record);}catch(error){record.queuePaused=true;throw error;}finally{view.changed();}
    }
    async submit(record,text,memoryAttachment=null){
        if(this.#view.blocked()||this.composerBlocked(record.id))throw new Error('Wait for the active operation.');
        if(this.#current&&this.runningId!==record.id)throw new Error('Another conversation is running.');
        const command=liveCommand(text);
        if(command){
            const task=this.#current,input=task?.input;
            if(memoryAttachment||record.composerBlocks?.length)throw new Error('Remove attachments before sending live input.');
            const body=text.trimStart().slice(command.length+1).trim();
            if(!body||new TextEncoder().encode(body).length>8192)throw new Error('Expected 1-8192 bytes of text.');
            if(!input?.turn||task.record!==record||task.phase!=='running'||!task.requestStarted||
                task.signal.aborted||task.pluginAbort?.signal.aborted||task.unsentContext||task.revised||
                record.queuePaused||!input.stillSelected()||this.#view.sessions().conflicts.has(record.id))
                throw new Error('Live input requires an active non-private task in this conversation.');
            const receipt=Promise.withResolvers(),interrupts=command==='steer';
            if(!task.agent.inject_input(input.turn,body,interrupts,receipt.promise))
                throw new Error('Live input closed or full. Nothing sent.');
            task.intervened=true;
            this.#clearDraft(record);
            this.#view.append(record,this.#view.redact(`> /${command} ${body}`),'user');
            this.#view.append(record,'Live input queued for the next safe input boundary.','system');
            this.#view.changed();
            const saved=await this.#persistInput(task,interrupts?'user_steering':'user_supplement',{interrupts,text:this.#view.redact(body)},receipt);
            if(!saved&&!record.draft&&!record.composerBlocks?.length){
                record.draft=text;this.#view.draftRestored?.(record);
            }
            return saved;
        }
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
    // Ephemeral only: never serialize connection settings or reuse consent on reload.
    documentGuard(record){
        const view=this.#view,{workspaceId,mode,draft}=record;
        // Reject known mismatches before the attempt checkpoint consumes resume eligibility.
        // SessionController.configure still checks again at ordinary message admission.
        view.validateConnection?.();
        const selected=structuredClone(view.connection());
        checkSessionConnection(record,selected.config,selected.id);
        return (goal,checkDraft=true)=>{
            const current=view.connection();
            if(current.id!==selected.id||JSON.stringify(current.config)!==JSON.stringify(selected.config)||
                record.workspaceId!==workspaceId||record.mode!==mode||record.goal!==goal||record.journal||
                record.pendingMessages?.length||record.queuePaused||record.composerBlocks?.length||
                (checkDraft&&record.draft!==draft)||!view.online()||view.sessions().conflicts.has(record.id))
                throw new Error('Document or sending conditions changed. Review before retrying.');
        };
    }

    async send(record,visible,blocks,entry=null,memoryAttachment=null,completionPlan=null,{goal=false,documentCheck,turnId}={}){
        if(record.journal?.calls?.some(call=>call.status==='executing'||call.status==='started'))
            throw new Error('Reload and review the interrupted tool batch before sending another task.');
        const view=this.#view,sessions=view.sessions(),composed=composeDraft({composerBlocks:blocks},visible);
        if(!entry)view.title(record,composed.text||'Image');
        if(!view.online())throw new Error('Offline: the unsent message and attachments are retained.');
        view.validateConnection?.();
        return this.run(record,async(_agent,signal)=>{
            documentCheck?.();
            this.#current.goal=goal;
            this.#current.private=!!memoryAttachment||!!documentCheck;
            if(turnId)this.#current.turnId=turnId;
            if(entry)this.#current.turnId=entry.id;
            // Match SessionScope's configuration comparison, including nested resource limits.
            // Keep the admitted settings local to this execution, never in the checkpoint.
            const {id,config}=structuredClone(view.connection());
            const mode=record.mode,modeEpoch=this.#current.modeEpoch;
            const sameConnection=()=>{
                try{
                    const selected=view.connection();
                    return selected.id===id&&JSON.stringify(selected.config)===JSON.stringify(config);
                }catch{return false;}
            };
            const stillSelected=()=>record.mode===mode&&this.#current?.modeEpoch===modeEpoch&&sameConnection();
            const checkQueue=()=>{
                signal.throwIfAborted();
                if(record.queuePaused||!view.online()||!stillSelected()||sessions.conflicts.has(record.id))
                    throw new Error('Queue paused before sending. Review the connection and pending messages.');
            };
            if(entry&&(entry.connectionId!==id||entry.connectionIdentity!==connectionIdentity(config)))throw new Error('Queued message belongs to another connection/model. Select its original connection before continuing.');
            const agent=await sessions.configure(record,config,id);this.#current.agent=agent;record.connectionId=id;
            const images=await imageDataUrls(composed.images);
            let manager,store;
            try{({manager,store}=await view.plugins());}catch{view.append(record,'Plugin storage is unavailable; installed plugin tools are disabled.','error');}
            signal.throwIfAborted();
            const memory=memoryAttachment?.take({id,config},view.connection())??[];
            documentCheck?.();
            const {draft,composerBlocks}=record;
            if(entry){
                checkQueue();
                if(record.pendingMessages?.[0]!==entry||entry.editDraft!=null)throw new Error('Queued message changed.');
                removeMessage(record,entry.id);
            }
            else{record.queuePaused=false;record.draft='';record.composerBlocks=[];}
            const line={type:'user',text:view.redact(`> ${visible}`)};record.transcript.push(line);
            const admission=this.#event(this.#current,'user_message');
            if(admission&&!goal&&completionPlan===null){
                holdMessage(record,admission,entry??{id:admission.turn_id,visible,blocks,connectionId:id,
                    connectionIdentity:connectionIdentity(config)},!!entry);
            }
            try{
                await sessions.save(record);
                signal.throwIfAborted();
                if(entry)checkQueue();
                documentCheck?.(false);
            }catch(error){
                delete record.admission;
                if(admission)record.eventInbox=record.eventInbox.filter(row=>row!==admission);
                record.transcript=record.transcript.filter(item=>item!==line);
                if(entry)(record.pendingMessages??=[]).unshift(entry);
                else{record.draft=draft;record.composerBlocks=composerBlocks;}
                throw error;
            }
            this.#current.phase='admitting';
            delete record.lastDelivery;
            delete record.resourceMeter;
            if(!this.#current.private)this.#current.delivery={model:view.redact(config.model).slice(0,96),status:'unverified',tools:0};
            if(!entry)view.draftCleared(record);
            view.transcriptChanged(record);if(entry)view.title(record,composed.text||'Image');view.changed();signal.throwIfAborted();
            const task=this.#current;
            if(goal)task.goalPrompt=composed.text;
            else if(!documentCheck&&!entry&&!memoryAttachment&&completionPlan===null)task.goalText=composed.text;
            const invoke=async(text,attachments=[],notes=[])=>{
                // Adapter disposal cancels its own plugins even after a successful turn.
                const controller=new AbortController();task.pluginAbort=controller;
                if(!memoryAttachment&&!documentCheck){
                    task.input={turn:0,pending:[],included:[],stillSelected:sameConnection,questions:[]};
                    record.eventTurn=task.turnId;
                }
                const previous=record.fileChanges?.at(-1)?.turn;
                try{
                    const input=task.input;
                    if(input)agent.set_async_question_handler?.(spec=>{
                        if(this.#current!==task||task.input!==input||task.revised||signal.aborted||controller.signal.aborted||
                            task.phase!=='running'||!input.turn||spec.turn!==input.turn||input.questions.length>=3||
                            input.questions.some(q=>q.id===spec.id))return false;
                        input.questions.push(spec);
                        this.#event(task,'question_created',{questionId:spec.id,questionKind:spec.kind??'decision'});
                        this.#dialogue(record,spec);
                        view.changed();
                        return true;
                    });
                    if(task.goal){
                        task.originalGoal=record.goal;
                        const {objective,progress}=record.goal;
                        agent.goal_snapshot(JSON.stringify({prompt:text,objective,tasks:progress?.tasks??[],
                            recent_evidence:progress?.evidence??[],constraints:[]}));
                    }
                    await runPluginTask({agent,manager,store,record,text,images:attachments,memory:notes,completionPlan,
                        admissionId:record.admission?.eventId,
                        signal:AbortSignal.any([signal,controller.signal]),
                        approve:(description,options)=>this.approve(record.id,description,options),
                        checkGrant:()=>this.#checkGrant(task),
                        beforeEffect:async()=>{
                            await sessions.flush(record.id);
                            signal.throwIfAborted();
                            if(task.revised||task.input?.pending.some(row=>row.interrupts))
                                throw new Error('Input changed. Plugin action not authorized.');
                        },onUnavailable:id=>view.append(record,`Plugin unavailable: ${id}`,'error')});
                }finally{
                    controller.abort();task.pluginAbort=null;
                    const input=task.input;task.input=null;
                    closeToolBatch(record);
                    if(input)agent.set_async_question_handler?.();
                    if(input?.questions.length){
                        view.append(record,'Unanswered questions closed with this task. They will not carry over.','system');
                        view.changed();
                    }
                    if(input?.pending.length)view.append(record,`Live input not confirmed: ${input.pending.length}. Review history before resending. Not queued.`,'error');
                    if(input?.included.length)view.append(record,`No confirmed model response after ${input.included.length} live message(s). Check history before resending.`,'system');
                    if(input)for(const row of [...input.pending,...input.included]){
                        row.status='review';row.consumed=true;delete record.liveInputs[row.event_id];
                    }
                    // Close admission first, then wait for a live amendment or its rollback.
                    if(task.appendWrite)await task.appendWrite;
                    if(task.goal)agent.goal_snapshot();
                    summarizeChanges(record,previous,view.redact);
                }
            };
            try{
                await invoke(composed.text,images,memory);
                if(record.admission)releaseMessage(record);
            }
            catch(error){
                if(task.unsentContext||record.admission){
                    if(record.admission)releaseMessage(record,'review');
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
                    !record.pendingMessages?.length&&!view.blocked()&&view.online()&&stillSelected(),
                run:(text,next)=>{
                    task.turnId=crypto.randomUUID();
                    view.append(record,`Goal turn ${next.turn}`+(next.turns?'/'+next.turns:''),'system');
                    return invoke(text);
                },
            });
            if(task.goalPrompt&&(task.intervened||task.revised)&&record.goal?.halt&&!signal.aborted)
                view.append(record,record.goal.halt,'system');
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
