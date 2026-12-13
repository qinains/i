import {browserPath} from './workspaces.js';

const encoder=new TextEncoder();
const MAX_FILE_BYTES=8*1024*1024;
export function recoverableFiles(history){
    const files=new Map(),pending=new Map();
    for(const message of history??[]){
        if(message.role==='assistant'){
            pending.clear();
            for(const call of message.tool_calls??[]){
                if(call.function?.name!=='write'||typeof call.id!=='string')continue;
                try{
                    const {path,content}=JSON.parse(call.function.arguments);
                    if(typeof content!=='string'||content.length>MAX_FILE_BYTES)continue;
                    const location=browserPath(path);
                    if(location.mount!=='workspace'||!location.path)continue;
                    pending.set(call.id,{path:location.path,content});
                }catch{/* Skip invalid or incomplete tool records. */}
            }
        }else if(message.role==='tool'){
            const write=pending.get(message.tool_call_id);pending.delete(message.tool_call_id);
            if(!write||typeof message.content!=='string'||!message.content.startsWith('Wrote '))continue;
            const size=encoder.encode(write.content).length;
            if(size<=MAX_FILE_BYTES&&message.content===`Wrote ${size} bytes to ${write.path}`)files.set(write.path,{...write,size});
        }else pending.clear();
    }
    return [...files.values()].sort((a,b)=>a.path.localeCompare(b.path));
}
