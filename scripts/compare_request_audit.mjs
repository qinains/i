import {readFile,stat} from 'node:fs/promises';
import {pathToFileURL} from 'node:url';

const count=value=>Number.isSafeInteger(value)&&value>=0?value:null;
const phases=new Set(['system','tools','history','append_only','history_shortened','scan_capped']);
function normalize(report){
    if(!report||typeof report!=='object')throw new Error('Expected a recorded task report.');
    const requests=report.usage?.resources,tool=report.timing?.tool;
    const composition=report.timing?.request_composition;
    const recorded=composition?.http_body_samples??report.audit;
    if(!Array.isArray(recorded))throw new Error('No request audit samples in the report.');
    return {
        requests:count(requests?.requests),
        summary:count(requests?.summary?.requests),
        tools:count(tool?.calls??report.tool_calls),
        context:{
            state:['within_budget','fold_threshold','hard_limit','unknown'].includes(report.context_estimate?.state)?report.context_estimate.state:null,
            estimated_input_tokens:count(report.context_estimate?.estimated_input_tokens),
            window:count(report.context_estimate?.window),
            fits:typeof report.context_estimate?.fits==='boolean'?report.context_estimate.fits:null
        },
        folds:{
            batches:count(report.timing?.folding?.tool_batches),
            replies:count(report.timing?.folding?.older_replies),
            inputs:count(report.timing?.older_inputs_folded)
        },
        samples:recorded.slice(0,256).map(sample=>{
            const data=sample?.data;
            return {kind:sample?.kind==='summary'?'summary':'model',
                body_bytes:count(data?.body_bytes),items:count(data?.input_items),prefix_items:count(data?.compared_prefix_items),
                prefix_scan_capped:data?.prefix_scan_capped===true,
                first_changed_item:count(data?.first_changed_item),
                image_changed:typeof data?.image_changed==='boolean'?data.image_changed:null,
                first_change:phases.has(data?.first_change)?data.first_change:null};
        })
    };
}
export function compareRecordedAudits(before,after){
    if(Array.isArray(before?.runs)||Array.isArray(after?.runs)){
        function indexed(report){
            if(!Array.isArray(report?.runs)||report.runs.length>64)throw new Error('Expected paired browser audit runs.');
            const runs=new Map();
            for(const run of report.runs){
                if(typeof run.model!=='string'||!run.model.trim()||run.model.length>128||runs.has(run.model))
                    throw new Error('Browser audit runs must have unique model labels.');
                runs.set(run.model,run);
            }
            return runs;
        }
        const baseline=indexed(before),candidate=indexed(after);
        if(baseline.size!==candidate.size||[...baseline.keys()].some(key=>!candidate.has(key)))
            throw new Error('Browser reports must contain the same models.');
        return {version:1,runs:[...baseline].map(([model,run])=>({model,comparison:compareRecordedAudits(run,candidate.get(model))}))};
    }
    const baseline=normalize(before),candidate=normalize(after);
    const delta=Object.fromEntries(['requests','summary','tools'].map(key=>[key,
        candidate[key]===null||baseline[key]===null?null:candidate[key]-baseline[key]]));
    const first=baseline.samples.findIndex((row,index)=>JSON.stringify(row)!==JSON.stringify(candidate.samples[index]));
    return {version:1,baseline,candidate,delta,
        first_different_sample:first>=0?first+1:baseline.samples.length===candidate.samples.length?null:baseline.samples.length+1};
}
async function load(path){
    const meta=await stat(path);
    if(!meta.isFile()||meta.size>4*1024*1024)throw new Error('Expected a local report of at most 4 MiB.');
    return JSON.parse(await readFile(path,'utf8'));
}
if(process.argv[1]&&import.meta.url===pathToFileURL(process.argv[1]).href){
    try{
        if(process.argv.length!==4)throw new Error('Usage: node scripts/compare_request_audit.mjs BASELINE.json CANDIDATE.json');
        const [before,after]=await Promise.all(process.argv.slice(2).map(load));
        process.stdout.write(JSON.stringify(compareRecordedAudits(before,after),null,2)+'\n');
    }catch(error){process.stderr.write(error instanceof SyntaxError?'Invalid local report JSON.\n':String(error.message)+'\n');process.exitCode=1;}
}
