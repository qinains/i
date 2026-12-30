import {node} from './chat-ui.js';
import {uiText} from './i18n.js';

// Keep only redacted names and an opaque pointer in scrollback. Rewind
// records contain file bodies and must never be copied into a message.
export function summarizeChanges(record,previous,redact){
    const turn=record.fileChanges?.at(-1)?.turn;
    if(!turn||turn===previous)return;
    const rows=record.fileChanges.filter(row=>row.turn===turn);
    const names=[...new Set(rows.map(row=>redact(row.path)))];
    const prefix=uiText('Changes')+(rows[0].position===0?' · ':' · … ');
    record.transcript.push({type:'system',text:prefix+names.join(' · '),changeTurn:turn});
}

function button(text,action){
    const el=node('button',text,'copy-btn');
    el.type='button';el.onclick=action;return el;
}

export function changeButtons(el,record,turn,redact,open){
    const rows=(record.fileChanges??[]).filter(row=>row.turn===turn);
    if(!rows.length)return;
    const files=new Map(rows.map(row=>[row.path,row.id]));
    el.classList.add('turn-changes');
    el.replaceChildren();
    if(rows.every((row,i)=>row.position===i)){
        el.append(button(uiText('Changes')+' · '+files.size,()=>open('turn-'+turn+'-'+rows.length)));
    }else el.append(uiText('Changes')+' · … ');
    for(const [path,id] of files)el.append(button(redact(path),()=>open(id)));
}

// Each page request reopens the workspace and checks the current hashes.
// The dialog never holds a workspace lock while awaiting user interaction.
export function showReview(id,first,load,redact,label){
    const dialog=node('dialog','','rewind-review');
    const base=id.split('@')[0];
    const heading=node('div','','dialog-heading'),title=node('h1',label??('/rewind '+base));
    dialog.setAttribute('aria-label',title.textContent);
    heading.append(title,button(uiText('Close'),()=>dialog.close()));
    const body=node('pre'),footer=node('div','','dialog-footer');
    const previous=button('←',()=>move(-1)),next=button('→',()=>move(1)),counter=node('span');
    footer.append(previous,counter,next);
    let current=first;
    function render(result){
        current=result;
        body.textContent=redact(result.text);
        body.scrollTop=0;
        footer.hidden=!(result.pages>1);
        previous.disabled=!(result.page>1);next.disabled=!(result.page<result.pages);
        counter.textContent=result.pages?result.page+' / '+result.pages:'';
    }
    async function move(step){
        previous.disabled=next.disabled=true;
        try{
            const result=await load(base+'@'+(current.page+step));
            if(dialog.open)render(result);
        }catch(error){
            body.textContent=redact(error.message??error);
            footer.hidden=true;
        }
    }
    dialog.append(heading,body,footer);
    dialog.onclose=()=>dialog.remove();
    document.body.append(dialog);render(first);dialog.showModal();
}
