const state=value=>value===true?'unchanged':value===false?'changed':'unknown';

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
        if(lane.cache_zero_reads>0)lines.push(`${name}: ${lane.cache_zero_reads} responses with zero cached tokens; ${lane.cache_zero_after_append} after append-only changes`);
        const {paired_input:input,paired_cached:cached}=lane;
        if(lane.cache_paired_responses>0 && Number.isSafeInteger(input) && Number.isSafeInteger(cached) && input>0 && cached>=0 && cached<=input){
            lines.push(`${name} paired tokens: ${cached} cached / ${input} input; ${input-cached} not read from cache`);
        }
    }
    if(data?.priced_responses>0 && Number.isFinite(data.cache_read_discount_usd)){
        lines.push(`Cache read discount: $${data.cache_read_discount_usd.toFixed(8)} (already included; priced ${data.priced_responses}/${data.requests})`);
    }
    const prefix=data?.prefix;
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
