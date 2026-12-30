import {documentParents,acceptedParent,unrestrictedSource} from './state/records.js';
import {browserPath,isTemporaryWorkspace} from './workspaces.js';
import {harnessEvent} from './event-inbox.js';
const size=text=>new TextEncoder().encode(text).length;

// Conservative local intent hint, never permission to persist, queue or dispatch.
export function amendmentIntent(input){
    const text=input.trim();
    if(!text||/^[!/]/u.test(text))return false;
    const compact=text.replace(/\s/gu,'');
    const target=/(?:当前|现有|已有|原有|原来|现在|这个|我们|原)(?:的)?(?:长期)?目标/u.test(compact)||
        /(?:^|[^\w/-])\/goal(?![\w./-])/iu.test(text);
    if(/追加|补充|添加|增加|加入|增补|加到|更新|纳入|并入|列入|补上|加上/u.test(compact)&&
        (target||/追加到目标|追加目标需求/u.test(compact)))return true;
    return /\b(?:add|append|update|amend|extend|include|incorporate|merge)\b/iu.test(text)&&
        (target||/\b(?:current|existing|original|my|our|this)(?:\s+long[ -]term)?\s+goal\b/iu.test(text));
}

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
    if(user&&unrestrictedSource(user)&&!Object.hasOwn(user,'_steering_id')){
        const reply=history.at(-1);
        // Check provenance before textMessage drops all metadata.
        const eligible=reply?.role==='assistant'&&unrestrictedSource(reply)&&
            reply.function_call==null&&!reply.tool_calls?.length;
        const objective=Agent.goal_from_message(textMessage(user),eligible?textMessage(reply):undefined);
        if(objective)return objective;
    }
    throw new Error('No eligible recent task in this conversation. Use /goal TEXT to specify the objective.');
}

function passed(history,goal,Agent){
    const last=history.at(-1);
    if(!goal.attempt||last?.role!=='assistant'||last._i_verification_status!=='passed')return false;
    const input=history.findLast(lastUser);
    return !!input&&unrestrictedSource(input)&&input.content===prompt(goal,Agent);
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

// Offsets use JS string indices, not UTF-8 bytes. The objective owns the text.
function amendments(goal){
    const versions=goal.amendments??[];
    let start=0;
    if(!Array.isArray(versions))throw new Error('Invalid goal history.');
    for(const entry of versions){
        const end=entry?.end;
        if(!Number.isSafeInteger(end)||end<=start||!goal.objective.startsWith('\n\n+ ',end)||
            !Array.isArray(entry.review)||entry.review.some(note=>typeof note!=='string'))
            throw new Error('Invalid goal history.');
        start=end+4;
    }
    if(versions.length&&start>=goal.objective.length)throw new Error('Invalid goal history.');
    return versions;
}

// Display or editable drafts only. Never infer amendment offsets from punctuation or treat mixed prose as a list.
function listMarker(text){
    const m=/^\s*(?:([①-⑳])|（(\d+)）|([1-9]\d*)(、|[.)](?=\s|$)))/u.exec(text);
    if(!m)return null;
    const number=m[1]?m[1].charCodeAt(0)-'①'.charCodeAt(0)+1:Number(m[2]??m[3]);
    if(number>0xffffffff)return null;
    return {number,style:m[4]??(m[1]?'①':'（'),length:m[0].length};
}

function inlineItems(text){
    if(/[\r\n]/u.test(text)){
        const lines=text.split(/\r\n?|\n/u);
        let style;
        for(const [index,line] of lines.entries()){
            const marker=listMarker(line);
            if(!marker||marker.number!==index+1||!line.slice(marker.length).trim())return [text];
            if(index===0)style=marker.style;
            else if(marker.style!==style)return [text];
        }
        return lines;
    }
    let first=listMarker(text),prefix=0;
    const heading=/^[^:：]+(?:：|:(?=\s))/u.exec(text);
    if(!first&&heading&&heading[0].slice(0,-1).trim()){
        prefix=heading[0].length;
        first=listMarker(text.slice(prefix));
    }
    if(first?.number!==1)return [text];
    const items=[];
    let start=0,content=prefix+first.length;
    for(const {index} of text.matchAll(/[；;。]/gu)){
        if(index<content)continue;
        const end=index+1,next=listMarker(text.slice(end));
        if(!next)continue;
        if(next.style!==first.style||next.number!==items.length+2||!text.slice(content,index).trim())return [text];
        items.push(text.slice(start,end));
        start=end;
        content=end+next.length;
    }
    return text.slice(content).trim()?[...items,text.slice(start)]:[text];
}

// Only an explicit task heading can propose checkboxes. Keep ordinal markers
// so embedded commands and dependency syntax remain literal task text.
export function taskDraft(text,count){
    const match=/^(?:请?(?:向|给)?(?:当前|现有|已有)(?:的)?(?:长期)?目标(按顺序|依次)?(?:追加|增加|添加|补充)(?:以下|这些)?任务[:：]|(?:please )?(?:add|append) (?:the following )?(sequential )?tasks to (?:my|our|this|the current) goal:)/iu.exec(text);
    if(!match||size(text)>1048576)return text;
    const [heading,zhOrder,enOrder]=match,ordered=zhOrder||enOrder;
    const body=text.slice(heading.length).trim();
    if(listMarker(body)?.number!==1)return text;
    const items=inlineItems(body);
    if(items.length<2||items.length>=4096)return text;
    // The heading occupies one segment; each generated task must fit one too.
    if(ordered&&(!Number.isSafeInteger(count)||count<1||!Number.isSafeInteger(count+1+items.length)))return text;
    const lines=items.map((item,index)=>{
        const link=ordered&&index?`after:#${count+1+index} `:'';
        return '- [ ] '+link+item.trimStart();
    });
    if(lines.some(line=>Array.from(line).length>2047))return text;
    const draft=[heading,...lines].join('\n');
    return size(draft)<=1048576?draft:text;
}

function versionHistory(goal,view,offset){
    const requirements=view==='requirements';
    browserTasks(goal);
    const lines=[requirements?'Goal requirements (local, not verification):':
        'Goal history (model notes, not independent verification):'];
    const versions=amendments(goal);
    let start=0,count=0;
    for(let index=0;index<=versions.length;index++){
        const {end,review}=versions[index]??{end:goal.objective.length,review:[]};
        const text=goal.objective.slice(start,end);
        start=end+4;
        for(const item of requirements?inlineItems(text):[text]){
            if(count===offset+10){
                lines.push(`Next: /goal ${view} --after ${count}`);
                return lines.join('\n');
            }
            if(++count<=offset)continue;
            lines.push(`${requirements?'#'+count:'v'+index}: ${item}`);
            if(!requirements)for(const note of review)lines.push('Previous model review: '+note);
        }
    }
    if(!Number.isSafeInteger(offset)||offset>=count)throw new Error('Invalid goal page. Start with /goal '+view);
    return lines.join('\n');
}

// Never reconstruct a checkpoint whose top-level policy or state we cannot preserve.
const browserFields=new Set(['objective','plan','done','turn','turns','attempt','halt','progress','amendments','observed','webGoalId']);
function validateUsage({turns,requests,priced,usd,missing}){
    if(![turns,requests,priced,missing].every(n=>Number.isSafeInteger(n)&&n>=0)||
        missing>turns||priced>requests||!Number.isFinite(usd)||usd<0||(!priced&&usd!==0))
        throw new Error('Invalid observed usage.');
}

// One final meter per reviewed turn, never a budget or a replay authorization.
function observe(previous,data){
    const total={...previous??{turns:0,requests:0,priced:0,usd:0,missing:0}};
    total.turns++;
    if(!Number.isSafeInteger(data?.requests)||data.requests<1)total.missing++;
    else{
        total.requests+=data.requests;
        if(Number.isSafeInteger(data.priced_responses)&&data.priced_responses>0&&data.priced_responses<=data.requests&&
            Number.isFinite(data.estimated_usd)&&data.estimated_usd>=0){
            total.priced+=data.priced_responses;
            total.usd+=data.estimated_usd;
        }
    }
    validateUsage(total);
    return total;
}

function browserTasks(goal){
    if(goal.observed!=null)validateUsage(goal.observed);
    const list=goal.progress?.tasks??[];
    if(Object.keys(goal).some(key=>!browserFields.has(key))||
        goal.webGoalId!==undefined&&(typeof goal.webGoalId!=='string'||!/^[a-f0-9-]{36}$/u.test(goal.webGoalId))||
        !Array.isArray(list)||list.some(t=>t?.requirement_id!=null))
        throw new Error('This checkpoint requires the native console.');
    return list;
}

function status(record,{tasks,sessions},view,offset=0){
    const goal=record.goal;
    if(!goal)return 'No goal. /goal TEXT to start or /goal --paused TEXT to save without starting.';
    const lines=[`Goal (${goal.done?'done':'open'}): ${goal.objective}`];
    if(!view||view==='status'||view==='progress'){
        const count=amendments(goal).length;
        lines.push(`Revision: ${count+1} · ${count} amendment${count===1?'':'s'} · /goal requirements`);
    }
    if(goal.turns)lines.push(`Auto turn: ${goal.turn}/${goal.turns}`);
    if(goal.plan)lines.push('Checks: '+goal.plan,'Host verification: '+
        (goal.done||passed(record.history,goal,sessions.Agent)?'passed':'not yet passed'));
    const report=goal.progress,list=browserTasks(goal);
    if(view==='progress'&&goal.observed){
        const {turns,requests,priced,usd,missing}=goal.observed;
        lines.push(`Reviewed turns: ${turns} · measured requests: ${requests} · priced: ${priced}/${requests}`+
            ` · known reference USD: ${priced?usd.toFixed(6):'—'} · missing meters: ${missing}`);
    }
    const notes=view==='review'?[...(report?.evidence??[]),...(report?.review??[])]:[];
    const count=view==='review'?notes.length:list.length;
    if(offset&&(!Number.isSafeInteger(offset)||offset>=count))throw new Error('Invalid goal page. Start with /goal '+view);
    const end=offset+10;
    if(report){
        if(list.length){
            const done=new Set(list.filter(t=>t.status==='done').map(t=>t.id));
            const ready=[],blocked=[],waitingTasks=[];
            lines.push(`Tasks: ${done.size}/${list.length}`);
            // Resolve dependencies against the full checkpoint, not just this page.
            const visible=view==='tasks'?list.slice(offset,end):list;
            for(const item of visible){
                const waiting=item.depends_on?.filter(id=>!done.has(id));
                if(view==='progress'){
                    if(item.status==='blocked')blocked.push('#'+item.id);
                    else if(['todo','in_progress'].includes(item.status)){
                        const group=waiting?.length?waitingTasks:ready;
                        group.push('#'+item.id);
                    }
                }
                if(view!=='progress'&&view!=='review')lines.push(`#${item.id} [${item.status}] ${item.task}`+(item.note?' · '+item.note:'')+
                    (waiting?.length?' · waiting for #'+waiting.join(', #'):''));
            }
            if(view==='progress'){
                lines.push('Ready: '+(ready.join(', ')||'—'));
                if(blocked.length)lines.push('Blocked tasks: '+blocked.join(', '));
                if(waitingTasks.length)lines.push('Waiting tasks: '+waitingTasks.join(', '));
            }
        }
        const previous=report.evidence?.at(-1);
        if(view==='review'){
            lines.push('Model notes (not independent verification):',...notes.slice(offset,end));
        }else if(previous&&report.status!=='progress')lines.push('Last progress: '+previous);
        if((view==='tasks'||view==='review')&&end<count)lines.push(`Next: /goal ${view} --after ${end}`);
        const labels={review:'Awaiting user review',complete:'Complete',progress:'Progress',blocked:'Blocked',stopped:'Stopped'};
        if(!goal.done||report.status==='progress')lines.push(labels[report.status]+': '+report.detail);
    }
    if(!goal.done){
        if(tasks.goalRunning(record.id))lines.push('Running · /goal pause to stop');
        else if(goal.halt)lines.push(goal.halt);
    }
    return lines.join('\n');
}

async function checkpoint(record,sessions,next,options,event){
    const saved=record.goal;
    const existed=!!record.eventInbox;
    const row=event&&harnessEvent(record,event.turnId,event.kind,{goal:next,interrupts:event.kind==='goal_amended'});
    record.goal=next;
    try{await sessions.save(record,options);}catch(error){
        if(row){
            record.eventInbox=record.eventInbox.filter(item=>item!==row);
            if(!existed&&!record.eventInbox.length)delete record.eventInbox;
        }
        if(record.goal===next)record.goal=saved;throw error;
    }
    if(record.goal!==next)throw new Error('Goal changed while saving. Review /goal before continuing.');
}

// Each adapter run starts its own meter. Carry the remaining allowance across
// automatic turns only; a manual resume is a new, explicit execution.
function debit(remaining,data){
    // Validate independently before Math.min can hide an invalid ceiling.
    const {steps}=remaining;
    if(steps!=null&&(!Number.isSafeInteger(steps)||steps<1||steps>32))return 'Invalid step limit.';
    for(const cap of [remaining.requests,steps,data?.request_limit]){
        if(cap==null)continue;
        if(!Number.isSafeInteger(cap)||cap<1||cap>1_000_000)return 'Invalid request limit.';
        remaining.requests=Math.min(remaining.requests??cap,cap);
    }
    for(const cap of [remaining.usd,data?.price_limit_usd]){
        if(cap==null)continue;
        if(!Number.isFinite(cap)||cap<=0)return 'Invalid reference cost limit.';
        remaining.usd=Math.min(remaining.usd??cap,cap);
    }
    if(!Number.isSafeInteger(data?.requests)||data.requests<1)return 'Missing request count.';
    if(remaining.requests!=null&&(remaining.requests-=data.requests)<=0)return 'Request limit reached.';
    if(remaining.usd!=null){
        if(data.priced_responses!==data.requests||!Number.isFinite(data.estimated_usd)||data.estimated_usd<0)
            return 'Incomplete pricing.';
        // Track the rounding uncertainty across subtractions, not a fixed USD floor.
        if(data.estimated_usd>0)remaining.roundoff+=Math.max(Number.MIN_VALUE,Number.EPSILON*remaining.usd);
        remaining.usd-=data.estimated_usd;
        if(remaining.usd<=remaining.roundoff)return 'Reference cost limit reached.';
    }
}

export async function reviewGoal({record,task,sessions,config,signal,canContinue,run}){
    const {agent}=task;
    let expected=task.goalPrompt;
    const remaining={steps:config.max_steps,requests:config.resources?.max_requests,usd:config.resources?.max_estimated_usd,roundoff:0};
    while(expected){
        if(signal.aborted)return;
        const extension=task.extension;
        const saved=extension?.original??record.goal;
        if(extension&&record.goal!==extension.updated)throw new Error('Goal changed before review.');
        if(!saved||saved.done||expected!==prompt(saved,sessions.Agent))return;
        if(task.revised||task.intervened){
            // Results remain in the tool journal/history, not in the revised checklist.
            const halt=task.appendFailed?'Amendment save failed. Check /goal history before /goal resume.':
                task.revised?'Goal changed. Review /goal and prior tool results before /goal resume.':
                'Live input changed this turn. Review /goal before /goal resume; use /goal append for lasting requirements.';
            return checkpoint(record,sessions,{...record.goal,halt,observed:observe(saved.observed,task.resources)});
        }
        const {evidence,recent}=saved.progress??{};
        const tasks=browserTasks(saved);
        const progress=JSON.parse(agent.goal_review(expected,JSON.stringify({evidence,recent,tasks})));
        const observed=observe(saved.observed,task.resources);
        const next={...saved,progress,observed};
        delete next.halt;
        if(progress.status==='complete'){
            if(saved.plan&&!passed(record.history,saved,sessions.Agent)){
                progress.status='stopped';progress.detail='Host verification not passed.';
            }else next.done=true;
        }
        if(progress.status!=='progress')return checkpoint(record,sessions,next,undefined,
            next.done&&{kind:'goal_completed',turnId:task.turnId??crypto.randomUUID()});
        const stop=reason=>checkpoint(record,sessions,{...next,halt:reason});
        if(saved.turns&&saved.turn>=saved.turns)return stop('Goal turn limit reached.');
        const halt=debit(remaining,task.resources);
        if(halt)return stop(halt);
        const interrupted='Work pending or execution settings changed. Check the configuration before /goal resume.';
        if(!canContinue())return stop(interrupted);
        const upcoming={...next,turn:(saved.turn??1)+1};
        if(saved.plan)upcoming.attempt=crypto.randomUUID();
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

function extend(saved,text){
    const progress=saved.progress;
    const objective=saved.objective+'\n\n+ '+text;
    if(size(objective)>8192)throw new Error('Beyond 8192 bytes use goal documents in the native console.');
    const next={...saved,objective,halt:'Review the extended objective before /goal resume.'};
    const review=saved.progress?.review??[];
    if(!Array.isArray(review))throw new Error('Invalid goal history.');
    next.amendments=[...amendments(saved),{end:saved.objective.length,review}];
    amendments(next);
    if(progress)next.progress={...progress,status:'stopped',detail:'Objective extended',review:[]};
    return next;
}

// Paused documents are local only. Never dispatch a placeholder as an objective.
const writingDocument=new WeakSet();
// References point backwards to task heads only. No graph traversal or implicit acceptance.
const documentNote=/^@(accept|constraint|evidence)[ \t]+#([1-9]\d*)[ \t]+(\S[^\r\n]*)\r?\n?$/u;
async function indexDocumentLinks(record,sessions,rows,revision){
    const base=rows[0].index,external=new Set();
    function link(id,index){
        if(!Number.isSafeInteger(id)||id<1||id>index)throw new Error('Invalid document reference.');
        if(id<=base)external.add(id);
        else if(rows[id-1-base].task?.id!==id)throw new Error('Invalid document task reference.');
    }
    for(const [i,row] of rows.entries()){
        if(i&&!rows[i-1].text.endsWith('\n'))continue;
        const {index,text,task}=row;
        if(task){
            const body=text.replace(/^\s*[-*] \[[ xX]\][ \t]+(?:P[0-3][ \t]+)?/u,'');
            if(!body.startsWith('after:'))continue;
            const match=/^after:(#[1-9]\d*(?:,#[1-9]\d*){0,15})[ \t]+\S/u.exec(body);
            if(!match)throw new Error('Invalid document dependencies.');
            const ids=match[1].split(',').map(value=>Number(value.slice(1)));
            if(new Set(ids).size!==ids.length)throw new Error('Invalid document duplicate dependency.');
            for(const id of ids)link(id,index);
            task.after=ids;
        }else if(/^@(accept|constraint|evidence)\b/u.test(text)){
            const note=documentNote.exec(text);
            if(!note||(!text.endsWith('\n')&&i+1<rows.length))throw new Error('Invalid document review note.');
            const id=Number(note[2]);
            link(id,index);
            row.review={id,kind:note[1],body:note[3]};
        }
    }
    if(external.size>64)throw new Error('Invalid document: at most 64 earlier tasks per write.');
    await Promise.all([...external].map(async id=>{
        const [row]=await sessions.store.goalRows(record.id,id-1,id,revision);
        if(row?.index!==id-1||row.task?.id!==id)throw new Error('Invalid document task reference.');
        if(row.accepted!==undefined&&rows.some(r=>r.review?.id===id&&['accept','constraint'].includes(r.review.kind)))
            throw new Error('Add a new task for changed criteria on an accepted task.');
    }));
}

async function saveDocument(record,sessions,text,previous){
    if(isTemporaryWorkspace(record.workspaceId))throw new Error('Use a persistent workspace for goal documents.');
    if(!text||size(text)>1048576||!text.isWellFormed())throw new Error('Expected 1..1048576 UTF-8 bytes.');
    const revision=record.revision;
    writingDocument.add(record);
    try{
        const digest=await documentDigest(text);
        if(previous?.digest===digest)return 'Already appended; no changes.';
        const version=(previous?.version??0)+1,rows=[];
        let count=previous?.count??0,taskCount=previous?.taskCount??0,lineStart=true,task;
        // Bound each chunk even for four-byte characters; retain original line endings.
        for(const [part] of text.matchAll(/[^\n]{1,2047}\n?|\n/gu)){
            if(rows.length===4096)throw new Error('Use at most 4096 segments per write.');
            // Checkbox text is never evidence, even if the author marked it complete.
            if(lineStart){
                const marker=/^\s*[-*] \[[ xX]\][ \t]+(?=\S)(?:P([0-3])[ \t]+(?=\S))?/u.exec(part);
                task=marker?{id:count+1,priority:Number(marker[1]??2)}:undefined;
                if(task)taskCount++;
            }
            const row={index:count++,version,text:part,task};
            if(task?.id===count)row.fresh=true;
            rows.push(row);
            lineStart=part.endsWith('\n');
        }
        if(!Number.isSafeInteger(count))throw new Error('Invalid segment index.');
        await indexDocumentLinks(record,sessions,rows,revision);
        if(record.revision!==revision)throw new Error('Document changed while indexing.');
        const next={objective:'Local document',done:false,webDocument:{version,count,digest,taskCount,instance:previous?.instance??crypto.randomUUID()}};
        await checkpoint(record,sessions,next,{goalRows:rows});
        return `Goal saved and paused · v${version} · ${count} segments. Use /goal requirements. Execution unavailable.`;
    }finally{writingDocument.delete(record);}
}

// Accepted is a historical user decision, not a grant to run anything.
async function waitingParents(record,sessions,task,revision,cache=new Map()){
    const ids=documentParents(task);
    if(!ids)throw new Error('Invalid document dependencies.');
    const waiting=[];
    for(const id of ids){
        if(!cache.has(id)){
            const [row]=await sessions.store.goalRows(record.id,id-1,id,revision);
            cache.set(id,row);
        }
        const parent=cache.get(id);
        if(!acceptedParent(parent,id,record.goal.webDocument.version))waiting.push(id);
    }
    return waiting;
}

function documentChecks(lines){
    const checks=new Map();
    for(const line of lines){
        const match=/^([a-f0-9]{64}) ([^\p{C}\p{Zl}\p{Zp}]+)$/u.exec(line);
        if(!match)throw new Error('Expected SHA256 relative/path on each line.');
        const [,expected,path]=match;
        if(checks.has(path)||path.startsWith('/')||size(path)>1024||path.trim()!==path||browserPath(path).path!==path)
            throw new Error('Invalid document check target.');
        checks.set(path,expected);
    }
    return checks;
}

// Read-only queue and final resume preflight must agree, including on legacy rows.
// Only an absent marker is pending. Never turn damaged state into permission to retry.
const resumableHead=row=>row.accepted===undefined&&row.fresh===true;
function acceptanceLabel(row,id,version){
    if(row.accepted===undefined)return 'todo';
    return acceptedParent(row,id,version)?`accepted v${row.accepted.version}`:'invalid acceptance';
}
function requirePending(row,id,version){
    if(row.accepted===undefined)return;
    if(!acceptedParent(row,id,version))throw new Error('Invalid acceptance record.');
    throw new Error('Task already accepted.');
}

// One explicit batch authorization, one durable checkpoint per attempted task.
// Never derive a path, digest or permission from document text.
async function runDocumentChecks(record,sessions,tasks,command,fileScope,dispatch=false){
    const {goal,revision,workspaceId}=record,{version,count}=goal.webDocument;
    const [header,...lines]=command.split(/\r?\n/u);
    const preview=dispatch&&header.startsWith('review --resume ');
    const resume=preview||header.startsWith(dispatch?'send-doc --resume ':'check-doc --resume ');
    const expected=preview?`review --resume v${version}`:dispatch?`send-doc ${resume?'--resume':'--run'} v${version} --current --accept-files`:`check-doc ${resume?'--resume':'--run'} v${version}`;
    if(header!==expected)throw new Error('Review the current document version before running.');
    if(command.length>10000||!lines.length||lines.length>8||isTemporaryWorkspace(workspaceId))
        throw new Error('Expected 1..8 local task checks.');
    const batchGuard=dispatch&&!preview?tasks.documentGuard(record):null;
    batchGuard?.(goal);
    const pending=new Map(),cache=new Map(),results=[],seen=new Set(),skips=[];
    writingDocument.add(record);
    try{
        for(const line of lines){
            const match=/^#([1-9]\d*)(?: --context (#[1-9]\d*(?:,#[1-9]\d*){0,7}))? (.+)$/u.exec(line),id=Number(match?.[1]);
            if(!match||id>count||seen.has(id))throw new Error('Expected distinct task ids.');
            const [, ,context,file]=match;
            if(context&&!dispatch)throw new Error('Context requires explicit model dispatch.');
            documentChecks([file]);
            seen.add(id);
            // Legacy rows and every recorded attempt are ineligible, even after a crash.
            if(dispatch&&resume){
                const [head]=await sessions.store.goalRows(record.id,id-1,id,revision);
                if(head?.index!==id-1||head.task?.id!==id)throw new Error('Expected a task head.');
                if(!resumableHead(head)){
                    skips.push(`#${id} skipped · ${head.accepted===undefined?'prior attempt or legacy task':acceptanceLabel(head,id,version)}`);
                    continue;
                }
            }
            const row=dispatch?(await documentPayload(record,sessions,id,context,count,revision)).head:
                (await sessions.store.goalRows(record.id,id-1,id,revision))[0];
            if(row?.index!==id-1||row.task?.id!==id||![0,1,2,3].includes(row.task.priority))
                throw new Error('Expected a task head.');
            // Local checks never resend an attempt, including for legacy tasks.
            if(!dispatch&&resume&&row.accepted!==undefined){
                if(!acceptedParent(row,id,version))throw new Error('Invalid acceptance record.');
                skips.push(`#${id} skipped · accepted v${row.accepted.version}`);
                continue;
            }
            requirePending(row,id,version);
            const waiting=await waitingParents(record,sessions,row.task,revision,cache);
            pending.set(id,{id,line,file,context,waiting,priority:row.task.priority});
        }
        if(record.goal!==goal||record.revision!==revision||record.workspaceId!==workspaceId)
            throw new Error('Document changed before running.');
        const readyNow=()=>[...pending.values()].filter(item=>!item.waiting.length)
            .sort((a,b)=>a.priority-b.priority||a.id-b.id);
        const waitingLines=()=>[...pending.values()].filter(item=>item.waiting.length)
            .map(({id,waiting})=>`#${id} waiting for #${waiting.join(', #')}`);
        const advance=(id,accepted)=>{
            pending.delete(id);
            if(accepted){
                for(const item of pending.values())item.waiting=item.waiting.filter(parent=>parent!==id);
            }
        };
        if(preview){
            const ready=readyNow().map(({id,priority,context})=>`#${id} P${priority} ready now${context?' · context '+context:''}`);
            const lines=[`Local resume preview v${version} · no authorization, file checks or requests`,...skips,...ready,...waitingLines()];
            // Only consume the local queue. A real run must recompute from persisted checks.
            const order=[];
            for(let next=readyNow()[0];next;next=readyNow()[0]){
                order.push(`#${next.id}`);
                advance(next.id,true);
            }
            lines.push(order.length?`If all checks pass · up to ${order.length} tasks: ${order.join(' → ')}`:'No dispatchable tasks');
            if(pending.size)lines.push(`Still blocked: ${[...pending.keys()].sort((a,b)=>a-b).map(id=>`#${id}`).join(', ')}`);
            return lines.join('\n');
        }
        let current=version;
        while(pending.size){
            const ready=readyNow();
            if(!ready.length)break;
            const {id,line,file,context}=ready[0];
            let result;
            if(dispatch){
                batchGuard(record.goal,!results.length);
                if(results.length&&record.draft)throw new Error('New draft. Document run stopped.');
                result=await sendDocumentTask(record,sessions,tasks,{expected:current,id,context,files:file},fileScope,true);
                if(!result)throw new Error('Document run stopped. Review attempts before retrying.');
                current++; // Dispatch attempt checkpoint precedes the file result.
            }else{
                const check=`check-doc --accept v${current} ${line}`;
                result=await checkDocument(record,sessions,tasks,check,fileScope,true);
            }
            results.push(result.message);
            advance(id,result.acceptTask);
            current++;
            if(record.workspaceId!==workspaceId||record.goal?.webDocument?.version!==current)
                throw new Error('Document changed during run.');
        }
        return [...skips,...results,...waitingLines()].join('\n');
    }finally{writingDocument.delete(record);}
}

// Only a directly submitted command can request a read. Never evaluate document notes.
async function checkDocument(record,sessions,tasks,command,fileScope,inRun=false,guard){
    const header=/^check-doc (?:--accept v([1-9]\d*) )?#([1-9]\d*) /u.exec(command);
    const {goal,revision,workspaceId}=record,head=goal.webDocument;
    if(!header||command.length>10000||isTemporaryWorkspace(workspaceId))
        throw new Error('Expected /goal check-doc #TASK SHA256 relative/path');
    const accepting=header[1]!==undefined;
    if(accepting&&Number(header[1])!==head.version)throw new Error('Review the current document version before accepting.');
    const id=Number(header[2]),lines=command.slice(header[0].length).split(/\r?\n/u);
    if(id>head.count||lines.length>8||!Number.isSafeInteger(head.count+lines.length))
        throw new Error('Expected a valid task and 1..8 files.');
    const checks=documentChecks(lines);
    const changed=()=>record.goal!==goal||record.revision!==revision||record.workspaceId!==workspaceId||
        tasks.runningId||record.pendingMessages?.length||record.journal;
    writingDocument.add(record);
    try{
        const [row]=await sessions.store.goalRows(record.id,id-1,id,revision);
        if(changed()||row?.index!==id-1||row.task?.id!==id)throw new Error('Expected an unchanged task head.');
        if(accepting){
            requirePending(row,id,head.version);
            const waiting=await waitingParents(record,sessions,row.task,revision);
            if(waiting.length)throw new Error(`Waiting for #${waiting.join(', #')}`);
        }
        const version=head.version+1,rows=[];
        // One shared workspace lease, sequential reads, one session commit after release.
        await fileScope(workspaceId,async read=>{
            for(const [path,expected] of checks){
                if(changed())throw new Error('Document changed during verification.');
                guard?.(false);
                const actual=await read(path);
                const result=actual===null?'missing':actual===expected?'match':'mismatch';
                const body=`${path} · expected ${expected} · observed ${actual??'missing'} · ${new Date().toISOString()}`;
                const review={id,kind:'file',result,body};
                rows.push({index:head.count+rows.length,version,review,text:`#${id} SHA-256 ${result}: ${body}`});
            }
        });
        guard?.(false);
        if(changed()||rows.length!==checks.size)throw new Error('Document changed during verification.');
        if(rows.length>1){
            const hits=rows.filter(row=>row.review.result==='match').length;
            const summary=`Group v${version}: ${hits}/${rows.length} matched`;
            for(const row of rows){
                row.review.body+=` · ${summary}`;
                row.text+=` · ${summary}`;
            }
        }
        const acceptTask=accepting&&rows.every(row=>row.review.result==='match')?{id,version}:undefined;
        if(acceptTask){
            const note=` · #${id} accepted v${version}`;
            rows[0].review.body+=note;
            rows[0].text+=note;
        }
        // Only the guarded post-dispatch path can attest to an ordinary task return.
        if(guard)rows[0].review.dispatch={attempt:head.version,accepted:Boolean(acceptTask)};
        const next={...goal,webDocument:{...head,version,count:head.count+rows.length}};
        await checkpoint(record,sessions,next,{goalRows:rows,acceptTask});
        const message=rows.map(row=>row.text).join('\n');
        return inRun?{message,acceptTask}:message;
    }finally{if(!inRun)writingDocument.delete(record);}
}

// Read at a pinned revision both during batch preflight and just before each dispatch.
async function documentPayload(record,sessions,id,context,count,revision){
    const end=Math.min(count,id+9);
    const rows=await sessions.store.goalRows(record.id,id-1,end,revision),head=rows[0];
    if(rows.length!==end-id+1||head.task?.id!==id||rows.some((r,i)=>r.index!==id-1+i||typeof r.text!=='string'))
        throw new Error('Expected a complete task head.');
    requirePending(head,id,record.goal.webDocument.version);
    let text='';
    for(const row of rows){
        if(row.task?.id!==id)break;
        text+=row.text;
        if(row.text.endsWith('\n'))break;
    }
    // Treat references as data, never as authorization or additional tasks.
    const refs=context?.split(',')??[];
    if(new Set(refs).size!==refs.length)throw new Error('Duplicate document context.');
    for(const ref of refs){
        const entry=Number(ref.slice(1));
        if(entry<=id||entry>count)throw new Error('Invalid document context entry.');
        const [row]=await sessions.store.goalRows(record.id,entry-1,entry,revision);
        const note=documentNote.exec(row?.text);
        if(row?.index!==entry-1||!note||note[1]==='evidence'||Number(note[2])!==id||
            row.review?.id!==id||row.review.kind!==note[1]||row.review.body!==note[3])
            throw new Error('Expected linked constraint or acceptance context.');
        text+=`\nEntry ${ref} (${note[1]}): ${note[3]}`;
    }
    if(size(text)>8192)throw new Error('Task and context too large; split them into smaller tasks.');
    return {head,text,refs};
}

// A single user-selected task uses ordinary message admission, never goal auto-review.
async function sendDocumentTask(record,sessions,tasks,{expected,id,context,files},fileScope,inRun=false){
    const {goal,revision,workspaceId,id:sessionId}=record,{version,count}=goal.webDocument;
    if(expected!==version)throw new Error('Review the current document version before sending.');
    if(id>count||!Number.isSafeInteger(count+2)||isTemporaryWorkspace(record.workspaceId))
        throw new Error('Expected a persistent task head.');
    // Validate the entire local plan before committing an attempt or calling a provider.
    // Never persist a reusable authorization or put the check specification in the prompt.
    let verification;
    if(files!==undefined){
        const lines=files.split(/\r?\n/u);
        verification=`check-doc --accept v${version+1} #${id} ${files}`;
        if(typeof fileScope!=='function'||verification.length>10000||lines.length>8||!Number.isSafeInteger(count+1+lines.length))
            throw new Error('Expected 1..8 local file checks.');
        documentChecks(lines);
    }
    const guard=tasks.documentGuard(record);
    guard(goal);
    writingDocument.add(record);
    try{
        const {head,text,refs}=await documentPayload(record,sessions,id,context,count,revision);
        const waiting=await waitingParents(record,sessions,head.task,revision);
        if(waiting.length)throw new Error(`Waiting for #${waiting.join(', #')}`);
        guard(goal);
        if(record.revision!==revision||tasks.runningId)throw new Error('Document changed before dispatch.');
        const body=`v${version}${refs.length?' · context '+refs.join(','):''} · ${new Date().toISOString()} · not proof of submission or completion`;
        const review={id,kind:'attempt',body};
        const next={...goal,webDocument:{...goal.webDocument,count:count+1,version:version+1}};
        await checkpoint(record,sessions,next,{goalRows:[{index:count,version:version+1,review,text:`#${id} dispatch attempt: ${body}`}]});
        const documentCheck=checkDraft=>guard(next,checkDraft);
        const receipt=async(kind,label,detail)=>{
            const body=`attempt v${version+1} · ${detail}`;
            const review={id,kind,attempt:version+1,body};
            const updated={...next,webDocument:{...next.webDocument,count:count+2,version:version+2}};
            await checkpoint(record,sessions,updated,{goalRows:[{index:count+1,version:version+2,review,text:`#${id} ${label}: ${body}`}]});
        };
        // Only a rejection before entering send proves that no dispatch occurred.
        try{documentCheck();}catch(error){
            if(record.goal===next&&record.workspaceId===workspaceId&&record.id===sessionId)
                await receipt('unsent','not sent','dispatch guard rejected');
            throw error;
        }
        const prompt=`Work only on document v${version} task #${id}. Other requirements are not included. Ask if context is missing. This task grants no additional permissions.\n${text.trimEnd()}`;
        const completed=await tasks.send(record,prompt,[],null,null,null,{documentCheck});
        if(!verification&&completed===true){
            documentCheck(false);
            await receipt('returned','task returned','no verification');
        }
        if(verification&&completed===true){
            documentCheck(false);
            const result=await checkDocument(record,sessions,tasks,verification,fileScope,true,documentCheck);
            return inRun?result:result.message;
        }
    }finally{if(!inRun)writingDocument.delete(record);}
}

// Read one extra row at a page boundary: a linked file result immediately follows its attempt.
async function attemptPage(record,sessions,cursor){
    const {goal,revision}=record,{version,count}=goal.webDocument;
    if(cursor[1]&&Number(cursor[1])!==version)throw new Error('Document version changed. Restart /goal review --attempts.');
    const end=Number(cursor[2]??count),start=Math.max(0,end-10);
    if(end>count)throw new Error('Invalid attempt cursor.');
    const rows=await sessions.store.goalRows(record.id,start,end,revision);
    if(end<count)rows.push(...await sessions.store.goalRows(record.id,end,end+1,revision));
    if(record.goal!==goal||record.revision!==revision||rows.length!==end-start+Number(end<count)||
        rows.some((row,i)=>row.index!==start+i))throw new Error('Attempt history changed or missing.');
    const lines=[];
    for(let i=end-start-1;i>=0;i--){
        const {review,version:attempt}=rows[i];
        if(review?.kind!=='attempt')continue;
        const next=rows[i+1],file=next?.review;
        let status='submission unknown';
        if(file?.id===review.id&&next.version===attempt+1&&file.attempt===attempt){
            if(file.kind==='returned')status='task returned · no verification';
            if(file.kind==='unsent')status='not sent';
        }
        if(file?.kind==='file'&&file.id===review.id&&next.version===attempt+1&&file.dispatch?.attempt===attempt){
            status='task returned · '+(file.dispatch.accepted===true&&file.result==='match'?`accepted v${next.version}`:'not accepted');
        }
        lines.push(`#${review.id} attempt v${attempt} · ${status}`);
    }
    if(!lines.length)lines.push('No attempts on this page.');
    if(start)lines.push(`Next: /goal review --attempts v${version} --before ${start}`);
    return lines.join('\n');
}

async function documentPage(record,sessions,view,start,queue,archive){
    const goal=record.goal,{count,version}=goal.webDocument;
    if(!Number.isSafeInteger(start)||start>=count)throw new Error('Invalid goal page.');
    const revision=record.revision,end=Math.min(count,start+10),rows=await sessions.store.goalRows(record.id,start,end,revision,archive);
    if(rows.length!==end-start||rows.some((row,i)=>row.index!==start+i||typeof row.text!=='string'))
        throw new Error('Goal segments missing or invalid.');
    if(view==='review'){
        const lines=[];
        for(const {review,index} of rows){
            if(!review)continue;
            const kind=review.kind==='unsent'?'not sent':review.kind==='returned'?'task returned':review.kind==='attempt'?'dispatch attempt':review.kind==='file'?`SHA-256 ${review.result}`:review.kind==='accept'?'acceptance':review.kind==='constraint'?'constraint':'unverified evidence';
            lines.push(`Entry ${index+1} · #${review.id} ${kind}: ${review.body}`);
        }
        if(!lines.length)lines.push('No review notes on this page.');
        if(end<count)lines.push(`Next: /goal review --after ${end}`);
        return lines.join('\n');
    }
    if(view==='tasks'){
        const {priority,mode}=queue??{},resume=mode==='resumable';
        const lines=[],cache=new Map(rows.map(row=>[row.index+1,row]));
        for(const row of rows){
            const {task,index,text,accepted}=row;
            if(task===undefined)continue;
            if(!Number.isSafeInteger(task?.id)||task.id<1||task.id>index+1||![0,1,2,3].includes(task.priority))
                throw new Error('Goal task index invalid.');
            if(priority!==undefined){
                if(task.id!==index+1||task.priority!==priority||accepted!==undefined)continue;
                if(resume&&!resumableHead(row))continue;
                const waiting=await waitingParents(record,sessions,task,revision,cache);
                if(!waiting.length)lines.push(`#${task.id} P${priority} ready: ${text.trimEnd()}`);
                continue;
            }
            const state=acceptanceLabel(row,task.id,version);
            const label=task.id===index+1?`#${task.id} P${task.priority} ${state}`:`continued #${task.id}`;
            const pending=task.id===index+1?await waitingParents(record,sessions,task,revision,cache):[];
            const waits=pending.length?` · waits for #${pending.join(', #')}`:task.id===index+1&&task.after?.length&&accepted===undefined?' · ready':'';
            lines.push(`${label}${waits}: ${text}`);
        }
        if(record.goal!==goal||record.revision!==revision)throw new Error('Document changed while reading tasks.');
        // Complete each priority pass before advancing, even across empty pages.
        if(priority!==undefined){
            if(!lines.length)lines.push(`No ${mode} tasks on this page.`);
            const next=end<count?priority:priority+1;
            if(next<=3)lines.push(`Next: /goal tasks --${mode} v${version} P${next} --after ${end<count?end:0}`);
            return `${resume?'Resumable':'Ready'} queue v${version} · P${priority} · task heads only\n${lines.join('\n')}`;
        }
        if(!lines.length)lines.push('No indexed tasks on this page.');
        if(end<count)lines.push(`Next: /goal tasks --after ${end}`);
        return lines.join('\n');
    }
    const lines=rows.map(row=>`${view==='history'?'v'+row.version+' ':''}#${row.index+1}: ${row.text}`);
    if(end<count)lines.push(`Next: /goal ${view} --after ${end}`);
    return lines.join('\n');
}

// A local draft locator, not authorization. Legacy heads get an instance on their next append.
export async function amendmentPin({id,workspaceId,goal:{webDocument:head}}){
    const {instance,version,count,digest}=head;
    const key=await documentDigest(JSON.stringify([id,workspaceId,instance,version,count,digest]));
    return `v${version}:${key}`;
}

async function documentDigest(text){
    const bytes=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(text));
    return Array.from(new Uint8Array(bytes),b=>b.toString(16).padStart(2,'0')).join('');
}

// Plaintext, local, bounded. Historical evidence is not permission to resume.
async function backupDocument(record,sessions,command,download){
    const match=/^backup-doc v([1-9]\d*) --plaintext(?: --after (0|[1-9]\d*)(?: --source ([a-f0-9]{64}))?)?$/u.exec(command);
    const {id,workspaceId,revision,goal}=record,{version,count,digest,instance}=goal.webDocument;
    const start=Number(match?.[2]??0),end=Math.min(start+100,count);
    if(!match||Number(match[1])!==version||start>=count||start%100!==0)
        throw new Error(`Use /goal backup-doc v${version} --plaintext [--after N] at a volume boundary.`);
    // Bind all volumes to one local document, not just its most recent append.
    const source=await documentDigest(JSON.stringify(['backup',workspaceId,id,instance,digest,version,count]));
    if(match[3]&&match[3]!==source)throw new Error('Backup source changed. Restart the export from the first volume.');
    const rows=[];
    for(let offset=start;offset<end;offset+=10){
        const limit=Math.min(end,offset+10);
        const page=await sessions.store.goalRows(id,offset,limit,revision);
        if(page.length!==limit-offset)throw new Error('Document page damaged.');
        for(const {index,version:v,text,task,review,accepted} of page){
            if(index!==start+rows.length||typeof text!=='string'||!Number.isSafeInteger(v)||v<1||v>version)
                throw new Error('Document segment damaged.');
            rows.push({index,version:v,text,task,review,accepted});
        }
    }
    const payload={format:'i.goal.volume.v1',source,version,count,start,end,rows};
    const sha256=await documentDigest(JSON.stringify(payload));
    if(record.revision!==revision||record.goal!==goal||record.id!==id||record.workspaceId!==workspaceId)throw new Error('Document changed during backup.');
    download(new Blob([JSON.stringify({payload,sha256})],{type:'application/json'}),`goal-v${version}-${start+1}-${end}.json`);
    return `Plaintext download requested · ${start+1}–${end}/${count} · `+
        (end===count?'last volume':`next: /goal backup-doc v${version} --plaintext --after ${end} --source ${source}`);
}

// Keep only file handles and numeric offsets between volumes. Never interpret
// task metadata, evidence or attempts as trusted state or authorization.
async function verifyVolumes(files,stage){
    const invalid=()=>new Error('Invalid or incomplete goal backup. Select all original JSON volumes from one export.');
    if(!files.length)return 'Backup verification cancelled.';
    const volumes=Array.from(files,file=>{
        const name=/^goal-v([1-9]\d*)-([1-9]\d*)-([1-9]\d*)\.json$/u.exec(file.name);
        if(!name||file.size>8388608)throw invalid();
        return {file,start:Number(name[2])-1,end:Number(name[3]),version:Number(name[1])};
    }).sort((a,b)=>a.start-b.start);
    let source,count,version,index=0,current=0;
    for(const volume of volumes){
        if(volume.start!==index)throw invalid();
        const bytes=await volume.file.arrayBuffer();
        // JSON parser diagnostics may include private snippets; do not echo them.
        let p,sha256;
        try{
            const raw=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(bytes);
            ({payload:p,sha256}=JSON.parse(raw));
            if(p?.format!=='i.goal.volume.v1'||JSON.stringify({payload:p,sha256})!==raw||
                await documentDigest(JSON.stringify(p))!==sha256)throw invalid();
        }catch{throw invalid();}
        if(!index){
            ({source,count,version}=p);
            if(typeof source!=='string'||!/^[a-f0-9]{64}$/u.test(source)||!Number.isSafeInteger(count)||
                !Number.isSafeInteger(version)||version<1||version>count)throw invalid();
        }
        if(p.source!==source||p.count!==count||p.version!==version||volume.version!==version||
            p.start!==index||index>=count||p.end!==Math.min(count,index+100)||p.end!==volume.end||
            !Array.isArray(p.rows)||p.rows.length!==p.end-index)throw invalid();
        for(const row of p.rows){
            if(row?.index!==index||typeof row.text!=='string'||!row.text||!row.text.isWellFormed()||
                !Number.isSafeInteger(row.version)||row.version<1||row.version<current||row.version>current+1)throw invalid();
            current=row.version;
            index++;
        }
        if(stage)await stage(p.rows.map(({index,version,text})=>({index,version,text})));
    }
    if(index!==count||current!==version)throw invalid();
    if(stage)return {count,version};
    return `Verified ${files.length} volume${files.length===1?'':'s'} · v${version} · ${count} segments · checksums and continuity only. Nothing restored.`;
}

const archiveStatus=({version,count})=>`Read-only archive · v${version} · ${count} segments. Untrusted text only. Use /goal history, /goal fork-doc v${version} #TASK [#TASK …] [--context #ENTRY,…] or /goal clear.`;

// Archive metadata is not evidence. Copy only complete tasks and selected criteria, never a continuation.
async function forkArchive(record,{sessions,tasks,isCurrent,confirmFork,openFork,blocked},command){
    const {id,revision,workspaceId,goal}=record,{archive,count,version}=goal.webDocument;
    const match=/^fork-doc v([1-9]\d*)((?: #[1-9]\d*){1,8})(?: --context (#[1-9]\d*(?:,#[1-9]\d*){0,7}))?$/u.exec(command);
    const taskIds=match?match[2].split(' #').slice(1).map(Number):[];
    const criteria=match?.[3]?.split(',').map(ref=>Number(ref.slice(1)))??[];
    const ids=[...taskIds,...criteria].sort((a,b)=>a-b);
    function guard(){
        if(!match||Number(match[1])!==version||ids.at(-1)>count||new Set(ids).size!==ids.length||blocked||record.status!=='idle'||record.journal||record.pendingMessages?.length||
            record.revision!==revision||record.goal!==goal||record.workspaceId!==workspaceId||isTemporaryWorkspace(workspaceId)||tasks.runningId||!isCurrent())
            throw new Error('Review the current idle archive. Use /goal fork-doc vVERSION #TASK [#TASK …] [--context #ENTRY,…] (up to 8 each).');
    }
    guard();
    writingDocument.add(record);
    try{
        const parts=[];
        for(const sourceId of ids){
            const index=sourceId-1,start=Math.max(0,index-1);
            const rows=await sessions.store.goalRows(id,start,index+1,revision,archive);
            guard();
            const row=rows[index-start],raw=row?.text;
            if(typeof raw!=='string'||row.index!==index||rows[0].index!==start||index&&rows[0].version===row.version&&!rows[0].text.endsWith('\n')||
                index+1<count&&!raw.endsWith('\n')||[...raw].length>512||/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(raw.replace(/\r?\n$/u,'')))
                throw new Error('Select complete lines (up to 512 characters each).');
            if(criteria.includes(sourceId)){
                const note=documentNote.exec(raw),owner=Number(note?.[2]);
                if(!note||note[1]==='evidence'||!taskIds.includes(owner)||owner>=sourceId)
                    throw new Error('Select only constraints and acceptance criteria for selected earlier tasks.');
                const text=raw.replace(/^(@(?:accept|constraint) +#)\d+/u,(_,prefix)=>prefix+(ids.indexOf(owner)+1));
                parts.push({index:parts.length,version:1,text});
                continue;
            }
            const marker=/^ *[-*] \[ \] +(?:P([0-3]) +)?(\S[^\r\n]*)\r?\n?$/u.exec(raw);
            if(!marker)throw new Error('Select unchecked task lines.');
            // Remap only the dependency header. The normal document parser validates the new graph.
            const text=raw.replace(/^( *[-*] \[ \] +(?:P[0-3] +)?after:)(\S+)/u,(_,prefix,refs)=>{
                if(!/^#[1-9]\d*(?:,#[1-9]\d*)*$/u.test(refs))throw new Error('Invalid archived dependencies.');
                return prefix+refs.split(',').map(ref=>{
                    const parent=ids.indexOf(Number(ref.slice(1)));
                    if(parent<0)throw new Error(`Select prerequisite ${ref} with #${sourceId}.`);
                    return `#${parent+1}`;
                }).join(',');
            });
            const task={id:parts.length+1,priority:Number(marker[1]??2)};
            parts.push({index:parts.length,version:1,text,task});
        }
        await indexDocumentLinks(record,sessions,parts,revision);
        const digest=await documentDigest(parts.map(row=>row.text).join(''));
        guard();
        for(const {index,text} of parts){
            if(!confirmFork(`Copy v${version} #${ids[index]} as #${index+1} (${index+1}/${parts.length}) into a new paused session? Untrusted text only. Prior execution unknown. Only selected tasks and criteria are copied. No evidence, results or approvals. Review before sending.\n\n${text}`))return 'Task migration cancelled.';
            guard();
        }
        const next={objective:'Local document',done:false,webDocument:{version:1,count:parts.length,taskCount:taskIds.length,digest,instance:crypto.randomUUID()}};
        const target=await sessions.create(workspaceId,'Migrated task','',{goal:next,goalRows:parts,source:{id,revision,archive}});
        if(isCurrent())await openFork(target.id);
        return 'Migrated task saved and paused in a new session. Execution history unknown. No authorization copied.';
    }finally{writingDocument.delete(record);}
}

async function restoreArchive(record,{sessions,tasks,pickVolumes,isCurrent},command){
    const {id,workspaceId}=record,cleanup=command==='restore-doc --cleanup';
    function guard(){
        if((!cleanup&&command!=='restore-doc --readonly')||record.goal||record.status!=='idle'||record.journal||record.pendingMessages?.length||
            record.workspaceId!==workspaceId||isTemporaryWorkspace(workspaceId)||tasks.runningId||!isCurrent())
            throw new Error('Use /goal restore-doc --readonly or --cleanup in an idle persistent session without a goal.');
    }
    guard();
    writingDocument.add(record);
    try{
        const files=cleanup?null:await pickVolumes();
        if(!cleanup&&!files.length)return 'Archive import cancelled.';
        // Keep the picker in the click gesture; only pin the import after local writes.
        guard();
        if(sessions.flush){await sessions.flush(id);guard();}
        const revision=record.revision;
        return await sessions.store.withGoalImport(id,revision,async archive=>{
            if(cleanup)return 'Unpublished managed archive staging cleared.';
            let staged=false;
            try{
                const head=await verifyVolumes(files,async rows=>{
                    guard();
                    await sessions.store.stageGoal(id,archive,revision,rows);
                    staged=true;
                });
                guard();
                if(record.revision!==revision)throw new Error('Session changed during import.');
                const next={objective:'Read-only archive',done:false,webDocument:{...head,archive}};
                await checkpoint(record,sessions,next,{archive,revision});
                return archiveStatus(head);
            }catch(error){
                if(staged)await sessions.store.discardGoal(id,archive);
                throw error;
            }
        });
    }finally{writingDocument.delete(record);}
}

// Persist the attempt before admission. Never infer permission to run from saved state.
export async function goalCommand(record,arg,{tasks,sessions,fileScope,download,pickVolumes,isCurrent,confirmFork,openFork,blocked=false,promote=false}){
    // Promoted text is always literal, even if the previous task was "clear" or "verify ...".
    const command=promote?null:arg;
    const saved=record.goal;
    const page=command?.match(/^(history|requirements)(?: --after (0|[1-9]\d*))?$/u);
    if(writingDocument.has(record))throw new Error('Wait for the goal document save.');
    if(command?.startsWith('restore-doc')){
        if(blocked)throw new Error('Wait for the current operation.');
        return restoreArchive(record,{sessions,tasks,pickVolumes,isCurrent},command);
    }
    if(command?.startsWith('verify-backup')){
        if(command!=='verify-backup'||blocked||tasks.runningId)throw new Error('Use /goal verify-backup while idle.');
        return verifyVolumes(await pickVolumes());
    }
    // A queued composer autosave advances this tab's session revision. Drain it before
    // pinning a document read, never by retrying a failed read or a model dispatch.
    const paused=command?.startsWith('--paused');
    const body=paused?command.slice(8).trim():arg;
    const creating=paused&&size(body)>8192&&!/^(?:budget|auto|verify)(?:\s|$)/u.test(body);
    if((saved?.webDocument||creating)&&sessions?.flush){
        const {id,workspaceId,draft}=record;
        const guard=saved?.webDocument&&!saved.webDocument.archive&&command?.startsWith('send-doc ')
            ?tasks.documentGuard(record):null;
        writingDocument.add(record);
        try{
            await sessions.flush(id);
            if(record.id!==id||record.workspaceId!==workspaceId||record.goal!==saved||record.draft!==draft||isCurrent&&!isCurrent())
                throw new Error('Document or draft changed while saving. Review before retrying.');
            guard?.(saved);
        }finally{writingDocument.delete(record);}
    }
    if(saved?.webDocument){
        const {count,version,taskCount=0}=saved.webDocument;
        if(!Number.isSafeInteger(taskCount)||taskCount<0||taskCount>count||!Number.isSafeInteger(count)||!Number.isSafeInteger(version)||version<1||version>count)
            throw new Error('Invalid document head.');
        if(saved.webDocument.archive){
            if(command?.startsWith('fork-doc'))return forkArchive(record,{sessions,tasks,isCurrent,confirmFork,openFork,blocked},command);
            if(page)return documentPage(record,sessions,page[1],Number(page[2]??0),undefined,saved.webDocument.archive);
            if(['','status','progress'].includes(command))return archiveStatus(saved.webDocument);
            if(command!=='clear')throw new Error('Archive is read-only. Use /goal history or /goal clear.');
        }
        const attempts=command?.match(/^review --attempts(?: v([1-9]\d*) --before ([1-9]\d*))?$/u);
        if(attempts)return attemptPage(record,sessions,attempts);
        const ready=command?.match(/^tasks --(ready|resumable)(?: v([1-9]\d*) P([0-3]) --after (0|[1-9]\d*))?$/u);
        if(ready){
            const [,mode,pinned,priority,start]=ready;
            if(pinned&&Number(pinned)!==version)throw new Error(`Document version changed. Restart /goal tasks --${mode}.`);
            return documentPage(record,sessions,'tasks',Number(start??0),{mode,priority:Number(priority??0)});
        }
        if(command?.startsWith('review --resume '))return runDocumentChecks(record,sessions,tasks,command,fileScope,true);
        const localPage=page??command?.match(/^(tasks|review)(?: --after (0|[1-9]\d*))?$/u);
        if(localPage)return documentPage(record,sessions,localPage[1],Number(localPage[2]??0));
        if(['','status','progress'].includes(command))return `Paused local document v${version} · ${count} segments · ${taskCount} draft tasks. Local plaintext export: /goal backup-doc v${version} --plaintext. Verify all volumes locally: /goal verify-backup. Check /goal review --attempts before retrying. Find fresh ready tasks with /goal tasks --resumable. Preview locally with /goal review --resume v${version} and the same task lines. Replace --run with --resume to send only never-attempted tasks. Use /goal send-doc v${version} #TASK --current for one reviewed task or /goal send-doc --run v${version} --current --accept-files with one #TASK [--context #ENTRY,...] SHA256 path per line (1..8 tasks, may incur charges).`;
        if(blocked||tasks.runningId||record.pendingMessages?.length||record.journal||saved.done||
            Object.keys(saved).some(key=>!['objective','done','webDocument'].includes(key)))throw new Error('Cannot change this goal document.');
        if(command==='clear'){
            await checkpoint(record,sessions,null);
            return 'Goal cleared';
        }
        if(command?.startsWith('backup-doc'))return backupDocument(record,sessions,command,download);
        const send=command?.match(/^send-doc v([1-9]\d*) #([1-9]\d*)(?: --context (#[1-9]\d*(?:,#[1-9]\d*){0,7}))? --current(?: --accept-files\r?\n([\s\S]+))?$/u);
        if(send){
            const [,versionText,taskText,context,files]=send;
            return sendDocumentTask(record,sessions,tasks,{expected:Number(versionText),id:Number(taskText),context,files},fileScope);
        }
        if(command?.startsWith('send-doc --run ')||command?.startsWith('send-doc --resume '))return runDocumentChecks(record,sessions,tasks,command,fileScope,true);
        if(command?.startsWith('check-doc --run ')||command?.startsWith('check-doc --resume '))return runDocumentChecks(record,sessions,tasks,command,fileScope);
        if(command?.startsWith('check-doc '))return checkDocument(record,sessions,tasks,command,fileScope);
        // A reviewed draft may contain absolute task references. Never rebase them implicitly.
        if(/^append-doc\s+--at(?:\s|$)/u.test(command)){
            const draft=/^append-doc --at v([1-9]\d*)(:[a-f0-9]{64})?\s+([\s\S]+)$/u.exec(command);
            if(!draft)throw new Error('Expected /goal append-doc --at vVERSION TEXT.');
            if(draft[1]!==String(version))throw new Error(`Document version changed. Review /goal requirements and task references before using v${version}.`);
            if(draft[2]){
                const {revision,id,workspaceId}=record;
                const pin=await amendmentPin(record);
                if(pin!==`v${draft[1]}${draft[2]}`)throw new Error('Document identity changed. Review the current goal and prepare a new draft.');
                if(record.goal!==saved||record.revision!==revision||record.id!==id||record.workspaceId!==workspaceId||writingDocument.has(record)||tasks.runningId||record.pendingMessages?.length||record.journal)
                    throw new Error('Document changed during draft review.');
            }
            return saveDocument(record,sessions,draft[3].trim(),saved.webDocument);
        }
        if(command?.startsWith('append-doc '))return saveDocument(record,sessions,command.slice(11).trim(),saved.webDocument);
        throw new Error('Paused document only. Use /goal append-doc TEXT or /goal requirements. Execution unavailable.');
    }
    if(page)return saved?versionHistory(saved,page[1],Number(page[2]??0)):status(record,{tasks,sessions},page[1]);
    const detail=command?.match(/^(tasks|review)(?: --after (0|[1-9]\d*))?$/u);
    if(detail)return status(record,{tasks,sessions},detail[1],Number(detail[2]??0));
    if(['','status','progress'].includes(command))return status(record,{tasks,sessions},command);
    if(command!==null&&/^(?:tasks|progress|review|send-doc|check-doc|backup-doc|fork-doc|append-doc|requirements|history|archive|plan|evidence)(?:\s|$)/u.test(command))
        throw new Error('This goal operation requires the native console.');
    if(command!==null&&(/^draft(?:\s|$)/u.test(command)||/^(?:current|status|resume|pause|clear|done)\s/u.test(command)))
        throw new Error('Unexpected goal arguments or draft operation; check the native console.');
    if(command==='pause'){
        if(!tasks.goalRunning(record.id))return 'No goal running';
        tasks.cancel(record.id,{pause:true});
        return 'Goal paused. Review the checkpoint before /goal resume.';
    }
    if(paused&&(!/^--paused\s/u.test(command)||!body||body.startsWith('--')))
        throw new Error('Usage: /goal --paused TEXT');
    const running=tasks.runningId&&promote&&arg===''?tasks.goalCandidate(record):null;
    const append=command!==null&&/^append(?:\s|$)/u.test(command);
    const live=append&&tasks.runningId===record.id&&tasks.liveGoal?.(record);
    // A live amendment can revoke an outstanding approval, never an idle recovery journal.
    if(blocked||record.pendingMessages?.length||!running&&!live&&(tasks.runningId||record.journal))
        throw new Error('Finish the task and resolve queued work or recovery first.');
    const savedTasks=saved?browserTasks(saved):[];
    let next,dispatch=false;
    if(command==='clear')next=null;
    else if(append){
        if(!saved||saved.done||saved.plan)throw new Error('Expected an open goal without checks. For documents use the native console.');
        const versions=amendments(saved);
        const text=command.slice(6).trim();
        if(!text)throw new Error('Usage: /goal append TEXT');
        const suffix=`\n\n+ ${text}`;
        if(versions.length&&saved.objective.slice(versions.at(-1).end)===suffix)return 'Already appended; no changes.';
        next=extend(saved,text);
        if(live){
            const original=live.extension?.original??saved;
            tasks.freezeGoal(record,live);
            const write=checkpoint(record,sessions,next,undefined,{kind:'goal_amended',turnId:live.turnId});
            live.appendWrite=write.then(()=>{live.extension={original,updated:next};live.appendWrite=null;},()=>{live.appendFailed=true;});
            await write;
            return 'Saved for the next run. Unstarted actions and pending approvals revoked. Already started work may finish. Review /goal before /goal resume.';
        }
    }
    else if(command&&/^edit(?:\s|$)/u.test(command)){
        if(!saved||saved.done||saved.plan)throw new Error('Only open goals without verification checks can be edited.');
        const progress=saved.progress;
        if(amendments(saved).length||savedTasks.length||progress?.evidence?.length||progress?.review?.length||progress?.recent?.length)
            throw new Error('Editing would discard goal history or work. Use /goal append to extend the goal.');
        next=create(command.slice(4).trim());
        if(saved.observed)next.observed=saved.observed;
    }
    else if(command==='done')throw new Error('Goals finish automatically after verification. Use /goal clear to discard.');
    else{
        if(command==='resume'){
            if(!saved||saved.done)throw new Error('No open goal.');
            next=create(saved.objective,saved.plan,saved.turns);
            if(saved.webGoalId)next.webGoalId=saved.webGoalId;
            if(saved.observed)next.observed=saved.observed;
            const versions=amendments(saved);
            if(versions.length)next.amendments=versions;
            // The browser's rolling work window is independent of checklist creation.
            if(savedTasks.length||saved.progress&&(versions.length||Array.isArray(saved.progress.recent)))
                next.progress={...saved.progress,status:'stopped',detail:'Resuming'};
        }else{
            if(saved&&!saved.done)throw new Error('Open goal exists; use /goal resume or clear.');
            if(promote){
                const history=running?[{role:'user',content:running.text}]:record.history;
                next=create(arg||currentObjective(history,sessions.Agent),null,0);
                if(running)next.halt='No model boundary yet. Use /goal resume to continue.';
            }else if(creating){
                return saveDocument(record,sessions,body);
            }else next=parseGoal(body);
        }
        if(paused)next.halt='Goal saved and paused. Review /goal requirements before /goal resume.';
        else{
            if(next.plan)next.attempt=crypto.randomUUID();
            dispatch=!running;
        }
    }
    const event=append||command==='resume'?{turnId:crypto.randomUUID(),kind:append?'goal_amended':'goal_resumed'}:null;
    await checkpoint(record,sessions,next,undefined,event);
    if(running){
        running.commit(prompt(next,sessions.Agent));
        return 'Current task saved as an open goal. Use /goal resume to continue later.';
    }
    if(paused)return next.halt;
    if(!dispatch)return !next?'Goal cleared':'Goal updated. Use /goal resume to start.';
    await tasks.send(record,prompt(next,sessions.Agent),[],null,null,next.plan,{goal:true,...(event?{turnId:event.turnId}:{})});
    return null;
}
