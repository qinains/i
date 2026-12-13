// Browser-local notes are separate from workspace files, session backups and plugins.
const bytes=value=>new TextEncoder().encode(value).length;
const prefix=workspace=>`i:private-memory:v1:${encodeURIComponent(workspace)}:`;
const invalidTitle=/[\p{Cc}\u202a-\u202e\u2066-\u2069]/u;
const invalidText=/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/u;

function validate(title,text){
    if(!title.trim()||invalidTitle.test(title)||bytes(title)>256)throw new Error('Use a single-line memory title of at most 256 bytes.');
    if(!text.trim()||invalidText.test(text)||bytes(text)>4096)throw new Error('Use nonempty memory text of at most 4 KiB without control characters.');
}
function read(storage,workspace,id){
    const raw=storage.getItem(prefix(workspace)+id);
    if(!raw)throw new Error('A selected private memory no longer exists. Remove it or select again.');
    if(bytes(raw)>32768)throw new Error('Invalid private memory entry.');
    try{
        const {title,text}=JSON.parse(raw);validate(title,text);
        return {title,text};
    }catch{throw new Error('Invalid private memory entry.');}
}
export function notesFor(storage,workspace){
    const scope=prefix(workspace);
    return Array.from({length:storage.length},(_,index)=>storage.key(index))
        .filter(key=>key?.startsWith(scope)).map(key=>{
            const id=key.slice(scope.length),{title}=read(storage,workspace,id);
            return {id,title};
        });
}
export function saveNote(storage,workspace,id,title,text){
    title=title.trim();text=text.trim();validate(title,text);
    if(notesFor(storage,workspace).length>=64)throw new Error('Private memory has reached its 64-note limit for this workspace.');
    storage.setItem(prefix(workspace)+id,JSON.stringify({title,text}));
}
export function selectNotes(storage,workspace,ids){
    if(ids.length>4||new Set(ids).size!==ids.length)throw new Error('Select at most four distinct private memories.');
    const notes=ids.map(id=>read(storage,workspace,id));
    if(bytes(JSON.stringify(notes))>8192)throw new Error('Selected memories exceed 8 KiB; choose fewer entries.');
    return notes;
}

function recipient({id,config}){
    return JSON.stringify([id,config.base_url,config.protocol,config.transport,config.model,config.api_key,config.relay_token,config.custom_headers]);
}

export function mountPrivateMemory({owner,connection,onError}){
    const $=id=>document.getElementById(id),dialog=$('memory-modal'),list=$('memory-list'),bar=$('memory-attachment');
    let selection,opened;
    const render=()=>{
        const current=owner();
        if(selection&&(current?.id!==selection.session||recipient(connection())!==selection.recipient))selection=undefined;
        bar.hidden=!selection;
        $('memory-label').textContent=selection?`${selection.titles.join(', ')} · sends to ${selection.target} once`:'';
    };
    const clear=()=>{selection=undefined;render();};
    const refresh=()=>{
        const record=owner();
        if(!record||record.id!==opened){dialog.close();return;}
        const checked=new Set(selection?.ids??[]);
        list.replaceChildren(...notesFor(localStorage,record.workspaceId).map(({id,title})=>{
            const row=document.createElement('div'),label=document.createElement('label');
            const box=document.createElement('input'),name=document.createElement('bdi'),remove=document.createElement('button');
            box.type='checkbox';box.value=id;box.checked=checked.has(id);name.textContent=title;label.append(box,' ',name);
            remove.type='button';remove.textContent='Delete';
            remove.onclick=()=>{if(owner()?.id!==opened||!confirm(`Delete private memory “${title}”?`))return;
                try{localStorage.removeItem(prefix(record.workspaceId)+id);if(checked.has(id))clear();refresh();}catch(error){onError(error);}
            };
            row.append(label,' ',remove);return row;
        }));
    };
    $('memory-close').onclick=()=>dialog.close();
    dialog.addEventListener('close',()=>{$('memory-title').value='';$('memory-text').value='';});
    $('memory-detach').onclick=clear;
    $('memory-create').onsubmit=event=>{
        event.preventDefault();const record=owner();
        if(!record||record.id!==opened)return;
        try{
            saveNote(localStorage,record.workspaceId,crypto.randomUUID(),$('memory-title').value,$('memory-text').value);
            event.target.reset();refresh();
        }catch(error){onError(error);}
    };
    $('memory-use').onclick=()=>{
        const record=owner();if(!record||record.id!==opened)return;
        try{
            const ids=[...list.querySelectorAll('input:checked')].map(box=>box.value);
            if(!ids.length){clear();dialog.close();return;}
            const titles=selectNotes(localStorage,record.workspaceId,ids).map(note=>note.title);
            const current=connection(),{config}=current;
            const host=new URL(config.base_url).host;
            selection={ids,titles,session:record.id,workspace:record.workspaceId,recipient:recipient(current),target:`${host} / ${config.model}`};
            render();dialog.close();
        }catch(error){onError(error);}
    };
    return {
        open(){
            const record=owner();
            if(!record||record.workspaceId.startsWith('temp-'))throw new Error('Save the workspace before using private memory.');
            render();opened=record.id;refresh();dialog.showModal();
        },
        render,clear,
        attachment(record){
            render();const pending=selection;
            if(!pending||pending.session!==record.id)return null;
            return {take(configured,current){
                if(selection!==pending||recipient(configured)!==pending.recipient||recipient(current)!==pending.recipient)
                    throw new Error('Private memory attachment changed. Select it again before sending.');
                const notes=selectNotes(localStorage,pending.workspace,pending.ids);
                clear();return notes;
            }};
        },
    };
}
