const size=text=>new TextEncoder().encode(text).length;

function prompt(goal,Agent){
    const text=Agent.goal_prompt(goal.objective,goal.turn??1,goal.turns??0);
    return goal.plan ? text+'\nHost verification attempt: '+goal.attempt : text;
}

function lastUser(row){
    return row.role==='user'&&!row._i_verification&&!row._i_tool_images;
}

function textMessage({role,content}){
    if(Array.isArray(content))content=content.filter(part=>['text','input_text','output_text'].includes(part?.type)&&typeof part.text==='string')
        .map(({type,text})=>({type,text}));
    else if(typeof content!=='string')content=null;
    return JSON.stringify({role,content});
}

function currentObjective(history=[],Agent){
    const user=history.findLast(lastUser);
    if(user&&!user._i_private_context_used&&!user._i_shared_input&&!Object.hasOwn(user,'_steering_id')){
        const reply=history.at(-1);
        const objective=Agent.goal_from_message(textMessage(user),
            reply?.role==='assistant'&&!reply.tool_calls?.length?textMessage(reply):undefined);
        if(objective)return objective;
    }
    throw new Error('No eligible recent task in this conversation. Use /goal TEXT to specify the objective.');
}

function passed(history,goal,Agent){
    const last=history.at(-1);
    if(last?.role!=='assistant'||last._i_verification_status!=='passed')return false;
    return history.findLast(lastUser)?.content===prompt(goal,Agent);
}

function create(objective,plan=null,turns=0){
    if(!objective||size(objective)>8192)throw new Error('Expected an objective up to 8192 bytes.');
    if(!Number.isInteger(turns)||turns<0||turns>12||turns&&plan)throw new Error('Invalid goal turn limit.');
    return {objective,plan,done:false,...(turns?{turns,turn:1}:{})};
}

function parseGoal(text){
    if(/^budget(?:\s|$)/u.test(text))throw new Error('Cumulative goal budgets require the native console.');
    if(/^auto(?:\s|$)/u.test(text)){
        const match=/^auto\s+([1-9]|1[0-2])\s+(.+)$/su.exec(text);
        if(!match)throw new Error('Usage: /goal auto 1..12 TEXT');
        return create(match[2].trim(),null,Number(match[1]));
    }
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
    return create(objective,plan);
}

function status(record,{tasks,sessions}){
    const goal=record.goal;
    if(!goal)return 'No goal. /goal TEXT to start';
    const lines=[`Goal (${goal.done?'done':'open'}): ${goal.objective}`];
    if(goal.turns)lines.push(`Auto turn: ${goal.turn}/${goal.turns}`);
    if(goal.plan)lines.push('Checks: '+goal.plan,'Host verification: '+
        (goal.done||passed(record.history,goal,sessions.Agent)?'passed':'not yet passed'));
    const report=goal.progress;
    if(report){
        const previous=report.evidence.at(-1);
        if(previous&&report.status!=='progress')lines.push('Last progress: '+previous);
        const labels={review:'Awaiting user review',progress:'Progress',blocked:'Blocked',stopped:'Stopped'};
        if(!goal.done||report.status==='progress')lines.push(labels[report.status]+': '+report.detail);
    }
    if(!goal.done){
        if(tasks.goalRunning(record.id))lines.push('Running · /goal pause to stop');
        else if(goal.halt)lines.push(goal.halt);
    }
    return lines.join('\n');
}

async function checkpoint(record,sessions,next){
    const saved=record.goal;
    record.goal=next;
    try{await sessions.save(record);}catch(error){if(record.goal===next)record.goal=saved;throw error;}
    if(record.goal!==next)throw new Error('Goal changed while saving. Review /goal before continuing.');
}

// Each adapter run starts its own meter. Carry the remaining allowance across
// automatic turns only; a manual resume is a new, explicit execution.
function debit(remaining,data){
    if(remaining.requests==null&&remaining.usd==null)return;
    if(!Number.isSafeInteger(data?.requests)||data.requests<1)return 'Missing request count.';
    if(remaining.requests!=null&&(remaining.requests-=data.requests)<=0)return 'Request limit reached.';
    if(remaining.usd!=null){
        if(data.priced_responses!==data.requests||!Number.isFinite(data.estimated_usd)||data.estimated_usd<0)
            return 'Incomplete pricing.';
        if((remaining.usd-=data.estimated_usd)<=0)return 'Reference cost limit reached.';
    }
}

export async function reviewGoal({record,task,sessions,config,signal,canContinue,run}){
    const {agent}=task;
    let expected=task.goalPrompt;
    const remaining={requests:config.resources?.max_requests,usd:config.resources?.max_estimated_usd};
    if(config.max_steps!=null)remaining.requests=Math.min(remaining.requests??Infinity,config.max_steps);
    while(expected){
        if(signal.aborted)return;
        const saved=record.goal;
        if(!saved||saved.done||saved.plan||expected!==prompt(saved,sessions.Agent))return;
        const {evidence,observations}=saved.progress??{};
        const progress=JSON.parse(agent.goal_review(expected,JSON.stringify({evidence,observations})));
        const next={...saved,progress};
        delete next.halt;
        if(!saved.turns||progress.status!=='progress')return checkpoint(record,sessions,next);
        const stop=reason=>checkpoint(record,sessions,{...next,halt:reason});
        if(saved.turn>=saved.turns)return stop('Goal turn limit reached.');
        if(progress.evidence.length!==saved.turn)return stop('Unexpected progress checkpoint.');
        const halt=debit(remaining,task.resources);
        if(halt)return stop(halt);
        const interrupted='Other work pending. Use /goal resume to continue.';
        if(!canContinue())return stop(interrupted);
        const upcoming={...next,turn:saved.turn+1};
        await checkpoint(record,sessions,upcoming);
        if(signal.aborted)return stop('Goal paused. Use /goal resume to continue.');
        if(!canContinue())return stop(interrupted);
        expected=prompt(upcoming,sessions.Agent);
        task.resources=null;
        agent.goal_limits(remaining.requests,remaining.usd);
        try{await run(expected,upcoming);}
        finally{agent.goal_limits();}
    }
}

// Persist the attempt before admission. Never infer permission to run from saved state.
export async function goalCommand(record,arg,{tasks,sessions,blocked=false,promote=false,untilDone=false}){
    // Promoted text is always literal, even if the previous task was "clear" or "verify ...".
    const command=promote?null:arg;
    const saved=record.goal;
    if(command===''||command==='status')return status(record,{tasks,sessions});
    if(command==='pause'){
        if(!tasks.goalRunning(record.id))return 'No goal running';
        tasks.cancel(record.id,{pause:true});
        return 'Goal paused. Review the checkpoint before /goal resume.';
    }
    const running=tasks.runningId&&promote&&arg===''?tasks.goalCandidate(record):null;
    // The active run can have an in-flight tool journal. Promotion only posts a
    // notice to its next model boundary; an idle recovery journal still blocks.
    if(blocked||record.pendingMessages?.length||!running&&(tasks.runningId||record.journal))
        throw new Error('Finish the task and resolve queued work or recovery first.');
    let next,dispatch=false;
    if(command==='clear')next=null;
    else if(command&&/^edit(?:\s|$)/u.test(command)){
        if(!saved||saved.done||saved.plan)throw new Error('Only open goals without verification checks can be edited.');
        next=create(command.slice(4).trim());
    }
    else if(command==='done'){
        if(!saved)throw new Error('No saved goal.');
        if(!saved.done&&saved.plan&&!passed(record.history,saved,sessions.Agent))
            throw new Error('Goal checks not passed for the latest attempt.');
        next={...saved,done:true};
    }else{
        if(command==='resume'){
            if(!saved||saved.done)throw new Error('No open goal.');
            next=create(saved.objective,saved.plan,saved.turns);
        }else{
            if(saved&&!saved.done)throw new Error('Open goal exists; use /goal resume, done or clear.');
            if(promote){
                const history=running?[{role:'user',content:running.text}]:record.history;
                next=create(arg||currentObjective(history,sessions.Agent),null,untilDone?4:0);
                if(running)next.halt='No model boundary yet. Use /goal resume to continue.';
            }else next=parseGoal(arg);
        }
        if(next.plan)next.attempt=crypto.randomUUID();
        dispatch=!running;
    }
    await checkpoint(record,sessions,next);
    if(running){
        running.commit(prompt(next,sessions.Agent));
        return 'Current task saved as an open goal. Use /goal resume to continue later.';
    }
    if(!dispatch)return !next?'Goal cleared':next.done?'Goal marked done':'Goal updated. Use /goal resume to start.';
    await tasks.send(record,prompt(next,sessions.Agent),[],null,null,next.plan,{goal:true});
    return null;
}
