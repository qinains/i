import {loadConnections} from './connections.js';
import {openEditor} from './improve.js';

const id=location.hash.slice(1);
history.replaceState(null,'',location.pathname);
if(/^[a-f0-9-]{36}$/u.test(id)){
    const channel=new BroadcastChannel('prompt:'+id);
    const input=document.querySelector('textarea'),notice=document.querySelector('#notice');
    channel.onmessage=async({data})=>{
        if(typeof data?.draft!=='string'||data.draft.length>2048)return;
        channel.onmessage=null;
        const en=data.language==='en';
        notice.textContent=en?'Select and save a model connection in Web App first.':'请先在 Web 工作台选择并保存模型连接。';
        const {records,current}=loadConnections(localStorage);
        const config=records.find(r=>r.id===current)?.settings;
        if(!config)return;
        notice.textContent=en?'Draft only · close this window to cancel':'仅编辑草稿 · 关闭窗口取消';
        const record={};
        input.value=data.draft;
        input.oninput=()=>{channel.postMessage({draft:input.value});channel.close();window.close();};
        await openEditor(input,record,()=>record,config,en?'en':'zh-CN',current);
        document.querySelector('#edit-prompt')?.addEventListener('close',()=>window.close());
    };
    channel.postMessage('ready');
}
