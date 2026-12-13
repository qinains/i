const count = value => Number.isSafeInteger(value) && value >= 0 ? value : null;
const money = value => Number.isFinite(value) && value >= 0 ? value : null;
const sum = (rows, get) => rows.reduce((acc,row)=>acc+(get(row)??0),0);

export function parseUsage(summary) {
    const fields = summary?.match(/^input (\d+); cached input (\d+); output (\d+)$/u);
    if (!fields) return null;
    const [input,cached,output] = fields.slice(1).map(Number);
    if (![input,cached,output].every(Number.isSafeInteger) || cached > input) return null;
    return {input,cached,output};
}

export function estimateCost(tokens,rates) {
    if (!tokens || !rates) return null;
    return ((tokens.input-tokens.cached)*rates.input + tokens.cached*rates.cached + tokens.output*rates.output)/1e6;
}

export function readTaskUsage(report, model) {
    if (report?.version !== 1 || report.model !== model || !['completed','failed'].includes(report.status)) return null;
    const data=report.usage;
    const resources=data?.resources;
    const responses=count(data?.responses), requests=count(resources?.requests);
    if (responses===null || requests===null || responses>requests) return null;
    const fields={};
    for (const name of ['input','cached_input','output']) {
        const reported=count(data[name]?.reported_responses);
        const tokens=count(data[name]?.tokens);
        if (reported===null || reported>responses || (reported===0 && data[name]?.tokens!==null)) return null;
        fields[name]={tokens:reported>0?tokens:null,reported_responses:reported};
    }
    const paired=count(data.cache_hit?.paired_responses);
    if (paired===null || paired>Math.min(fields.input.reported_responses,fields.cached_input.reported_responses)) return null;
    const input=count(data.cache_hit?.input_tokens), cached=count(data.cache_hit?.cached_input_tokens);
    const cache_hit=paired>0 && input>0 && cached!==null && cached<=input
        ? {input,cached,paired_responses:paired} : {input:null,cached:null,paired_responses:paired};
    const priced=count(resources.priced_responses);
    if (priced===null || priced>Math.min(...Object.values(fields).map(field=>field.reported_responses))) return null;
    const usd=priced>0?money(resources.estimated_usd):null;
    return {requests,responses,...fields,cache_hit,priced_responses:priced,api_equivalent_usd:usd,
        complete_cost:usd!==null && priced===requests};
}

export function cacheObservation(usage) {
    const cached=usage?.cached_input;
    if (cached?.tokens>0) return 'reported_hit';
    if (cached?.tokens===0 && cached.reported_responses>0 && cached.reported_responses===usage.requests) return 'reported_zero';
    return 'unknown';
}

export function reportSummary(results,[baseline,candidate]=['lean-no-paging','lean']) {
    const groups = {};
    for (const profile of [baseline,candidate]) {
        const rows=results.filter(row=>row.profile===profile);
        const meter=rows.filter(row=>row.usage);
        const priced=meter.filter(row=>row.usage.api_equivalent_usd!==null);
        const pairedCache=meter.filter(row=>row.usage.cache_hit.input!==null);
        const cacheInput=sum(pairedCache,row=>row.usage.cache_hit.input);
        const cached=sum(pairedCache,row=>row.usage.cache_hit.cached);
        const timed=rows.filter(row=>Number.isFinite(row.seconds)&&row.seconds>=0);
        groups[profile]={
            success_rate:rows.length?rows.filter(row=>row.correct===true).length/rows.length:null,
            timed_runs:timed.length,total_seconds:timed.length?sum(timed,row=>row.seconds):null,
            runs:rows.length,correct:rows.filter(row=>row.correct===true).length,
            wrong:rows.filter(row=>row.correct===false).length,
            step_limit:rows.filter(row=>row.status==='step_limit').length,
            connection_errors:rows.filter(row=>row.status==='connection_error').length,
            other_errors:rows.filter(row=>row.status==='error').length,
            metered_runs:meter.length,unmetered_runs:rows.length-meter.length,
            observed_requests:sum(meter,row=>row.usage.requests),
            reported_responses:sum(meter,row=>row.usage.responses),
            token_coverage:Object.fromEntries(['input','cached_input','output'].map(name=>{
                const observed=meter.filter(row=>row.usage[name].tokens!==null);
                return [name,{tokens:observed.length?sum(observed,row=>row.usage[name].tokens):null,
                    reported_responses:sum(meter,row=>row.usage[name].reported_responses),
                    responses_with_counted_tokens:sum(observed,row=>row.usage[name].reported_responses)}];
            })),
            cache_hit_ratio:cacheInput>0?cached/cacheInput:null,
            cache_paired_input_tokens:cacheInput>0?cacheInput:null,
            cache_paired_cached_tokens:cacheInput>0?cached:null,
            cache_paired_responses:sum(meter,row=>row.usage.cache_hit.paired_responses),
            priced_runs:priced.length,
            fully_priced_runs:priced.filter(row=>row.usage.complete_cost).length,
            priced_responses:sum(priced,row=>row.usage.priced_responses),
            cache_observations:Object.fromEntries(['reported_zero','reported_hit','unknown'].map(state=>{
                const bucket=rows.filter(row=>row.cache_observation===state);
                const rated=priced.filter(row=>row.cache_observation===state);
                return [state,{runs:bucket.length,correct:bucket.filter(row=>row.correct===true).length,
                    api_equivalent_usd:rated.length?sum(rated,row=>row.usage.api_equivalent_usd):null}];
            })),
            ...(rows.some(row=>row.newly_folded_replies!=null)?{runs_with_folds:rows.filter(row=>row.newly_folded_replies>0).length}:{}),
            recorded_api_equivalent_usd:priced.length?sum(priced,row=>row.usage.api_equivalent_usd):null,
        };
    }
    const pairs = new Map();
    for (const row of results) {
        const key=JSON.stringify([row.model,row.task,row.repeat]);
        const pair=pairs.get(key) ?? {};
        pair[row.profile]=row;
        pairs.set(key,pair);
    }
    const completed=[...pairs.values()].filter(pair=>pair[baseline] && pair[candidate]);
    const bothCorrect=completed.filter(pair=>pair[baseline].correct===true && pair[candidate].correct===true);
    const pricedPairs=bothCorrect.filter(pair=>pair[baseline].usage?.complete_cost && pair[candidate].usage?.complete_cost);
    const baselineUsd=sum(pricedPairs,pair=>pair[baseline].usage.api_equivalent_usd);
    const candidateUsd=sum(pricedPairs,pair=>pair[candidate].usage.api_equivalent_usd);
    return {groups,paired:{
        observed:completed.length,both_correct:bothCorrect.length,both_correct_with_prices:pricedPairs.length,
        ...(results.some(row=>row.newly_folded_replies!=null)?{observed_with_folding:completed.filter(
            pair=>pair[baseline].newly_folded_replies===0&&pair[candidate].newly_folded_replies>0).length}:{}),
        baseline,baseline_usd:pricedPairs.length?baselineUsd:null,candidate,candidate_usd:pricedPairs.length?candidateUsd:null,
        candidate_savings_ratio:baselineUsd>0?1-candidateUsd/baselineUsd:null,
    }};
}
