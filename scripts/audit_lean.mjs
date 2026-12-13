import {lstatSync,readFileSync,realpathSync} from 'node:fs';
import {basename,dirname,join,resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {readTaskUsage,cacheObservation,reportSummary} from './eval_lean_summary.mjs';

const count=value=>Number.isSafeInteger(value)&&value>=0?value:null;
const sum=values=>values.reduce((total,value)=>total+value,0);
const comparable=['native_http_body','chatgpt_worker_http_body','browser_http_body','host_before_plugin'];
const sections=['system','current_input','history','tool_schema','tool_output'];
const hostKinds=['cancelled','step_limit','request_limit','worker_attempt_limit','context_limit',
    'cost_limit','cost_incomplete','verification_failed','approval_denied','policy_denied',
    'missing_input','tool_failure','tool_timed_out','before_model_submission','model_submission_unknown',
    'provider_http_error','provider_invalid_response','shutdown_incomplete','other'];
const modelKinds=['missing_input','permission','tool_failure','verification','other'];
const median=values=>{
    if(!values.length)return null;
    const sorted=[...values].sort((a,b)=>a-b),middle=Math.floor(sorted.length/2);
    return sorted.length%2?sorted[middle]:(sorted[middle-1]+sorted[middle])/2;
};

function metrics(reports) {
    const repeated=reports.map(report=>count(report.timing?.tool?.repeated_read_patterns)).filter(value=>value!==null);
    const byStage={};
    for(const stage of comparable) {
        const field=stage==='host_before_plugin'?'host_projection_samples':'http_body_samples';
        const requests=reports.flatMap(report=>(Array.isArray(report.timing?.request_composition?.[field])
            ?report.timing.request_composition[field].slice(0,32):[])
            .filter(sample=>sample?.stage===stage && count(sample?.request)>0 && count(sample?.data?.body_bytes)>0));
        if(!requests.length)continue;
        const first=requests.filter(row=>row.request===1);
        const followup=requests.filter(row=>row.request>1);
        const segment=rows=>({samples:rows.length,body_bytes_median:median(rows.map(row=>row.data.body_bytes)),
            section_bytes_median:Object.fromEntries(sections.map(name=>[name,median(rows.map(row=>row.data.section_json_bytes?.[name])
                .filter(value=>count(value)!==null))]))});
        byStage[stage]={first:segment(first),followup:segment(followup),
            compared_prefix_items_median:median(followup.map(row=>row.data.compared_prefix_items).filter(value=>count(value)!==null)),
            prefix_scan_capped:followup.filter(row=>row.data.prefix_scan_capped===true).length,
            ...Object.fromEntries(['system','tool_schema'].map(name=>[name+'_comparisons',{
                unchanged:followup.filter(row=>row.data[name+'_unchanged']===true).length,
                changed:followup.filter(row=>row.data[name+'_unchanged']===false).length,
            }]))};
    }
    const blockerReports=reports.map(report=>report.blockers).filter(blockers=>
        blockers && typeof blockers==='object' && !Array.isArray(blockers));
    const blockerCounts=(source,names)=>Object.fromEntries(names.map(kind=>[
        kind,sum(blockerReports.map(report=>count(report[source]?.[kind])??0)),
    ]).filter(([,count])=>count>0));
    const terminal=Object.fromEntries(hostKinds.map(kind=>[
        kind,blockerReports.filter(report=>report.terminal===kind).length,
    ]).filter(([,count])=>count>0));
    return {metered_runs:reports.length,repeat_read_runs_observed:repeated.length,
        repeat_read_count:repeated.length?sum(repeated):null,request_body_stages:byStage,
        blockers:{observed_reports:blockerReports.length,
            host:blockerCounts('host',hostKinds),model:blockerCounts('model',modelKinds),terminal}};
}

export function auditResults(report, load) {
    const groups=new Map(), valid=[];
    for(const row of report.results) {
        const key=JSON.stringify([row.model,row.task,row.profile]);
        if(!groups.has(key))groups.set(key,{model:row.model,task:row.task,profile:row.profile,runs:0,correct:0,reports:[]});
        const group=groups.get(key);
        group.runs++;
        if(row.correct===true)group.correct++;
        const task=load(row.task_report);
        const usage=readTaskUsage(task,row.model);
        if(usage)group.reports.push(task);
        valid.push({...row,usage,cache_observation:cacheObservation(usage)});
    }
    const paired=report.arms?.length===2;
    return {version:1,suite:report.suite,groups:[...groups.values()].map(({reports,...group})=>({...group,...metrics(reports)})),
        comparison:paired?reportSummary(valid,report.arms):null,
        by_task:paired?Object.fromEntries([...new Set(valid.map(row=>row.task))].map(task=>[
            task,reportSummary(valid.filter(row=>row.task===task),report.arms),
        ])):null};
}

function readJson(path) {
    const stat=lstatSync(path);
    if(!stat.isFile()||stat.size>8*1024*1024)throw new Error('Expected a regular report of at most 8 MiB');
    return JSON.parse(readFileSync(path,'utf8'));
}

export function reportLoader(directory) {
    const root=realpathSync(directory);
    return name=>{
        if(typeof name!=='string'||!name.endsWith('.task-report.json')||basename(name)!==name||/[\\:\u0000]/u.test(name))return null;
        try{return readJson(join(root,name));}catch{return null;}
    };
}

function auditFile(path) {
    const report=readJson(path);
    if(report.version===2&&Array.isArray(report.results))return auditResults(report,reportLoader(dirname(path)));
    const usage=readTaskUsage(report,report.model);
    if(!usage)throw new Error('Expected a Lean A/B or native task report');
    return {version:1,model:report.model,usage,cache_observation:cacheObservation(usage),...metrics([report])};
}

if(process.argv[1]&&import.meta.url===pathToFileURL(resolve(process.argv[1])).href) {
    const paths=process.argv.slice(2);
    if(!paths.length||paths.length>32)throw new Error('Usage: node scripts/audit_lean.mjs REPORT.json [REPORT.json ...]');
    const output=paths.map(path=>auditFile(resolve(path)));
    console.log(JSON.stringify(output.length===1?output[0]:output,null,2));
}
