// Display only: model-authored labels must never become outgoing user instructions.
export function questionText(spec){
    return ['? '+spec.question,...(spec.options??[]).map((text,index)=>
        String.fromCharCode(65+index)+'. '+text)].join('\n');
}

export function answerText(spec,{choice,text,skip},skipped='Skipped'){
    const reply=skip?skipped:[spec.options?.[choice],text?.trim()].filter(Boolean).join(' · ');
    return '↪ Re: '+spec.question+'\n'+reply;
}

// Never infer a reply by matching model-authored text or the order of answers.
export function questionSummary(transcript,pending){
    const replies=new Map(),lines=[];
    for(let i=transcript.length-1;i>=0&&lines.length<20;i--){
        const row=transcript[i],key=row.dialogueKey;
        if(row.dialogue==='answer'&&key)replies.set(key,row);
        if(row.dialogue!=='question')continue;
        const reply=replies.get(key);
        const status=reply?(reply.skipped?'Skipped':'Answered'):pending.has(key)?'Pending':key?'Closed':'History';
        const question=row.text.split('\n',1)[0].replace(/^\? /u,'').slice(0,160);
        const answer=reply&&!reply.skipped?' · '+reply.text.slice(reply.text.lastIndexOf('\n')+1).slice(0,160):'';
        lines.push(`[${status}] ${question}${answer}`);
    }
    return lines.join('\n')||'No questions in this conversation.';
}

export function questionToolEvent(event){
    return (event.type==='tool'||event.type==='tool_result')&&
        (event.name==='ask_user'||event.name==='ask_user_async');
}

export function interruptedQuestion(transcript,spec,sanitize){
    if(typeof spec?.question!=='string')return;
    const options=Array.isArray(spec.options)?spec.options.slice(0,6).filter(s=>typeof s==='string'):[];
    const text=sanitize(questionText({question:spec.question,options}).slice(0,2048));
    const last=transcript.findLast(row=>row.dialogue==='question'||row.type==='user');
    if(last?.dialogue!=='question'||last.text!==text)
        transcript.push({type:'system',dialogue:'question',text});
    transcript.push({type:'system',text:'[No answer saved. Reply in a new message.]'});
}
