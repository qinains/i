import {uiText} from './i18n.js';
import {downloadBlob} from './download.js';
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
export function renderMessage(record,{onChange=()=>{},onConfigure}={}) {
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
