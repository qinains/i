// The inbox lives in the same revision-checked checkpoint as the tool journal.
// Only live, unconfirmed inputs need a separate (redacted) copy for recovery.
const kinds=new Set([
    'user_message','user_steering','user_supplement','user_follow_up','user_follow_up_edited','user_follow_up_dropped',
    'question_created','question_answered','question_skipped',
    'approval_requested','approval_granted','approval_denied','approval_superseded',
    'network_lost','network_restored','tool_started','tool_finished','tool_failed','tool_skipped','tool_cancelled','tool_unknown',
    'goal_amended','goal_paused','goal_resumed','goal_completed','cancellation_requested',
]);
const capacity=512;
const pending=row=>row.status==='queued'||row.status==='included';
const statuses=new Set(['applied','admitting','queued','included','responded','review']);

export function harnessEvent(record,turn,kind,{goal,questionId,questionKind,callId,toolName,text,interrupts=false}={}){
    if(!kinds.has(kind))throw new Error('Unsupported harness event.');
    const inbox=record.eventInbox??=[];
    const sequence=(inbox.at(-1)?.sequence??0)+1;
    if(!Number.isSafeInteger(sequence))throw new Error('Session event sequence exhausted.');
    if(inbox.length>=capacity){
        const index=inbox.findIndex(row=>!pending(row)&&row.status!=='admitting');
        if(index<0)throw new Error('Too many unconfirmed messages.');
        inbox.splice(index,1);
    }
    const row={session_id:record.id,turn_id:turn,event_id:crypto.randomUUID(),sequence,
        goal_id:goal?(goal.webGoalId??=crypto.randomUUID()):null,
        goal_revision:goal?(goal.amendments?.length??0)+1:null,question_id:questionId??null,kind,
        question_kind:questionKind??null,call_id:callId??null,tool_name:callId&&typeof toolName==='string'?toolName:null,
        status:text===undefined?'applied':'queued',consumed:text===undefined,interrupts};
    if(text!==undefined)(record.liveInputs??={})[row.event_id]=text;
    inbox.push(row);
    return row;
}

export function validateInbox(record){
    const inbox=record.eventInbox??[];
    const admission=record.admission;
    let sequence=0;
    const ids=new Set();
    if(!Array.isArray(inbox)||inbox.length>capacity||record.eventTurn!=null&&typeof record.eventTurn!=='string'||
        admission&&(typeof admission.queued!=='boolean'||!inbox.some(row=>row?.status==='admitting'&&row.event_id===admission.eventId)))
        throw new Error('Invalid event inbox.');
    for(const row of inbox){
        if(!row||row.session_id!==record.id||!Number.isSafeInteger(row.sequence)||row.sequence<=sequence||
            !kinds.has(row.kind)||typeof row.turn_id!=='string'||typeof row.event_id!=='string'||ids.has(row.event_id)||
            typeof row.interrupts!=='boolean'||typeof row.consumed!=='boolean'||
            row.question_kind!==null&&!['optional','decision','blocking'].includes(row.question_kind)||
            row.call_id!==null&&typeof row.call_id!=='string'||
            row.tool_name!==null&&typeof row.tool_name!=='string'||
            row.question_id!==null&&typeof row.question_id!=='string'||
            (row.goal_id===null?row.goal_revision!==null:typeof row.goal_id!=='string'||!Number.isSafeInteger(row.goal_revision)||row.goal_revision<1)||
            !statuses.has(row.status)||
            row.status==='admitting'&&(row.kind!=='user_message'||row.consumed||admission?.eventId!==row.event_id||admission.message?.id!==row.turn_id)||
            pending(row)&&(typeof record.liveInputs?.[row.event_id]!=='string'||record.liveInputs[row.event_id].length>16384))
            throw new Error('Invalid session event.');
        sequence=row.sequence;ids.add(row.event_id);
    }
}

// Keep the full draft (including blobs) outside the public timeline until the
// first user-history checkpoint takes ownership in the same IDB transaction.
export function holdMessage(record,event,message,queued){
    event.status='admitting';event.consumed=false;
    record.admission={eventId:event.event_id,message,queued};
}

export function releaseMessage(record,status='applied'){
    const event=record.eventInbox.find(row=>row.event_id===record.admission.eventId);
    event.status=status;event.consumed=true;
    delete record.admission;
}

export function hasAdmissionReceipt(record){
    return record.history.some(row=>row.role==='user'&&row._i_admission_id===record.admission.eventId);
}

function recoverMessage(record){
    const {message,queued}=record.admission;
    if(hasAdmissionReceipt(record)){releaseMessage(record);return;}
    record.queuePaused=true;
    if(queued||record.draft||record.composerBlocks?.length){
        (record.pendingMessages??=[]).unshift(message);
    }else{
        record.draft=message.visible;
        record.composerBlocks=message.blocks;
    }
    releaseMessage(record,'review');
    record.transcript.push({type:'system',text:'Submission interrupted. Review the restored message before sending. Not replayed.'});
}

export function eventSummary(record,category=''){
    validateInbox(record);
    if(category==='tools'||category==='approvals')category=category.slice(0,-1);
    if(!['','tool','network','approval','question','goal'].includes(category))throw new Error('Usage: /events [tool|network|approval|question|goal]');
    const rows=(record.eventInbox??[]).filter(row=>!category||row.kind.startsWith(category+'_')).slice(-20);
    if(!rows.length)return 'No events in this conversation.';
    return rows.map(({sequence,kind,status})=>{
        const detail=kind==='tool_unknown'?'inspect effects before retrying; not replayed':
            status==='applied'?'':status==='included'?'included locally':status;
        return '#'+sequence+' '+kind+(detail?' · '+detail:'');
    }).join('\n');
}

// An executing journal is written before the effect. It cannot prove success or failure.
export function closeToolBatch(record){
    const turn=record.eventTurn;
    delete record.eventTurn;
    if(!turn||!record.journal?.calls)return false;
    for(const {id:callId,status} of record.journal.calls){
        if(status==='finished')continue;
        const toolName=record.journal.assistant?.tool_calls?.find(call=>call.id===callId)?.function?.name;
        if(status==='waiting_approval')harnessEvent(record,turn,'approval_superseded',{callId,toolName});
        const unknown=status==='executing'||status==='started';
        harnessEvent(record,turn,unknown?'tool_unknown':status==='waiting_user'?'tool_cancelled':'tool_skipped',{callId,toolName});
        if(unknown){
            record.recoveryApproval=true;record.queuePaused=true;
            record.transcript.push({type:'system',text:'Tool outcome unknown. Inspect the workspace before retrying. Not replayed.'});
        }
    }
    return true;
}

export function recoverInbox(record,sanitize){
    let recovered=closeToolBatch(record);
    if(record.admission){recoverMessage(record);recovered=true;}
    // History commits before the included acknowledgement. Reconcile only exact user event IDs.
    let local;
    for(const row of record.eventInbox??[]){
        if(!pending(row))continue;
        local??=new Set(record.history?.filter(item=>item.role==='user'&&item._steering_id).map(item=>item._steering_id));
        const state=row.status==='included'||local.has(row.event_id)?'Included locally; no confirmed model response':'Delivery not confirmed';
        record.transcript.push({type:'system',text:state+'. Review before resending. Not replayed.\n'+sanitize(record.liveInputs[row.event_id],record)});
        row.status='review';row.consumed=true;delete record.liveInputs[row.event_id];
        recovered=true;
    }
    return recovered;
}
