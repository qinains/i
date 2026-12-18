const count = value => Number.isSafeInteger(value) && value >= 0 ? value : null;
const money = value => Number.isFinite(value) && value >= 0 ? value : null;
const sum = (rows, get) => rows.reduce((acc,row)=>acc+(get(row)??0),0);
const components = ['uncached_input','cached_input','cache_write','output'];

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
    return readUsageSnapshot(report.usage);
}

export function readUsageSnapshot(data) {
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
    if (input!==null && cached!==null && cached>input) return null;
    for (const [field,pairedTokens] of [[fields.input,input],[fields.cached_input,cached]]) {
        if (pairedTokens===null || field.tokens===null) continue;
        if (pairedTokens>field.tokens || (paired===field.reported_responses && pairedTokens!==field.tokens)) return null;
    }
    const cache_hit=paired>0 && input>0 && cached!==null && cached<=input
        ? {input,cached,paired_responses:paired} : {input:null,cached:null,paired_responses:paired};
    const priced=count(resources.priced_responses);
    if (priced===null || priced>Math.min(...Object.values(fields).map(field=>field.reported_responses))) return null;
    const usd=priced>0?money(resources.estimated_usd):null;
    const breakdown=Object.fromEntries(components.map(key=>[key,money(resources.estimated_usd_breakdown?.[key])]));
    const verified=usd!==null && components.every(key=>breakdown[key]!==null) &&
        Math.abs(sum(components,key=>breakdown[key])-usd)<=1e-10*Math.max(1,usd);
    if (resources.estimated_usd_breakdown!=null && !verified) return null;
    return {requests,responses,...fields,cache_hit,priced_responses:priced,api_equivalent_usd:usd,
        cache_read_discount_usd:usd!==null && Number.isFinite(data.cache_read_discount_usd)
            ? data.cache_read_discount_usd:null,
        cost_breakdown_usd:verified?breakdown:null,
        complete_cost:usd!==null && priced===requests};
}

export function readBrowserUsage(snapshot,forwarded) {
    const usage=readUsageSnapshot(snapshot);
    return forwarded>0 && usage?.requests===forwarded?usage:null;
}

export function cacheObservation(usage) {
    const cached=usage?.cached_input;
    if (cached?.tokens>0) return 'reported_hit';
    if (cached?.tokens===0 && cached.reported_responses>0 && cached.reported_responses===usage.requests) return 'reported_zero';
    return 'unknown';
}

// Include incorrect and interrupted runs. Discounts are already reflected in
// the host price and can be negative when cached input is more expensive.
function costs(rows) {
    const billed=rows.filter(row=>money(row.billed_usd)!==null);
    const priced=rows.filter(row=>money(row.usage?.api_equivalent_usd)!==null);
    const complete=priced.filter(row=>row.usage.complete_cost).length;
    const recorded=priced.length?sum(priced,row=>row.usage.api_equivalent_usd):null;
    const total=complete===rows.length?recorded:null;
    const correct=rows.filter(row=>row.correct===true).length;
    const net=billed.length && billed.length===rows.length?sum(billed,row=>row.billed_usd):null;
    return {runs:rows.length,correct,priced_runs:priced.length,fully_priced_runs:complete,
        billed_runs:billed.length,total_billed_usd:net,
        billed_usd_per_correct_result:correct && net!==null?net/correct:null,
        priced_responses:sum(priced,row=>row.usage.priced_responses),
        recorded_api_equivalent_usd:recorded,total_api_equivalent_usd:total,
        usd_per_correct_result:correct && total!==null?total/correct:null,
        total_cache_read_discount_usd:total!==null && rows.every(row=>Number.isFinite(row.usage.cache_read_discount_usd))
            ? sum(rows,row=>row.usage.cache_read_discount_usd):null};
}

export function summarizeRuns(rows) {
    const meter=rows.filter(row=>row.usage);
    const pairedCache=meter.filter(({usage:{cache_hit:hit}})=>
        count(hit.paired_responses)>0 && count(hit.input)>0 &&
        count(hit.cached)!==null && hit.cached<=hit.input);
    const cacheInput=sum(pairedCache,row=>row.usage.cache_hit.input);
    const cached=sum(pairedCache,row=>row.usage.cache_hit.cached);
    const timed=rows.filter(row=>Number.isFinite(row.seconds)&&row.seconds>=0);
    const cost=costs(rows);
    return {
        ...cost,
        success_rate:rows.length?cost.correct/rows.length:null,
        timed_runs:timed.length,total_seconds:timed.length?sum(timed,row=>row.seconds):null,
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
        cache_counted_responses:sum(pairedCache,row=>row.usage.cache_hit.paired_responses),
        cache_observations:Object.fromEntries(['reported_zero','reported_hit','unknown'].map(state=>{
            return [state,costs(rows.filter(row=>(row.cache_observation??'unknown')===state))];
        })),
        ...(rows.some(row=>row.newly_folded_replies!=null)?{runs_with_folds:rows.filter(row=>row.newly_folded_replies>0).length}:{}),
        total_breakdown_usd:cost.total_api_equivalent_usd!==null && rows.every(row=>row.usage.cost_breakdown_usd)
            ? Object.fromEntries(components.map(key=>[key,sum(rows,row=>row.usage.cost_breakdown_usd[key])])):null,
    };
}

// Never mix invoices and reference prices. Cache is only a final tie-breaker.
function costBasis(results) {
    return results.some(row=>row.billed_usd!=null)?'billed_usd':'api_equivalent_usd';
}

function compareRuns(results,expectedRuns,pairs,groups,baseline,candidate) {
    const changed = winner => pairs.filter(pair=>pair[winner].correct===true &&
        pair[baseline].correct!==pair[candidate].correct).map(pair=>{
        const {model,task,repeat}=pair[winner];
        return {model,task,repeat};
    });
    const regressions=changed(baseline), improvements=changed(candidate);
    const decision=(reason,preferred=null)=>({reason,preferred,regressions,improvements});
    if (!pairs.length || pairs.length*2!==results.length || results.length!==expectedRuns)
        return decision('incomplete_or_duplicate_pairs');
    if (results.some(row=>row.status!=='step_limit' && (row.status!=='completed' || typeof row.correct!=='boolean')))
        return decision('run_error');
    if (regressions.length && improvements.length) return decision('quality_tradeoff');
    if (regressions.length || improvements.length) return decision('quality',regressions.length?baseline:candidate);
    const a=groups[baseline], b=groups[candidate];
    if (!a.correct) return decision('no_correct_results');
    const key='total_'+costBasis(results);
    const x=a[key],y=b[key];
    if (x===null || y===null) return decision('incomplete_cost');
    if (Math.abs(x-y)>1e-10*Math.max(1,x,y)) return decision(key,x<y?baseline:candidate);
    if (a.unmetered_runs || b.unmetered_runs) return decision('incomplete_requests');
    if (a.observed_requests!==b.observed_requests)
        return decision('requests',a.observed_requests<b.observed_requests?baseline:candidate);
    if (a.timed_runs!==a.runs || b.timed_runs!==b.runs) return decision('incomplete_timing');
    // The evaluator records tenths of a second.
    const dt=Math.round(a.total_seconds*10)-Math.round(b.total_seconds*10);
    if(dt) return decision('seconds',dt<0?baseline:candidate);
    const covered=g=>g.cache_counted_responses===g.cache_paired_responses &&
        g.cache_paired_responses===g.reported_responses &&
        g.reported_responses===g.observed_requests && g.cache_hit_ratio!==null;
    if(covered(a)&&covered(b)&&a.cache_hit_ratio!==b.cache_hit_ratio)
        return decision('cache_hit_ratio',a.cache_hit_ratio>b.cache_hit_ratio?baseline:candidate);
    return decision('tie');
}

export function compareProfiles(results,arms,expectedRuns=results.length) {
    if(arms.length===2)return reportSummary(results,arms,expectedRuns);
    if(arms.length!==3||new Set(arms).size!==3)throw Error('Expected two or three distinct profiles');
    const groups=Object.fromEntries(arms.map(profile=>{
        const rows=results.filter(row=>row.profile===profile);
        const failures=Object.groupBy(rows.filter(row=>row.correct===false),
            row=>row.evidence?.failure_reason??'unclassified');
        const observed=rows.filter(row=>['completed','step_limit'].includes(row.status) &&
            count(row.evidence?.sql_calls)!==null && count(row.evidence?.references)!==null);
        return [profile,{...summarizeRuns(rows),observed_runs:observed.length,
            wrong_by_reason:Object.fromEntries(Object.entries(failures).map(([reason,rows])=>[reason,rows.length])),
            values_match_with_prose:observed.filter(row=>row.correct===false && row.evidence.values_match_with_prose).length,
            sql_runs:observed.filter(row=>row.evidence.sql_calls>0).length,
            sql_result_runs:observed.filter(row=>row.evidence.sql_result).length,
            paged_runs:observed.filter(row=>row.evidence.references>0).length}];
    }));
    const pairs=Object.fromEntries([[0,1],[1,2],[0,2]].map(([i,j])=>{
        const pair=[arms[i],arms[j]];
        const {decision,paired}=reportSummary(results.filter(r=>pair.includes(r.profile)),pair,expectedRuns/3*2);
        return [pair.join('_vs_'),{decision,paired}];
    }));
    return {groups,pairs};
}

export function reportSummary(results,[baseline,candidate]=['lean-no-paging','lean'],expectedRuns=results.length) {
    if (!baseline || !candidate || baseline===candidate) throw Error('Expected two distinct profiles');
    const groups = Object.fromEntries([baseline,candidate].map(profile=>
        [profile,summarizeRuns(results.filter(row=>row.profile===profile))]));
    const pairs = new Map();
    for (const row of results) {
        const key=JSON.stringify([row.model,row.task,row.repeat]);
        const pair=pairs.get(key) ?? Object.create(null);
        // Keep duplicates in group totals, but never let arrival order pick a price.
        pair[row.profile]=Object.hasOwn(pair,row.profile)?null:row;
        pairs.set(key,pair);
    }
    const completed=[...pairs.values()].filter(pair=>pair[baseline] && pair[candidate]);
    const bothCorrect=completed.filter(pair=>pair[baseline].correct===true && pair[candidate].correct===true);
    const basis=costBasis(results);
    const price=row=>basis==='billed_usd'?money(row.billed_usd):
        row.usage?.complete_cost?money(row.usage.api_equivalent_usd):null;
    const pricedPairs=bothCorrect.filter(pair=>price(pair[baseline])!==null && price(pair[candidate])!==null);
    const usable=pricedPairs.length>0 && (basis!=='billed_usd' || results.every(row=>price(row)!==null));
    const baselineUsd=usable?sum(pricedPairs,pair=>price(pair[baseline])):null;
    const candidateUsd=usable?sum(pricedPairs,pair=>price(pair[candidate])):null;
    return {groups,decision:compareRuns(results,expectedRuns,completed,groups,baseline,candidate),paired:{
        observed:completed.length,both_correct:bothCorrect.length,both_correct_with_prices:pricedPairs.length,
        ...(results.some(row=>row.newly_folded_replies!=null)?{observed_with_folding:completed.filter(
            pair=>pair[baseline].newly_folded_replies===0&&pair[candidate].newly_folded_replies>0).length}:{}),
        cost_basis:basis,baseline,baseline_usd:baselineUsd,candidate,candidate_usd:candidateUsd,
        candidate_savings_ratio:baselineUsd>0?1-candidateUsd/baselineUsd:null,
    }};
}
