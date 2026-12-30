import {acceptHandoff,closeHandoffStore,handoffOutcomes,listHandoffs,replyToHandoff,sendHandoff} from './handoffs.js';
import {uiText} from './i18n.js';
import {requiresPrivacy} from './state/records.js';

const labels={queued:'Queued',accepted:'Accepted',completed:'Completed',blocked:'Blocked',failed:'Failed',cancelled:'Cancelled'};
const $=id=>document.getElementById(id);
function element(tag,text='',key){
    const node=document.createElement(tag);node.textContent=key?uiText(text):text;
    if(key)node.dataset.i18n=text;
    else node.dir='auto';
    return node;
}
function button(key,handler){
    const node=element('button',key,true);node.type='button';node.addEventListener('click',handler);return node;
}

export function mountHandoffs({owner,targets,workspaceName,redact,prepare}){
    const dialog=$('handoff-modal'),to=$('handoff-to'),message=$('handoff-message'),form=$('handoff-compose'),status=$('handoff-status');
    let channel,actor,generation=0,sending=false,attempt;
    const replies=new Map(),drafts=new Map();
    const reviewed=()=>!owner()?.history?.some(requiresPrivacy)
        || confirm('This conversation used private memory. Only the text you entered will be shared. Have you reviewed it for private details?');
    const active=()=>dialog.open&&owner()?.id===actor;
    const announce=key=>{status.dataset.i18n=key;status.textContent=uiText(key);};
    const report=error=>{delete status.dataset.i18n;status.textContent=uiText(redact(error.message??error));};
    const refresh=async()=>{
        if(!active())return;
        const id=++generation,current=actor;
        const [sessions,tasks]=await Promise.all([targets(),listHandoffs(current)]);
        if(id!==generation||!active()||actor!==current)return;
        const descriptions=new Map(sessions.map(session=>[session.id,`${workspaceName(session.workspaceId)} · ${session.name}`]));
        const describe=id=>descriptions.get(id)??id;
        const selected=to.value;
        to.replaceChildren(...sessions.filter(session=>session.id!==current).map(session=>{
            const option=element('option',describe(session.id));option.value=session.id;return option;
        }));
        if([...to.options].some(option=>option.value===selected))to.value=selected;
        form.hidden=!descriptions.has(current)||to.options.length===0;
        if(form.hidden&&!status.textContent)announce('Choose a saved conversation.');
        $('handoff-empty').hidden=tasks.length>0;
        const rows=tasks.map(task=>{
            const item=element('li'),incoming=task.to===current;
            const heading=element('p');
            heading.append(element('strong',incoming?'Incoming':'Outgoing',true),' · ',element('bdi',describe(incoming?task.from:task.to)),' · ',element('span',labels[task.status],true));
            const body=element('p',task.text);body.className='handoff-text';
            item.dataset.handoffId=task.id;item.append(heading,body);
            if(task.reply){
                const result=element('p',task.reply.text);result.className='handoff-text';item.append(element('strong','Result',true),result);
            }else if(incoming&&task.status==='queued'){
                item.append(button('Accept handoff',()=>action(async()=>acceptHandoff(task.id,current))));
            }else if(incoming&&task.status==='accepted'){
                const draft=replies.get(task.id)??{outcome:'completed',text:''},row=element('div');
                const outcome=element('select'),text=element('textarea');row.className='handoff-reply';
                outcome.setAttribute('aria-label',uiText('Result'));outcome.dataset.i18nAriaLabel='Result';
                for(const value of handoffOutcomes){const option=element('option',labels[value],true);option.value=value;outcome.append(option);}
                outcome.value=draft.outcome;
                text.value=draft.text;text.rows=2;text.maxLength=8192;text.setAttribute('aria-label',uiText('Result'));text.dataset.i18nAriaLabel='Result';
                const saveDraft=()=>replies.set(task.id,{outcome:outcome.value,text:text.value});
                text.addEventListener('input',saveDraft);outcome.addEventListener('change',saveDraft);
                row.append(outcome,text,button('Return result',()=>action(async()=>{
                    if(!reviewed())return;
                    await replyToHandoff(task.id,current,outcome.value,redact(text.value));
                    replies.delete(task.id);
                })),button('Use in composer',()=>{
                    if(!active()||current!==actor)return;
                    try{
                        const error=prepare(`[${uiText('Task handoffs')}]\n${task.text}`);
                        if(error){announce(error);return;}
                        dialog.close();$('input').focus();
                    }catch(error){report(error);}
                }));
                item.append(row);
            }
            return item;
        });
        $('handoff-list').replaceChildren(...rows);
    };
    const sync=()=>refresh().catch(report);
    const changed=async()=>{channel?.postMessage(null);await refresh();};
    async function action(fn){if(!active())return;try{await fn();await changed();}catch(error){report(error);}}
    form.addEventListener('submit',async event=>{
        event.preventDefault();
        if(sending||!active()||!reviewed())return;
        const current=actor,destination=to.value,text=redact(message.value);
        if(attempt?.from!==current||attempt.to!==destination||attempt.text!==text)attempt={id:crypto.randomUUID(),from:current,to:destination,text};
        const request=attempt;
        sending=true;$('handoff-send').disabled=true;
        try{
            const sessions=await targets();
            if(!sessions.some(session=>session.id===current)||!sessions.some(session=>session.id===destination))throw new Error('Choose a saved conversation.');
            await sendHandoff(request);
            if(drafts.get(current)!==undefined&&redact(drafts.get(current))===text)drafts.delete(current);
            if(actor===current&&redact(message.value)===text)message.value='';
            attempt=null;await changed();
        }catch(error){report(error);}finally{sending=false;$('handoff-send').disabled=false;}
    });
    message.addEventListener('input',()=>{if(actor)drafts.set(actor,message.value);});
    dialog.addEventListener('close',()=>{++generation;actor=null;channel?.close();channel=null;});
    $('close-handoffs').addEventListener('click',()=>dialog.close());
    window.addEventListener('focus',sync);
    window.addEventListener('pagehide',closeHandoffStore);
    return {open(){
        if(dialog.open)return;
        actor=owner()?.id;if(!actor)return;
        message.value=drafts.get(actor)??'';
        form.hidden=true;$('handoff-empty').hidden=true;$('handoff-list').replaceChildren();
        delete status.dataset.i18n;status.textContent='';
        dialog.showModal();
        if(typeof BroadcastChannel==='function'){channel=new BroadcastChannel('harness:handoffs');channel.onmessage=sync;}
        sync();
    }};
}
