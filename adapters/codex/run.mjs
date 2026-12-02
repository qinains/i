import {spawn,execFileSync} from 'node:child_process';
import {createInterface} from 'node:readline';
import {realpathSync,statSync} from 'node:fs';
import {fileURLToPath,pathToFileURL} from 'node:url';

const schema=fileURLToPath(new URL('./result.schema.json',import.meta.url));
const outcomes=new Set(['completed','blocked','failed','cancelled']);
function parseResult(text){
    if(text.length>32*1024)return null;
    try{
        const reply=JSON.parse(text);
        if(!outcomes.has(reply?.outcome)||typeof reply.text!=='string')return null;
        const summary=[...reply.text.slice(0,4096)].slice(0,1800).join('').replaceAll('\0','');
        return summary.trim()?{outcome:reply.outcome,text:summary}:null;
    }catch{return null;}
}

export async function runHandoff(id,request,execute){
    const {claimed,task}=request({op:'claim',id});
    if(!claimed)return task;
    let accepted=false,completed=false,failed=false,finalText='';
    try{
        const run=execute(task.text);
        for await(const event of run.events){
            if(event.type==='turn.started'&&!accepted){
                request({op:'accept',id});accepted=true;
            }
            if(event.type==='item.completed'&&event.item?.type==='agent_message'&&typeof event.item.text==='string'){
                finalText=event.item.text;
            }
            if(event.type==='turn.completed')completed=true;
            if(event.type==='turn.failed')failed=true;
        }
        completed=await run.done&&accepted&&completed&&!failed;
    }catch{
        // A claimed task is never silently dispatched again after an uncertain failure.
        completed=false;
    }
    const reply=completed?parseResult(finalText):null;
    if(reply)return request({op:'reply',id,...reply});
    return request({op:'reply',id,outcome:'failed',text:'Codex did not return a confirmed result. Inspect the Codex task before retrying.'});
}

function execute(workspace,text){
    const env={...process.env};delete env.I_HANDOFF_TOKEN;
    const child=spawn('codex',['exec','--json','--sandbox','read-only','--output-schema',schema,'--cd',workspace,'-'],{
        cwd:workspace,env,stdio:['pipe','pipe','ignore'],signal:AbortSignal.timeout(15*60*1000),
    });
    const done=new Promise(resolve=>{
        child.once('error',()=>resolve(false));child.once('close',code=>resolve(code===0));
    });
    child.stdin.on('error',()=>{});
    child.stdin.end('Handle the task below in read-only mode. Report an outcome and a concise result with evidence. Only mark completed when the requested work was actually done. If changes or additional approval are needed, report blocked.\n\n'+text);
    async function* events(){
        const lines=createInterface({input:child.stdout,crlfDelay:Infinity});
        let total=0,ended=false;
        try{
            for await(const line of lines){
                total+=line.length;
                if(total>32*1024*1024)throw new Error('Codex event stream exceeded the limit.');
                if(line)yield JSON.parse(line);
            }
            ended=true;
        }finally{
            lines.close();
            if(!ended&&child.exitCode===null&&child.signalCode===null)child.kill();
        }
    }
    return {events:events(),done};
}

async function main(){
    const [peer,id,directory,...extra]=process.argv.slice(2);
    if(!peer||!id||!directory||extra.length)throw new Error('Usage: node adapters/codex/run.mjs PEER TASK_ID WORKSPACE');
    if(!process.env.I_HANDOFF_TOKEN)throw new Error('Set I_HANDOFF_TOKEN for the registered adapter.');
    const workspace=realpathSync(directory);
    if(!statSync(workspace).isDirectory())throw new Error('Choose a workspace directory.');
    const request=body=>{
        try{return JSON.parse(execFileSync('i',['handoff','adapter',peer],{
            input:JSON.stringify(body),encoding:'utf8',timeout:10000,maxBuffer:128*1024,stdio:['pipe','pipe','pipe'],
        }));}catch(error){throw new Error('Handoff adapter request failed.',{cause:error});}
    };
    const result=await runHandoff(id,request,text=>execute(workspace,text));
    process.stdout.write(JSON.stringify(result)+'\n');
    if(result.status==='failed')process.exitCode=1;
}

if(process.argv[1]&&pathToFileURL(process.argv[1]).href===import.meta.url)main().catch(error=>{
    process.stderr.write(error.message+'\n');process.exitCode=1;
});
