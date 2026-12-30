import {createPluginRun} from './runner.js';
import {createPluginBroker} from './broker.js';
import {applyPrompts} from './prompts.js';
export async function runPluginTask({agent,manager,store,record,text,images=[],memory=[],completionPlan=null,admissionId,signal,approve,beforeEffect,checkGrant,onUnavailable=()=>{}}){
    const run=async snapshot=>{
        await applyPrompts(agent,snapshot,store);
        for(const id of snapshot.unavailable??[])onUnavailable(id);
        agent.set_plugin_tools(JSON.stringify(snapshot.tools),async(name,argsJson)=>{
            signal.throwIfAborted();const descriptor=snapshot.tools.find(t=>t.publicName===name);if(!descriptor)throw new Error('Plugin is unavailable in this task.');
            const bytes=await manager.loadModule(descriptor);signal.throwIfAborted();let invocation;
            const context={workspaceId:record.workspaceId,sessionId:record.id,get mode(){return record.mode;},signal,approve,beforeEffect,checkGrant,effects:{started:false},pauseBudget:value=>invocation.pauseBudget(value),isActive:()=>active};let active=true;
            const broker=createPluginBroker({snapshot,descriptor,context,store});
            invocation=createPluginRun({descriptor,bytes,request:{id:crypto.randomUUID(),event:'tool',workspace_id:record.workspaceId,data:{name:descriptor.localName,arguments:JSON.parse(argsJson)}},signal,onHostCall:broker});
            try{
                const result=await invocation.result;
                if(context.effects.unknown)throw new Error('Unconfirmed plugin effect.');
                return result;
            }catch(error){
                if(context.effects.started)throw Object.assign(new Error('Unconfirmed plugin effect.'),{effectUnknown:true});
                throw error;
            }finally{active=false;invocation.cancel();}
        });
        try{
            signal.throwIfAborted();
            if(completionPlan!==null)return await agent.run_verified(text,JSON.stringify(images),completionPlan);
            if(memory.length)return await agent.run_with_memory(text,JSON.stringify(images),JSON.stringify(memory));
            return images.length?await agent.run_message(text,JSON.stringify(images),admissionId):await agent.run(text,admissionId);
        }finally{agent.set_plugin_tools('[]',()=>{throw new Error('Plugin task has ended.');});}
    };
    if(!manager||record.workspaceId.startsWith('temp-'))return run({workspaceId:record.workspaceId,tools:[],unavailable:[]});
    return manager.withSnapshot(record.workspaceId,run);
}
