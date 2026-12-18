// Recovery and attachment budgets must be resolved at startup, not on click.
export function canDeferSession(row){
    return row.status==='idle'&&!row.journal&&!row.pendingMessages?.length&&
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
    validatePending(record);return record;
}
export function interruptToolViews(record){
    if(!Array.isArray(record.transcript))return;
    for(const line of record.transcript)for(const call of line.calls??[]){
        if(call.pending){call.pending=false;call.interrupted=true;}
    }
}
import {validatePending} from '../pending.js';
