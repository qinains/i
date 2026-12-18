// Offline only. Never infer a bill from token counts, request duration or quota.
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
import {compareProfiles} from './eval_lean_summary.mjs';

function key({model,profile,task,repeat}) {
    if (![model,profile,task].every(x=>typeof x==='string' && x.length) ||
        !Number.isSafeInteger(repeat) || repeat<1) throw Error('invalid run identity');
    return JSON.stringify([model,profile,task,repeat]);
}

export function reconcile(bytes,invoice) {
    const digest=createHash('sha256').update(bytes).digest('hex');
    if (invoice.report_sha256!==digest) throw Error('invoice does not match this report');
    const {version,arms,results,scheduled_runs:count,models,tasks,repeats}=JSON.parse(bytes);
    if (version!==2 || !Array.isArray(arms) || ![2,3].includes(arms.length) ||
        !arms.every(a=>typeof a==='string' && !Object.hasOwn(Object.prototype,a)) ||
        ![arms,models,tasks].every(a=>Array.isArray(a) && a.length && new Set(a).size===a.length) ||
        !Number.isSafeInteger(repeats) || repeats<1 ||
        count!==arms.length*models.length*tasks.length*repeats ||
        !Array.isArray(results) || results.length!==count) throw Error('incomplete or invalid schedule');
    if (!Array.isArray(invoice.runs) || invoice.runs.length!==count)
        throw Error('need exactly one net amount per scheduled run');
    const due=new Map();
    let total=0;
    for (const row of invoice.runs) {
        const id=key(row), amount=row.net_usd_micros;
        if (due.has(id)) throw Error('duplicate invoice row');
        if (!Number.isSafeInteger(amount) || amount<0 || !Number.isSafeInteger(total+amount))
            throw Error('invalid net USD micros');
        due.set(id,amount);
        total+=amount;
    }
    if (total!==invoice.total_usd_micros) throw Error('invoice total mismatch');
    const matched=results.map(row=>{
        const id=key(row);
        if (!due.has(id) || !models.includes(row.model) || !tasks.includes(row.task) ||
            !arms.includes(row.profile) || row.repeat>repeats) throw Error('unmatched or duplicate run');
        const billed_usd=due.get(id)/1e6;
        due.delete(id);
        if (row.billed_usd!=null && row.billed_usd!==billed_usd) throw Error('existing bill conflicts');
        return {...row,billed_usd};
    });
    return {report_sha256:digest,total_usd_micros:total,summary:compareProfiles(matched,arms,count),
        byModel:Object.fromEntries(models.map(model=>[model,compareProfiles(
            matched.filter(r=>r.model===model),arms,count/models.length)]))};
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href===import.meta.url) {
    if (process.argv.length!==4) throw Error('usage: node scripts/reconcile_lean.mjs REPORT.json INVOICE.json');
    console.log(JSON.stringify(reconcile(readFileSync(process.argv[2]),JSON.parse(readFileSync(process.argv[3]))),null,2));
}
