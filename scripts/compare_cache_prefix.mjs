import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';

const isCount=value=>Number.isSafeInteger(value)&&value>=0;
const isCost=value=>Number.isFinite(value)&&value>=0;

export function tally(rows){
    const pairs=rows.filter(({tokens,cache_paired})=>cache_paired===true&&isCount(tokens?.input)&&tokens.input>0&&
        isCount(tokens.cached)&&tokens.cached<=tokens.input);
    const priced=rows.filter(row=>isCost(row.reference_usd));
    const recorded=priced.length?priced.reduce((sum,row)=>sum+row.reference_usd,0):null;
    const input=pairs.reduce((sum,row)=>sum+row.tokens.input,0);
    const cached=pairs.reduce((sum,row)=>sum+row.tokens.cached,0);
    return {
        runs:rows.length,cache_paired_runs:pairs.length,priced_runs:priced.length,
        cache_paired_input:input||null,cached_input:pairs.length?cached:null,
        cache_hit_ratio:input?cached/input:null,
        recorded_reference_usd:recorded,
        reference_usd:priced.length===rows.length?recorded:null,
    };
}

function arm(report,mode){
    if(!report||typeof report.model!=='string'||!Array.isArray(report.runs)||
        (report.session_mode!=null&&report.session_mode!==mode)||
        !Number.isSafeInteger(report.max_model_requests)||report.max_model_requests<2||
        report.runs.length>report.max_model_requests||
        report.runs.some((row,index)=>!row||row.phase!==(mode==='same_session'?
            (index===0?'initial':`continuation_${index}`):(index===0?'cold_candidate':`warm_candidate_${index}`)))){
        throw new Error(`Invalid cache benchmark report for ${mode}.`);
    }
    return report;
}

function rateKey(rate){
    if(!rate||![rate.input,rate.cached,rate.output].every(isCost))return null;
    return JSON.stringify([rate.input,rate.cached,rate.output]);
}

export function compare(freshReport,sameReport){
    const fresh=arm(freshReport,'fresh_session_per_request'),same=arm(sameReport,'same_session');
    const window=Math.min(fresh.max_model_requests,same.max_model_requests)-1;
    const stats=report=>({
        model:report.model,binary:report.binary??null,shared_prefix_sha256:report.shared_prefix_sha256??null,
        connection_worker_sha256:report.connection_worker_sha256??null,
        initial:tally(report.runs.slice(0,1)),continuation:tally(report.runs.slice(1,window+1)),full_report:tally(report.runs),
        failures:report.runs.filter(row=>row.status!=='passed').map(row=>({
            phase:row.phase,status:row.status,failure_stage:row.failure_stage??null,failure_kind:row.failure_kind??null,
            diagnostic_phase:row.diagnostic_phase??null,
            worker_exit:row.worker_exit??null,
            worker_io_kind:row.worker_io_kind??null,
        })),
    });
    const a=stats(fresh),b=stats(same),reasons=[];
    if(fresh.model!==same.model)reasons.push('different_model');
    if(!fresh.binary||fresh.binary!==same.binary)reasons.push('different_or_unrecorded_build');
    if(!/^[a-f0-9]{64}$/u.test(fresh.connection_worker_sha256??'')||
        fresh.connection_worker_sha256!==same.connection_worker_sha256)
        reasons.push('different_or_unrecorded_worker');
    if(!isCount(fresh.shared_prefix_bytes)||fresh.shared_prefix_bytes!==same.shared_prefix_bytes)
        reasons.push('different_or_unrecorded_prefix_size');
    for(const [tag,report] of [['fresh',fresh],['same',same]]){
        if(report.runs.length<window+1||!report.runs.slice(0,window+1).every(row=>row.status==='passed'))
            reasons.push(`${tag}_window_incomplete`);
    }
    const rate=rateKey(fresh.reference_rate_usd_per_million);
    const ratesMatch=rate!==null&&rate===rateKey(same.reference_rate_usd_per_million);
    const coverage=a.continuation.cache_paired_runs===window&&b.continuation.cache_paired_runs===window;
    const priced=a.continuation.priced_runs===window&&b.continuation.priced_runs===window;
    const cacheComparable=reasons.length===0&&coverage;
    const costComparable=reasons.length===0&&ratesMatch&&priced;
    return {
        comparison_kind:'descriptive_not_paired',compared_continuations_per_arm:window,
        comparable_cache_observation:cacheComparable,comparable_reference_cost:costComparable,
        limitations:[...reasons,
            ...(!ratesMatch?['different_or_unrecorded_reference_rates']:[]),
            ...(!coverage?['missing_paired_usage']:[]),...(!priced?['missing_priced_runs']:[])],
        fresh:a,same:b,same_minus_fresh:{
            continuation_cache_hit_ratio:cacheComparable?b.continuation.cache_hit_ratio-a.continuation.cache_hit_ratio:null,
            continuation_reference_usd:costComparable?b.continuation.reference_usd-a.continuation.reference_usd:null,
        },
    };
}

if(process.argv[1]&&pathToFileURL(process.argv[1]).href===import.meta.url){
    const [fresh,same,...extra]=process.argv.slice(2);
    if(!fresh||!same||extra.length){
        console.error('Usage: node scripts/compare_cache_prefix.mjs FRESH_REPORT SAME_SESSION_REPORT');
        process.exitCode=2;
    }else try{
        const read=path=>JSON.parse(readFileSync(path,'utf8'));
        console.log(JSON.stringify(compare(read(fresh),read(same)),null,2));
    }catch(error){
        console.error(error.message);
        process.exitCode=1;
    }
}
