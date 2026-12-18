import {requestCompletion} from './transport.js';
import {modelSuggestions} from './config.js';

const markers=text=>JSON.stringify(text.match(/\[(?:Image|Pasted Content) #[^\]]+\]/gu)??[]);
export function validDraft(text,original,limit=65536){
    return typeof text==='string' && !!text.trim() && !/^[!/]/u.test(text.trimStart()) &&
        !/[\x00-\x08\x0b-\x1f\x7f]/u.test(text) && text.length<=limit &&
        new TextEncoder().encode(text).length<=65536 && markers(text)===markers(original);
}
export function editRequest(config,model,instruction,draft){
    const stream=config.transport==='plugin'||!!config.stream;
    const user={role:'user',content:draft},system={role:'system',content:instruction};
    const max=Math.min(4096,config.max_tokens||4096);
    if(config.protocol==='responses')return {model,stream,store:false,instructions:instruction,input:[user],max_output_tokens:max};
    if(config.protocol==='anthropic')return {model,stream,system:instruction,messages:[user],max_tokens:max};
    return {model,stream,messages:[system,user],[config.use_max_tokens?'max_tokens':'max_completion_tokens']:max};
}
export function editedText(result){
    if(result.status==='completed' && Array.isArray(result.output) && result.output.every(item=>['message','reasoning'].includes(item.type)))
        return result.output.flatMap(item=>item.content??[]).filter(p=>p.type==='output_text').map(p=>p.text).join('');
    if(result.stop_reason==='end_turn')return result.content.filter(p=>p.type==='text').map(p=>p.text).join('');
    const choice=result.choices?.[0];
    if(choice?.finish_reason==='stop'&&!choice.message.tool_calls?.length)return choice.message.content;
    throw new Error('Incomplete draft');
}

const read=name=>fetch(new URL(name,import.meta.url)).then(r=>r.json());
let resources;
const previous=new WeakMap();
export async function openEditor(input,record,getRecord,config,language,connectionId=''){
    const original=input.value;
    if(input.disabled||!record||document.querySelector('#edit-prompt'))return;
    const [labels,instructions]=await (resources??=Promise.all([read('improve-labels.json'),read('improve.json')]).catch(e=>{resources=null;throw e;}));
    const l=labels[language]??labels[language.split('-')[0]]??labels.en;
    if(input.disabled||input.value!==original||record!==getRecord()||document.querySelector('#edit-prompt'))return;
    const node=(tag,text='')=>{const el=document.createElement(tag);el.textContent=text;return el;};
    const dialog=node('dialog'),heading=node('strong','✨ '+l.improve),close=node('button','×');
    dialog.id='edit-prompt';dialog.setAttribute('aria-label',l.improve);
    close.type='button';close.setAttribute('aria-label','Esc');close.onclick=()=>dialog.close();
    const row=node('div'),model=node('input'),list=node('datalist'),mode=node('select');
    model.setAttribute('aria-label',l.model);model.placeholder=l.model;model.maxLength=256;
    model.autocomplete='off';model.spellcheck=false;list.id='prompt-models';model.setAttribute('list',list.id);
    for(const id of new Set([config?.model,...modelSuggestions(config??{})].filter(Boolean)))list.append(new Option(id,id));
    for(const key of ['improve','polish','structure'])mode.append(new Option(l[key],key));
    const old=previous.get(record),undo=node('button',l.undo);
    undo.hidden=!old||old.next!==original;
    const preference='i.prompt-model:'+JSON.stringify([connectionId,config?.protocol,config?.transport]);
    let saved='';
    try{saved=localStorage.getItem(preference)??'';}catch{}
    model.value=saved||config?.model||'';
    function rememberModel(){
        const id=model.value.trim();
        if(!id||id.length>256||id===saved)return;
        try{localStorage.setItem(preference,id);saved=id;}catch{}
    }
    model.onchange=rememberModel;
    const follow=node('button',l.current);
    follow.onclick=()=>{
        try{localStorage.removeItem(preference);}catch{}
        saved='';model.value=config?.model||'';reset();
    };
    const preview=node('pre',original),status=node('small'),run=node('button',l.improve),apply=node('button',l.apply);
    preview.dir='auto';status.setAttribute('role','status');
    const actions=node('div'),info=node('p',l.scope+' · '+(config?.base_url||'—'));
    let request,answer;
    function reset(){apply.disabled=true;answer=null;preview.textContent=original;status.textContent='';}
    reset();model.oninput=mode.onchange=reset;
    function replace(text){
        if(record!==getRecord()||input.disabled||original!==input.value){dialog.close();return;}
        input.value=text;input.dispatchEvent(new Event('input',{bubbles:true}));dialog.close();input.focus();
    }
    undo.onclick=()=>{previous.delete(record);replace(old.before);};
    apply.onclick=()=>{
        if(!answer)return;
        previous.set(record,{before:original,next:answer});
        replace(answer);
    };
    run.onclick=async()=>{
        if(request)return;
        reset();
        if(!config?.base_url||!model.value.trim()||!validDraft(original,original)){status.textContent=l.error;return;}
        const draft=original.replace(/\[Pasted Content #[^\]]+\]/gu,token=>record.composerBlocks?.find(b=>b.kind==='text'&&b.token===token)?.text??token);
        if(!validDraft(draft,draft)){status.textContent=l.error;return;}
        if(model.value.trim()!==config.model)rememberModel();
        run.disabled=model.disabled=mode.disabled=follow.disabled=true;
        const controller=request=new AbortController(),timer=setTimeout(()=>controller.abort(),90000);
        status.textContent=l.busy;preview.textContent='';
        try {
            const body=editRequest(config,model.value.trim(),instructions.instruction+' '+instructions[mode.value],draft);
            const raw=await requestCompletion({endpoint:config.base_url,protocol:config.protocol,body,apiKey:config.api_key,
                transport:config.transport,relayToken:config.relay_token,customHeaders:config.custom_headers,controller,
                onEvent:e=>{if(e.type==='assistant_delta')preview.append(e.text);}});
            controller.signal.throwIfAborted();
            const text=editedText(JSON.parse(raw));
            if(!validDraft(text,draft,input.maxLength>0?input.maxLength:65536))throw new Error();
            answer=text;preview.textContent=text;apply.disabled=false;status.textContent='';apply.focus();
        }catch{reset();status.textContent=l.error;}
        finally{clearTimeout(timer);request=null;run.disabled=model.disabled=mode.disabled=follow.disabled=false;}
    };
    dialog.onclose=()=>{request?.abort();dialog.remove();};
    row.append(model,list,follow,mode);actions.append(undo,run,apply);
    dialog.append(close,heading,info,row,preview,status,actions);
    document.body.append(dialog);dialog.showModal();model.focus();
}
