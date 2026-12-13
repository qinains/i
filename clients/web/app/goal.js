const size=text=>new TextEncoder().encode(text).length;

function prompt(goal){
    const text=`Session goal: ${goal.objective}\nCheck progress first. Continue until verified or blocked. Report evidence and any remaining work.`;
    return goal.plan ? text+'\nHost verification attempt: '+goal.attempt : text;
}

function passed(history,goal){
    const last=history.at(-1);
    if(last?.role!=='assistant'||last._i_verification_status!=='passed')return false;
    const user=history.findLast(row=>row.role==='user'&&!row._i_verification&&!row._i_tool_images);
    return user?.content===prompt(goal);
}

function create(text){
    if(/^(auto|budget)(?:\s|$)/u.test(text))throw new Error('Auto turns and cumulative budgets require the native console.');
    let objective=text,plan=null;
    if(/^verify(?:\s|$)/u.test(text)){
        const [header,...lines]=text.split(/\r?\n/u);
        plan=header.slice(6).trim();
        objective=lines.join('\n').trim();
        if(!objective||!plan.startsWith('{')||size(plan)>16384)
            throw new Error('Usage: /goal verify JSON_PLAN, then enter the objective on a new line.');
        const {checks}=JSON.parse(plan);
        if(!Array.isArray(checks)||checks.length<1||checks.length>8||
            !checks.every(check=>['file_exists','json_schema'].includes(check?.kind)))
            throw new Error('Expected 1..8 browser file checks.');
    }
    if(!objective||size(objective)>8192)throw new Error('Expected an objective up to 8192 bytes.');
    return {objective,plan,done:false};
}

// Persist the attempt before admission. Only explicit start/resume can dispatch.
export async function goalCommand(record,arg,{tasks,sessions,blocked=false}){
    const saved=record.goal;
    if(!arg||arg==='status')return saved
        ? `Goal (${saved.done?'done':'open'}): ${saved.objective}`+(saved.plan?'\nChecks: '+saved.plan:'')
        : 'No goal. /goal TEXT to start';
    if(arg==='pause'){
        if(!tasks.goalRunning(record.id))return 'No goal running';
        tasks.cancel(record.id,{pause:true});
        return 'Goal paused. Review the checkpoint before /goal resume.';
    }
    if(blocked||tasks.runningId||record.pendingMessages?.length||record.journal)
        throw new Error('Finish the task and resolve queued work or recovery first.');
    let next,dispatch=false;
    if(arg==='clear')next=null;
    else if(arg==='done'){
        if(!saved)throw new Error('No saved goal.');
        if(!saved.done&&saved.plan&&!passed(record.history,saved))
            throw new Error('Goal checks not passed for the latest attempt.');
        next={...saved,done:true};
    }else{
        if(arg==='resume'){
            if(!saved||saved.done)throw new Error('No open goal.');
            next={...saved};
        }else{
            if(saved&&!saved.done)throw new Error('Open goal exists; use /goal resume, done or clear.');
            next=create(arg);
        }
        if(next.plan)next.attempt=crypto.randomUUID();
        dispatch=true;
    }
    record.goal=next;
    try{await sessions.save(record);}catch(error){if(record.goal===next)record.goal=saved;throw error;}
    if(record.goal!==next)throw new Error('Goal changed while saving. Review /goal before continuing.');
    if(!dispatch)return next?'Goal marked done':'Goal cleared';
    await tasks.send(record,prompt(next),[],null,null,next.plan,{goal:true});
    return null;
}
