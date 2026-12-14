// Only inspect a single flat ledger object. A diagnostic match in prose must
// never turn a malformed response into an accepted machine-readable answer.
export function ledgerEvidence(history,text,expected) {
    const objects=text?.match(/\{[^{}]*\}/gu)??[];
    let answer;
    if(objects.length===1) {
        try { answer=JSON.parse(objects[0]); } catch { /* malformed answer */ }
    }
    const runtime=toolEvidence(history,'runtime_status',arg=>arg && typeof arg==='object' && !Array.isArray(arg)
        && Object.entries(arg).every(([key,value])=>['meter','file_tools'].includes(key) && value===false),'native')>=0;
    const sums=history?.flatMap(row=>row.tool_calls??[]).filter(call=>call.function?.name==='sum_ints')??[];
    const index=toolEvidence(history,'sum_ints',()=>true,'');
    // Multiple calls may be subtotals. Only compare a single sum to the final net.
    let computed=null;
    if(index>=0 && sums.length===1) {
        const {values}=JSON.parse(sums[0].function.arguments)??{};
        if(Array.isArray(values) && values.length && values.length<=128 && values.every(Number.isSafeInteger))
            computed=values.reduce((n,value)=>n+BigInt(value),0n).toString();
    }
    return {verified:runtime,raw_json:!!answer && text.trim()===objects[0],
        amount_correct:answer?.net_cents===expected.net_cents,
        fields_correct:!!answer && Object.entries(expected).every(([k,v])=>answer[k]===v),
        sum_calls:sums.length,sum_succeeded:index>=0,
        sum_arithmetic_correct:computed===null?null:computed===history[index].content.trim(),
        sum_inputs_match_net:computed===null?null:computed===String(expected.net_cents)};
}

export function sqlEvidence(history,text,expected) {
    const {verified:runtime,raw_json,fields_correct,amount_correct}=ledgerEvidence(history,text,expected);
    // Both arms owe the same JSON and environment evidence; SQL is optional.
    return {verified:runtime && raw_json,runtime_verified:runtime,raw_json,fields_correct,amount_correct,
        ...queryEvidence(history,expected),
        ledger_file_read:toolEvidence(history,'read',()=>true,'ledger.csv')>=0};
}

export function queryEvidence(history,expected) {
    const pending=new Set();
    let calls=0,successful=0,errors=0,lastTotals=null;
    for (const row of history??[]) {
        if (row.role==='user') pending.clear();
        if (row.role==='assistant') for (const call of row.tool_calls??[]) {
            if (call.function?.name!=='query_sql') continue;
            calls++;
            if (call.id) pending.add(call.id);
        }
        if (row.role!=='tool' || !pending.delete(row.tool_call_id)) continue;
        if (typeof row.content!=='string') continue;
        if (row.content.startsWith('ERROR:')) { errors++; continue; }
        let result;
        try { result=JSON.parse(row.content); } catch { continue; }
        const {columns,rows}=result??{};
        if (!Array.isArray(columns) || !columns.length || !columns.every(c=>typeof c==='string') ||
            !Array.isArray(rows) || !rows.every(r=>Array.isArray(r) && r.length===columns.length)) continue;
        successful++;
        const net=columns.indexOf('net_cents'),count=columns.indexOf('accepted');
        if (expected && rows.length===1 && net>=0 && count>=0)
            lastTotals=rows[0][net]===expected.net_cents && rows[0][count]===expected.accepted;
    }
    return {sql_calls:calls,sql_successes:successful,sql_errors:errors,
        ...(expected?{sql_named_totals_correct:lastTotals}:{})};
}

export function toolEvidence(history,name,matches,marker,after=-1) {
    if (!Array.isArray(history)) return -1;
    const ids=new Set();
    for (const [index,message] of history.entries()) {
        if (message?.role==='user') ids.clear();
        if (index>after) for (const call of message?.tool_calls??[]) {
            if (call?.function?.name!==name || !call.id) continue;
            try { if(matches(JSON.parse(call.function.arguments))) ids.add(call.id); }
            catch { /* Invalid call is not evidence. */ }
        }
        if(message?.role==='tool' && ids.has(message.tool_call_id) &&
            typeof message.content==='string' && !message.content.startsWith('ERROR:') &&
            message.content.includes(marker)) return index;
    }
    return -1;
}

export function fixtureSkillAllowed(tasks,name,args) {
    if (name==='skill_list') return true;
    if (!['skill_load','skill_read'].includes(name) || !/^[\w-]+$/u.test(args?.name??'')) return false;
    const prefix=`.agents/skills/${args.name}/`;
    const path=name==='skill_load'?'SKILL.md':args.path;
    return typeof path==='string' && tasks.some(task=>Object.hasOwn(task.files,prefix+path));
}

export function gradeSkillEvidence(history,task,dedicated) {
    const path=`.agents/skills/${task.skill}/`,marker=task.skillEntryMarker??task.answer.route;
    const list=toolEvidence(history,'skill_list',()=>true,task.skill);
    const readMatches=(arg,file)=>Array.isArray(arg?.files)&&
        arg.files.some(item=>item?.path===path+file||item?.path===`./${path}${file}`);
    const entry=list<0?-1:dedicated
        ?toolEvidence(history,'skill_load',arg=>arg?.name===task.skill,marker,list)
        :toolEvidence(history,'read',arg=>readMatches(arg,'SKILL.md'),marker,list);
    const references=(task.skillReferences??[]).map(({path:file,marker})=>({
        file,loaded:entry>=0&&(dedicated
            ?toolEvidence(history,'skill_read',arg=>arg?.name===task.skill&&arg.path===file,marker,entry)
            :toolEvidence(history,'read',arg=>readMatches(arg,file),marker,entry))>=0,
    }));
    const discovered=list>=0,loaded=entry>=0;
    return {discovered,loaded,references,verified:discovered&&loaded&&references.every(item=>item.loaded)};
}
