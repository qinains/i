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
import {node,toolEntry,toolGroup,toolGroupTitle,renderDiff,toolArguments,toolResult,revealTool,editPreview,toolState} from './chat-ui.js';
export {node};
export {toolLabel} from './chat-ui.js';
function folding(el,summary,record,render,onChange,automatic=false){
    el.open=record.expanded??automatic;
    if(el.open)render();
    summary.addEventListener('click',event=>{
        event.preventDefault();el.open=!el.open;
        if(!Object.isFrozen(record))record.expanded=el.open;
        if(el.open)render();onChange(record,el.open);
    });
}
// Build a display projection only. Never rewrite saved messages or tool arguments.
export function projectWork(lines,live=false){
    const result=[];
    const activeStart=live?Math.max(0,lines.findLastIndex(l=>l.type==='user')):lines.length;
    for(const [index,line] of lines.entries()){
        if(index>=activeStart&&line.calls?.length){
            // While running, leave commentary visible above the working line.
            let i=result.length-1;
            while(i>=activeStart&&result[i].type==='assistant'&&!/[?？]/u.test(result[i].text))i--;
            const prev=result[i];
            if(i>=activeStart&&prev?.calls?.length&&prev.calls.length+line.calls.length<=64&&line.step>1&&line.expanded==null){
                result.splice(i,1);
                result.push({...prev,source:prev.source??prev,calls:[...prev.calls,...line.calls]});
                continue;
            }
            result.push(line);continue;
        }
        if(!line.calls?.length || line.step===1){result.push(line);continue;}
        const progress=[];
        while(result.length){
            const prev=result.at(-1);
            if(prev.pending || !(prev.type==='reasoning'||prev.type==='assistant'&&!/[?？]/u.test(prev.text)))break;
            progress.unshift(result.pop());
        }
        const previous=result.at(-1);
        const merge=previous?.calls?.length && previous.calls.length+line.calls.length<=64 &&
            previous.calls.at(-1).step<=line.step && line.expanded==null;
        if(!merge&&!progress.length){result.push(line);continue;}
        const base=merge?result.pop():line;
        const notes=new Map(base.notes);
        if(progress.length)notes.set(line.calls[0],progress);
        result.push({...base,source:base.source??base,notes,calls:merge?[...base.calls,...line.calls]:line.calls});
    }
    const finishedEnd=live?Math.max(0,result.findLastIndex(l=>l.type==='user')):result.length;
    for(let i=1;i<finishedEnd;i++){
        const reply=result[i],work=result[i-1];
        if(reply.type!=='assistant'||reply.pending||!work.calls?.length)continue;
        const durations=work.calls.map(c=>c.elapsed_ms).filter(Number.isFinite);
        const files=new Set();
        let add=0,remove=0,partial=false;
        for(const {diff} of work.calls){
            if(!diff?.path)continue;
            files.add(diff.path);
            partial ||= !!(diff.omitted||diff.truncated);
            for(const row of diff.rows??[]){
                if(row.kind==='add')add++;
                if(row.kind==='remove')remove++;
            }
        }
        const stats=[];
        if(durations.length===work.calls.length)stats.push('Σ '+(durations.reduce((a,b)=>a+b,0)/1000).toFixed(1)+'s');
        if(files.size)stats.push([...files].slice(0,3).join(', ')+(files.size>3?'…':'')+' +'+add+' −'+remove+(partial?'…':''));
        if(stats.length)result[i]={...reply,source:reply,workStats:stats.join(' · ')};
    }
    return result;
}
function renderToolGroup(record,onChange){
    const {group,summary,contents}=toolGroup();
    const count=record.calls.length,latest=record.calls.at(-1);
    const phase=call=>toolState({name:call.label.split(' · ')[0],pending:call.pending,interrupted:call.interrupted,display:call});
    const state=call=>phase(call)==='Done'?'':' ('+uiText(phase(call))+')';
    const step=record.step?uiText('Step {count}',{count:latest.step??record.step})+' · ':'';
    const failed=record.calls.filter(call=>call.failed).length;
    summary.textContent=step+toolGroupTitle(count,latest.label+state(latest),uiText)+(failed?' · ⚠ '+failed:'');
    const reveal=call=>!!call.diff||revealTool(call.label.split(' · ')[0],call.arguments,call.pending,call.failed);
    folding(group,summary,record.source??record,()=>{
        if(contents.childElementCount)return;
        for(const call of record.calls){
            const details=toolEntry(call.label+state(call));
            details.dataset.state=phase(call);
            const heading=details.firstChild;
            contents.append(details);
            folding(details,heading,call,()=>{
                if(details.childElementCount>1)return;
                for(const note of record.notes?.get(call)??[])details.append(renderMessage(note,{onChange}));
                const diff=call.diff??(call.pending&&call.label.split(' · ')[0]==='edit'&&editPreview(call.arguments));
                if(diff)details.append(renderDiff(diff,uiText));
                toolArguments(details,call.label.split(' · ')[0],call.arguments,uiText);
                if(call.pending){details.append(node('p','Waiting for result…'));return;}
                toolResult(details,call.output??(call.interrupted?'Interrupted; no result recorded.':'No result recorded.'),call,uiText);
                if(call.truncated&&call.retained)details.append(node('p',call.retained));
            },onChange,reveal(call));
        }
    },onChange,record.calls.some(call=>call.expanded??reveal(call)));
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
    if(record.dialogue==='question'||record.dialogue==='answer'){
        const el=node('div','',`line dialogue ${record.dialogue==='answer'?'user answer':'question'}`);
        const [title,...body]=messagePreview(record.text).split('\n',7);
        const heading=node('div',title,'dialogue-heading');heading.dir='auto';el.append(heading);
        for(const text of body){const row=node('div',text);row.dir='auto';el.append(row);}
        return el;
    }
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
            event.preventDefault();el.open=!el.open;
            if(!Object.isFrozen(record))record.expanded=el.open;
            onChange(record,el.open);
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
        if(record.workStats)el.append(node('small',' · '+record.workStats));
    } else if(record.type==='analysis' && record.text) {
        const copy=node('button',uiText('Copy'),'copy-btn');copy.type='button';copy.dataset.i18n='Copy';
        copy.addEventListener('click',async()=>{let key;try{await navigator.clipboard.writeText(record.text);key='Copied';}catch{key='Copy unavailable';}copy.dataset.i18n=key;copy.textContent=uiText(key);});
        el.append(copy);
    }
    offerFullMessage(el,record);return el;
}
