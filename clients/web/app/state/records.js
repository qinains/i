import {validateInbox} from '../event-inbox.js';

// Match the protocol's legacy rule before stripping message metadata:
// an absent flag is allowed, but a malformed flag is not an explicit false.
const clearFlag=(row,key)=>!Object.hasOwn(row,key)||row[key]===false;
export const requiresPrivacy=row=>!clearFlag(row,'_i_private_context_used');
export const unrestrictedSource=row=>!requiresPrivacy(row)&&clearFlag(row,'_i_shared_input');

// Recovery and attachment budgets must be resolved at startup, not on click.
export function canDeferSession(row){
    return row.status==='idle'&&!row.journal&&!row.admission&&!row.pendingMessages?.length&&
        !row.composerBlocks?.length&&!row.draft&&!!row.titleSource;
}
export function validateSession(record){
    if(!record || typeof record.id!=='string' || typeof record.workspaceId!=='string' || typeof record.name!=='string'
        || typeof record.connectionId!=='string' || typeof record.connectionIdentity!=='string' || typeof record.draft!=='string'
        || !Number.isSafeInteger(record.revision)||record.revision<0 || !Array.isArray(record.history)||!Array.isArray(record.transcript)
        || record.transcript.some(line=>!line || !['system','assistant','analysis','reasoning','user','error','tool','tool_result','success'].includes(line.type)||typeof line.text!=='string'||(line.pending!=null&&typeof line.pending!=='boolean')||(line.expanded!=null&&typeof line.expanded!=='boolean')
            ||(line.calls!=null&&(!Array.isArray(line.calls)||line.type!=='tool'||line.calls.length>64
                ||line.calls.some(call=>typeof call?.id!=='string'||typeof call.label!=='string'||typeof call.arguments!=='string'
                    ||(call.diff!=null&&(!Array.isArray(call.diff.rows)||call.diff.rows.some(row=>!row||typeof row.kind!=='string')))))))
        || (record.mode!=null&&!['ask','auto'].includes(record.mode))
        || (record.titleSource!=null&&!['default','first','compact','manual'].includes(record.titleSource))||(record.titleText!=null&&typeof record.titleText!=='string')
        || !['idle','running','approval','interrupted'].includes(record.status))throw new Error('Invalid saved session.');
    validatePending(record);validateInbox(record);return record;
}
export function interruptToolViews(record){
    if(!Array.isArray(record.transcript))return;
    for(const line of record.transcript)for(const call of line.calls??[]){
        if(call.pending){call.pending=false;call.interrupted=true;}
    }
}
import {validatePending} from '../pending.js';

// Read-time annotation only: never replace raw backup data with a derived verdict.
export const invalidProof=Symbol('missing goal acceptance evidence');
export function acceptanceEvidence(rows,id,version,start){
    const count=rows.length;
    if(!count||count>8)return false;
    const group=count>1?` · Group v${version}: ${count}/${count} matched`:'';
    return rows.every((row,i)=>{
        const review=row?.review;
        const suffix=group+(i===0?` · #${id} accepted v${version}`:'');
        return row?.index===start+i&&row.version===version&&review?.id===id&&review.kind==='file'&&
            review.result==='match'&&typeof review.body==='string'&&review.body.endsWith(suffix)&&
            /^.+ · expected ([a-f0-9]{64}) · observed \1 · \d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/u.test(review.body.slice(0,review.body.length-suffix.length))&&
            row.text===`#${id} SHA-256 match: ${review.body}`;
    });
}

// A dependency must have been accepted in a later, already committed version.
export function acceptedParent(row,id,version){
    const accepted=row?.accepted;
    return row?.index===id-1&&!row[invalidProof]&&row.task?.id===id&&accepted?.id===id&&
        Number.isSafeInteger(row.version)&&row.version>0&&Number.isSafeInteger(accepted.version)&&
        Number.isSafeInteger(version)&&accepted.version>row.version&&accepted.version<=version;
}

// Older independent tasks omit after. An explicit malformed value is not independence.
export function documentParents({id,after=[]}){
    return Array.isArray(after)&&after.length<=16&&new Set(after).size===after.length&&
        after.every(parent=>Number.isSafeInteger(parent)&&parent>0&&parent<id)?after:null;
}
