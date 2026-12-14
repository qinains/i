import {execFileSync} from 'node:child_process';
import {readFileSync,realpathSync} from 'node:fs';
import {join} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';
import {dots} from '../plugins/model-evaluation/probe.mjs';
import {answerError,suites} from './eval_lean_cases.mjs';
import {queryEvidence,toolEvidence} from './eval_lean_evidence.mjs';
import {queryFixture} from './eval_lean_sql.mjs';

const script=fileURLToPath(import.meta.url);
const sqlWorker=fileURLToPath(new URL('../plugins/script/worker.py',import.meta.url));
export const arms=['lean','script','script-preview'];
const jobCode='EXPORT-MARBLE-809';
const ledger=suites['exact-sum'][0].files['ledger.csv'];

export function cases() {
    const csv=['id,region,state,kind,cents'];
    for(let i=1;i<=3000;i++)
        csv.push([i,i%250?'east':'west',i%750?'posted':'void',i%500?'sale':'refund',i===250?385:100+i].join(','));
    const logs={};
    for(let part=0;part<8;part++){
        logs['part'+part+'.log']=Array.from({length:4096},(_,i)=>{
            const event=i===3999?'job=J73 status='+(part%2?'ok':'retry')+' duration_ms='+(310+part*9):'job=J11 status=ok';
            return (event+' seq='+(part*4096+i)+' trace=').padEnd(319,'x')+'\n';
        }).join('');
    }
    return [
        {key:'csv-large',files:{'charges.csv':csv.join('\n')+'\n'},answer:{accepted:8,net_cents:35},
            text:'In charges.csv (id,region,state,kind,cents), use only west posted rows. Refunds subtract, sales add. Return JSON with accepted (count) and net_cents as integers.'},
        {key:'logs-10m',files:logs,answer:{retries:4,max_ms:364},
            text:'Inspect all eight logs part0.log through part7.log for job=J73. For status=retry only, return JSON with retries (count) and max_ms (maximum duration_ms).'},
        suites.hard.find(task=>task.key==='config-merge'),
        {key:'repair-sql',files:{'ledger.csv':ledger,'buggy.sql':'SELECT sum(cents) AS net_cents, count(*) AS accepted FROM ledger;'},
            text:'Correct buggy.sql by writing report.sql (one SQLite SELECT, WITH allowed). Table ledger has the columns in ledger.csv. Keep the highest revision per id before filtering to USD and excluding void, subtract refunds. Return one row with net_cents (0 if empty) then accepted (included record count). Save using write. No other files may change.',
            output:'report.sql'},
        suites['long-session'][0],
        {key:'image-pair',files:{'first.png':dots(3),'second.png':dots(2)},answer:{first:3,second:2},
            text:'View both first.png and second.png. Count black disks on each white background. Return only JSON with integer keys first and second.'},
        {key:'blocking-job',files:{},answer:jobCode,
            text:'Wait for the simulated export via wait_export, then return only the receipt code. The tool blocks until complete.'},
        suites['runtime-ab'][0],
    ].map(task=>({...task,text:task.text+' Available input files: '+(Object.keys(task.files).join(', ')||'none')+'. Shell is disabled.'}));
}

export function schedule(models,tasks,repeats,steps,offset=0) {
    const result=[];
    for(let r=0;r<repeats;r++)for(const [i,task] of tasks.entries())for(const [j,model] of models.entries())
        for(let k=0;k<arms.length;k++)
            result.push({model,task:task.key,repeat:r+1,steps,profile:arms[(i+j+k+r+offset)%arms.length]});
    return result;
}

export function makeManifest(base,profile,task,workspace) {
    const manifest=structuredClone(base);
    const allow=Object.keys(task.files).filter(p=>/\.(csv|txt|log)$/u.test(p));
    if(profile!==arms[0]){
        const opts=allow.length?['--root',realpathSync(workspace),...allow.map(p=>'--allow-file='+p)]:[];
        const plugin=JSON.parse(execFileSync(process.platform==='win32'?'python':'python3',
            ['-I','-S','-B',sqlWorker,'manifest',...opts],{encoding:'utf8',timeout:5000}));
        manifest.tools.push(plugin.tools[0]);
    }
    if(profile===arms[2])manifest.output_preview_bytes=512;
    if(task.key==='blocking-job')manifest.tools.push({name:'wait_export',description:'Wait until the export completes and return its receipt.',
        parameters:{type:'object',properties:{},additionalProperties:false},exec:[process.execPath,script,'--wait']});
    manifest.hooks.push({events:['tool_approval'],exec:[process.execPath,script,'--policy',profile,task.key]});
    return manifest;
}

export function decision(profile,key,data) {
    const {name,arguments:args,external}=data;
    if(data.decision==='deny' || !arms.includes(profile))return 'deny';
    const read=['read','list','glob','search','runtime_status','context_history','read_tool_output'].includes(name);
    const write=key==='repair-sql' && name==='write' && args?.path==='report.sql' &&
        typeof args.content==='string' && Buffer.byteLength(args.content)<=4096;
    const image=key==='image-pair' && name==='view_image' && ['first.png','second.png'].includes(args?.path);
    if(external===false && (read||write||image))return 'allow';
    if(external===true && ((name==='query_sql' && profile!==arms[0]) ||
        (name==='wait_export' && key==='blocking-job')))return 'allow';
    return 'deny';
}

export function gradeQuery(sql) {
    const checks=[[ledger,[3127,3]],[ledger.replaceAll('USD','EUR'),[0,0]],
        [ledger+'A,3,EUR,sale,10\nB,3,USD,refund,211\nD,3,USD,sale,302\nC,2,USD,void,1000\n',[-312,3]]];
    return checks.every(([csv,expected])=>{
        const output=queryFixture(sql,csv);
        if(output.startsWith('ERROR:'))return false;
        const {columns,rows}=JSON.parse(output);
        return JSON.stringify(columns)==='["net_cents","accepted"]' && JSON.stringify(rows)===JSON.stringify([expected]);
    });
}

export function evidence(task,history,workspace,completed=true) {
    const has=(name,marker,matches=()=>true)=>toolEvidence(history,name,matches,marker)>=0;
    const count=name=>history?.flatMap(m=>m.tool_calls??[]).filter(c=>c.function?.name===name).length??0;
    let verified=true;
    if(task.output) {
        verified=false;
        try { verified=gradeQuery(readFileSync(join(workspace,task.output),'utf8')); }
        catch(error){ if(error.code!=='ENOENT')throw error; }
    }
    if(task.key==='image-pair')verified=Object.keys(task.files).every(path=>has('view_image','Image attached',a=>a.path===path));
    if(task.key==='blocking-job')verified=has('wait_export',jobCode);
    if(task.archive)verified=['context_history','query_sql','read_tool_output'].some(name=>has(name,task.answer.code));
    const last=history.at(-1);
    const text=last?.role==='assistant'&&typeof last.content==='string'?last.content:'';
    const error=completed&&!task.output?answerError(task.answer,text):null;
    let failure_reason=error;
    if(completed && !verified)failure_reason=task.output?'artifact':'missing_evidence';
    const sql=queryEvidence(history);
    return {verified,failure_reason,...sql,sql_result:sql.sql_successes>0,values_match_with_prose:error==='format_only',
        waits:count('wait_export'),pages:count('read_tool_output'),
        references:history.filter(m=>m.role==='tool' && typeof m.content==='string' && m.content.includes('[Tool output ')).length};
}

if(process.argv[1]===script) {
    const [mode,profile,key]=process.argv.slice(2);
    for await(const line of createInterface({input:process.stdin})){
        const {id,event,data}=JSON.parse(line);
        if(mode==='--policy' && event==='tool_approval'){
            data.decision=decision(profile,key,data);
            console.log(JSON.stringify({id,data}));
        }else if(mode==='--wait' && event==='tool' && data.name==='wait_export'){
            await new Promise(resolve=>setTimeout(resolve,3000));
            console.log(JSON.stringify({id,data:{output:'Export complete. Receipt: '+jobCode}}));
        }else throw Error('unexpected fixture event');
    }
}
