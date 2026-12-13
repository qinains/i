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
