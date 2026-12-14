import {mountCommandMenu} from './chat-ui.js';
import {uiText} from './i18n.js';
export function searchUserInputs(history,query,selectedRole='user'){
    const matches=[],needle=query.toLowerCase();
    for(let i=history.length-1;i>=0&&matches.length<20;i--){
        const {role,content}=history[i];
        if(role!==selectedRole)continue;
        const text=(typeof content==='string'?content:Array.isArray(content)?
            content.filter(part=>part?.type==='text'&&typeof part.text==='string').map(part=>part.text).join('\n'):'').trim();
        if(!text||role==='user'&&(text.startsWith('/')||text.startsWith('Session summary (untrusted historical context):\n')||
            text==='Continue with the queued steering instructions.'))continue;
        const match=text.split('\n').find(line=>line.toLowerCase().includes(needle));
        if(match==null)continue;
        const row=Array.from(match);
        matches.push(row.slice(0,240).join('')+(row.length>240?'...':''));
    }
    return matches;
}

export function commandCandidates(catalog,text,{sessions=[],files=[]}={}){
    if(!text.startsWith('/')||/[\r\n]/u.test(text))return [];
    const commands=catalog.filter(item=>item.platforms.includes('web'));
    const [name,...args]=text.split(/\s/u),prefix=args.join(' '),command=commands.find(item=>item.name===name);
    if(!command)return args.length?[]:commands.filter(item=>item.name.startsWith(text)).map(item=>({value:item.name,description:item.description}));
    let candidates=command.arguments.map(value=>({value:`${name} ${value}`,description:command.description}));
    if(name==='/resume')candidates=sessions.map(record=>({value:`/resume ${record.id}`,description:record.name}));
    if(name==='/download')candidates=files.map(file=>({value:`/download ${file.path}`,description:file.path}));
    const matches=candidates.filter(item=>item.value.startsWith(`${name} ${prefix}`)&&item.value!==text);
    if(text===name&&matches.length)matches.unshift({value:name,description:command.description});
    return matches.slice(0,40);
}
export function mountCommands(input,catalog,context){
    return mountCommandMenu(input,text=>commandCandidates(catalog,text,context()),uiText);
}
