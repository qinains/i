import {replyView,visibleReply} from './markdown.js';
import {uiText} from './i18n.js';
import {downloadBlob} from './download.js';
import {modelBalanceError} from './model-errors.js';
const MAX_DISPLAY_LENGTH=16*1024;
function messagePreview(text){
    return text.length<=MAX_DISPLAY_LENGTH?text:text.slice(0,MAX_DISPLAY_LENGTH).replace(/[\uD800-\uDBFF]$/u,'')+'\n\u2026';
}
function offerFullMessage(container,record){
    if(record.text.length<=MAX_DISPLAY_LENGTH)return;
    const label='Download full message',button=node('button',uiText(label),'copy-btn');
    button.type='button';button.dataset.i18n=label;
    button.addEventListener('click',()=>downloadBlob(new Blob([record.text],{type:'text/plain;charset=utf-8'}),'i-message.txt'));
    container.append(button);
}
import {node,toolEntry,toolGroup,toolGroupTitle,renderDiff,toolArguments,toolResult} from './chat-ui.js';
export {node};
export function toolLabel(name,subject){
    return [name,typeof subject==='string'?subject.replace(/\s+/gu,' ').trim():''].filter(Boolean).join(' · ').slice(0,180).replace(/[\uD800-\uDBFF]$/u,'');
}
function folding(el,summary,record,render,onChange){
    el.open=record.expanded===true;
    if(el.open)render();
    summary.addEventListener('click',event=>{
        event.preventDefault();el.open=!el.open;record.expanded=el.open;
        if(el.open)render();onChange();
    });
}
function renderToolGroup(record,onChange){
    const {group,summary,contents}=toolGroup();
    const count=record.calls.length,latest=record.calls.at(-1);
    const state=call=>call.pending?' (…)':call.interrupted?' ('+uiText('Interrupted')+')':call.failed?' ('+uiText('Failed')+')':'';
    const step=record.step?uiText('Step {count}',{count:record.step})+' · ':'';
    const failed=record.calls.filter(call=>call.failed).length;
    summary.textContent=step+toolGroupTitle(count,latest.label+state(latest))+(failed?' · ⚠ '+failed:'');
    folding(group,summary,record,()=>{
        if(contents.childElementCount)return;
        for(const call of record.calls){
            const details=toolEntry(call.label+state(call));
            const heading=details.firstChild;
            contents.append(details);
            folding(details,heading,call,()=>{
                if(details.childElementCount>1)return;
                if(call.diff)details.append(renderDiff(call.diff,uiText));
                toolArguments(details,call.label.split(' · ')[0],call.arguments);
                if(call.pending){details.append(node('p','Waiting for result…'));return;}
                toolResult(details,call.output??(call.interrupted?'Interrupted; no result recorded.':'No result recorded.'),call,uiText);
                if(call.truncated&&call.retained)details.append(node('p',call.retained));
            },onChange);
        }
    },onChange);
    return group;
}
export function renderModelBalanceError(text){
    const error=modelBalanceError(text);if(!error)return null;
    const container=node('span'),key='Model API balance is insufficient (HTTP 402). Check your balance or quota with the model provider or relay, then retry.';
    const summary=node('span',uiText(key));summary.dataset.i18n=key;container.append(summary);
    if(error.requestId){
        const label=node('span',uiText('Request ID'));label.dataset.i18n='Request ID';
        const id=node('code',error.requestId);id.dir='ltr';
        container.append(node('br'),label,' · ',id);
    }
    return container;
}
export function renderMessage(record,{onChange=()=>{},onConfigure}={}) {
    if(record.type==='assistant'&&!visibleReply(record.text))return document.createDocumentFragment();
    // Hide the transcript prefix, preserving any '>' the user typed themselves.
    if(record.type==='user'&&record.text.startsWith('> '))record={...record,text:record.text.slice(2)};
    if(record.type==='tool'&&record.calls?.length)return renderToolGroup(record,onChange);
    if(record.type==='error'){
        const summary=renderModelBalanceError(record.text);
        if(summary){const el=node('div','','line error');el.dir='auto';el.append(summary);return el;}
    }
    if(record.type==='error'&&record.text.trim()==="Error: Failed to construct 'URL': Invalid URL"){
        const key='A previous attempt could not read the API URL. Open settings to check your API URL, API key and model.';
        const el=node('div',uiText(key),'line error');el.dataset.i18n=key;
        if(onConfigure){const button=node('button',uiText('Open connection settings'),'copy-btn');button.type='button';button.dataset.i18n='Open connection settings';button.addEventListener('click',onConfigure);el.append(button);}
        return el;
    }
    if(record.type==='reasoning'){
        const el=node('details','','line reasoning'),summary=node('summary',uiText(record.pending?'Thinking…':'Thinking'));
        el.open=record.expanded===true;
        summary.addEventListener('click',event=>{
            event.preventDefault();record.expanded=!el.open;el.open=record.expanded;onChange();
        });
        const content=node('pre',messagePreview(record.text));content.dir='auto';
        el.append(summary,content);offerFullMessage(el,record);return el;
    }
    const el=node('div',messagePreview(record.text),`line ${record.type}`);
    el.dir=record.type==='tool'?'ltr':'auto';
    if(record.type==='assistant' && record.text) {
        const reply=replyView(record.text,{preview:messagePreview(record.text),buttonClass:'copy-btn',
            label(button,state){
                button.dataset.i18n={copy:'Copy',done:'Copied',error:'Copy unavailable'}[state];
                button.textContent=uiText(button.dataset.i18n);
            }});
        el.replaceChildren(reply.body,reply.copy);
    } else if(record.type==='analysis' && record.text) {
        const copy=node('button',uiText('Copy'),'copy-btn');copy.type='button';copy.dataset.i18n='Copy';
        copy.addEventListener('click',async()=>{let key;try{await navigator.clipboard.writeText(record.text);key='Copied';}catch{key='Copy unavailable';}copy.dataset.i18n=key;copy.textContent=uiText(key);});
        el.append(copy);
    }
    offerFullMessage(el,record);return el;
}
