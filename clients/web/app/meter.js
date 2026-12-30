const state=value=>value===true?'unchanged':value===false?'changed':'unknown';
const count=value=>Number.isSafeInteger(value)&&value>=0;
export function referenceCost(data){
    return count(data?.requests)&&data.requests>0&&data.priced_responses===data.requests&&
        Number.isFinite(data.estimated_usd)&&data.estimated_usd>=0
        ?'Est. $'+data.estimated_usd.toFixed(4):'cost unknown';
}

export function deliverySummary(record){
    if(record.status==='running'||record.status==='approval')return '';
    if(record.status==='interrupted'||record.journal||record.admission)return 'Last outcome unknown; review before retrying';
    const last=record.lastDelivery;
    if(!['unverified','blocked','failed','unknown'].includes(last?.status)||!count(last.tools)||typeof last.model!=='string')return '';
    return 'Last turn: '+last.model.replace(/[^!-~]/gu,'?').slice(0,96)+' · '+last.status+' · '+last.tools+
        ' tools finished · '+referenceCost(record.resourceMeter?.data);
}
const signed=value=>Number.isSafeInteger(value)?(value>=0?'+':'')+value+' B':'unavailable';

export function meterDetails(meter){
    const {data,context}=meter??{},lines=[];
    if(context?.capacity)lines.push(`Context estimate: ${context.estimated_input_tokens}/${context.capacity} (${context.source??'estimate'})`);
    if(data?.reported_image_input?.tokens!=null)lines.push(`Provider-reported image input: ${data.reported_image_input.tokens} tokens (${data.reported_image_input.reported_responses} responses)`);
    for(const [name,lane] of [['Task',data?.model],['Summary',data?.summary]]){
        if(!lane?.requests)continue;
        const cache=lane.cache_basis_points==null?'not reported':`${(lane.cache_basis_points/100).toFixed(1)}% (${lane.cache_paired_responses}/${lane.responses} responses)`;
        const coverage=lane.priced_responses!=null && lane.priced_responses<lane.requests?` (priced ${lane.priced_responses}/${lane.requests})`:'';
        const cost=lane.estimated_usd==null?'':`; reference cost $${lane.estimated_usd.toFixed(6)}${coverage}`;
        lines.push(`${name}: ${lane.requests} requests; provider cache ${cache}${cost}`);
        if(lane.cache_zero_reads>0){
            const append=lane.cache_zero_after_append>0?`; ${lane.cache_zero_after_append} after append-only changes`:'';
            lines.push(`${name}: ${lane.cache_zero_reads} responses with zero cached tokens${append}`);
        }
        const {paired_input:input,paired_cached:cached}=lane;
        if(lane.cache_paired_responses>0 && Number.isSafeInteger(input) && Number.isSafeInteger(cached) && input>0 && cached>=0 && cached<=input){
            lines.push(`${name} paired tokens: ${cached} cached / ${input} input; ${input-cached} not read from cache`);
        }
    }
    if(data?.priced_responses>0 && Number.isFinite(data.cache_read_discount_usd)){
        lines.push(`Cache read discount: $${data.cache_read_discount_usd.toFixed(8)} (already included; priced ${data.priced_responses}/${data.requests})`);
    }
    const prefix=data?.prefix,stats=data?.prefix_stats,responses=data?.model?.responses;
    if(count(responses)&&responses>0){
        const n=stats?.http_body_samples;
        const coverage=count(n)&&n<=responses?`${n}/${responses} model responses sampled`:'not reported';
        lines.push(`HTTP body audit: ${coverage}`);
    }
    if(count(prefix?.body_bytes)){
        lines.push(`Last model JSON body: ${prefix.body_bytes} B (delta ${signed(prefix.body_bytes_delta)})`);
    }else if(count(responses)&&responses>0)lines.push('Last model JSON body: unavailable');
    if(stats&&[stats.stable,stats.system,stats.tools,stats.history,stats.images,stats.unknown].every(count)){
        const total=stats.stable+stats.system+stats.tools+stats.history+stats.images;
        if(total>0){
            lines.push(`Turn prefix: ${stats.stable}/${total} stable; first changes: system ${stats.system}, tools ${stats.tools}, history ${stats.history}, images ${stats.images}; unknown ${stats.unknown}`);
            if(stats.stable>0){
                const measured=stats.paired>0&&stats.paired<=stats.stable&&count(stats.basis_points)&&stats.basis_points<=10000;
                const hit=measured?`${(stats.basis_points/100).toFixed(1)}% (${stats.paired}/${stats.stable} responses)`:'not reported';
                lines.push(`Provider cache on stable prefixes: ${hit}`);
            }
        }else if(stats.unknown>0)lines.push(`Turn prefix: ${stats.unknown} unknown comparisons`);
    }
    if(prefix?.compared_prefix_items!=null){
        lines.push(`Local comparison (not a cache hit): system ${state(prefix.system_unchanged)}; tools ${state(prefix.tool_schema_unchanged)}`);
        const reasons=[prefix.first_change?.replaceAll('_',' ')??'no change'];
        if(prefix.first_changed_item!=null)reasons.push('first differing index '+prefix.first_changed_item);
        const tool=prefix.first_changed_tool;
        if(tool)reasons.push('first differing tool index '+tool.index+': '+tool.kind.replaceAll('_',' '));
        if(prefix.image_changed)reasons.push('image changed');
        if(prefix.prefix_scan_capped)reasons.push('scan capped');
        lines.push(`Wire prefix: ${prefix.compared_prefix_items}/${prefix.input_items} items (${reasons.join('; ')})`);
    }
    return lines.join('\n')||'No usage reported for the current task.';
}
