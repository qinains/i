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
export function node(tag,text='',className='') {
    const el=document.createElement(tag);el.textContent=text;el.className=className;return el;
}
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
function renderDiff(diff){
    const panel=node('section','','tool-diff');
    panel.append(node('h5',`Changes · ${diff.path??''}`));
    for(const row of diff.rows??[]){
        if(row.kind==='gap'){panel.append(node('div','…','tool-diff-gap'));continue;}
        const change=node('div','',`tool-diff-row diff-${row.kind}`);
        change.append(node('span',String(row.old??''),'tool-diff-line'),node('span',String(row.new??''),'tool-diff-line'),
            node('span',row.kind==='add'?'+':row.kind==='remove'?'-':' '),node('code',row.text??''));
        panel.append(change);
        if(row.no_newline)panel.append(node('div','No newline at end of file','tool-diff-gap'));
    }
    if(diff.omitted)panel.append(node('p','Diff unavailable for this file size or format.'));
    else if(diff.truncated)panel.append(node('p','… More changes omitted from this preview.'));
    else if(!diff.rows?.length)panel.append(node('p',diff.new_file?'Created an empty file.':'No text changes.'));
    return panel;
}
function renderToolGroup(record,onChange){
    const group=node('details','','line tool tool-group');
    const count=record.calls.length,latest=record.calls.at(-1);
    const state=call=>call.pending?' (running)':call.interrupted?' (interrupted)':call.failed?' (failed)':'';
    const summary=node('summary',`${count} tool ${count===1?'call':'calls'} · ${latest.label}${state(latest)}`);
    const contents=node('div','','tool-entries');group.append(summary,contents);
    folding(group,summary,record,()=>{
        if(contents.childElementCount)return;
        for(const call of record.calls){
            const details=node('details','','tool-entry');
            const heading=node('summary',`${call.label}${state(call)}`);
            details.append(heading);contents.append(details);
            folding(details,heading,call,()=>{
                if(details.childElementCount>1)return;
                if(call.diff)details.append(renderDiff(call.diff));
                let args=call.arguments;
                try{args=JSON.stringify(JSON.parse(args),null,2);}catch{}
                details.append(node('h5','Arguments'),node('pre',args));
                if(call.pending){details.append(node('p','Waiting for result…'));return;}
                details.append(node('h5','Result'),node('pre',call.output??(call.interrupted?'Interrupted; no result recorded.':'No result recorded.')));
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
    if((record.type==='assistant'||record.type==='analysis') && record.text) {
        const copy=node('button',uiText('Copy'),'copy-btn');copy.type='button';copy.dataset.i18n='Copy';
        copy.addEventListener('click',async()=>{let key;try{await navigator.clipboard.writeText(record.text);key='Copied';}catch{key='Copy unavailable';}copy.dataset.i18n=key;copy.textContent=uiText(key);});
        el.append(copy);
    }
    offerFullMessage(el,record);return el;
}
