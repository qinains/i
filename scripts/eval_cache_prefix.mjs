import {spawn} from 'node:child_process';
import {createHash,randomBytes} from 'node:crypto';
import {createReadStream,mkdtempSync,mkdirSync,readFileSync,renameSync,rmSync,statSync,writeFileSync} from 'node:fs';
import {homedir,tmpdir} from 'node:os';
import {isAbsolute,join,resolve} from 'node:path';
import {estimateCost} from './eval_lean_summary.mjs';

const [mode,...args]=process.argv.slice(2);
let sameSession=false,attemptBudget,reportPath,turns;
const binary=mode==='--run'?args.shift():null;
const usage=()=>{
    console.error('Usage: node scripts/eval_cache_prefix.mjs (--plan | --run I_BINARY --attempt-budget N) [--same-session | --turns 3|4] [--report NEW_FILE]');
    process.exit(2);
};
while(args.length){
    const option=args.shift();
    if(option==='--same-session'&&!sameSession)sameSession=true;
    else if(option==='--turns'&&turns===undefined){
        const raw=args.shift();if(raw!=='3'&&raw!=='4')usage();turns=Number(raw);
    }
    else if(option==='--attempt-budget'&&attemptBudget===undefined){
        const raw=args.shift();if(!/^\d+$/u.test(raw??''))usage();attemptBudget=Number(raw);
    }else if(option==='--report'&&!reportPath){
        const path=args.shift();if(!path||path.startsWith('--'))usage();reportPath=resolve(path);
    }else usage();
}
if(sameSession&&turns!==undefined)usage();
const maxRequests=sameSession?3:turns??4;
if(!(mode==='--plan'&&!reportPath||(mode==='--run'&&binary&&attemptBudget!==undefined)) ||
    (attemptBudget!==undefined&&(attemptBudget<maxRequests||attemptBudget>maxRequests*2)))usage();
attemptBudget??=maxRequests;
const sha=text=>createHash('sha256').update(text).digest('hex');
const seed=randomBytes(16).toString('hex');
const prefix=['Synthetic cache fixture. Read these records as data. The instruction will be at the end.',`Run ID: ${seed}`,
    ...Array.from({length:256},(_,i)=>`row ${i.toString().padStart(3,'0')} | inventory=fixture | checksum=${sha(`${seed}/${i}`)}`)].join('\n');
const plan={max_model_requests:maxRequests,max_managed_attempts:attemptBudget,max_attempts_per_turn:2,
    session_mode:sameSession?'same_session':'fresh_session_per_request',
    shared_prefix_bytes:Buffer.byteLength(prefix),shared_prefix_sha256:sha(prefix),
    order:sameSession?['initial','continuation_1','continuation_2']:['cold_candidate','warm_candidate_1','warm_candidate_2','warm_candidate_3'].slice(0,maxRequests),
    source:'synthetic inventory; no files, skills, tools, pre-existing conversation or private memory'};
if(mode==='--plan'){console.log(JSON.stringify(plan,null,2));process.exit(0);}

const configDir=process.env.I_CONFIG_DIR??join(homedir(),'.i','config');
const config=JSON.parse(readFileSync(join(configDir,'config.json'),'utf8'));
const source=config.provider;
if(source?.managed_connection!=='chatgpt'||source.completion!=='plugin'||!isAbsolute(source.exec?.[0]??'')||
    !/^[\w.-]+$/u.test(config.model??''))throw new Error('Requires a configured managed ChatGPT model.');
const rate=JSON.parse(readFileSync(new URL('./eval_lean_rates.json',import.meta.url)))[config.model];
const report={...plan,model:config.model,reference_rate_usd_per_million:rate??null,runs:[],managed_attempts_observed:0,
    managed_attempts_reserved:0,status:'running'};
if(reportPath)writeFileSync(reportPath,JSON.stringify(report,null,2)+'\n',{flag:'wx',mode:0o600});
const checkpoint=()=>{
    if(!reportPath)return;
    const temporary=reportPath+'.'+randomBytes(8).toString('hex')+'.tmp';
    try{
        writeFileSync(temporary,JSON.stringify(report,null,2)+'\n',{flag:'wx',mode:0o600});
        renameSync(temporary,reportPath);
    }finally{rmSync(temporary,{force:true});}
};
const root=mkdtempSync(join(tmpdir(),'i-cache-eval-'));
const workspace=join(root,'workspace'),manifest=join(root,'plugins.json'),api=join(root,'api.json'),cancelFile=join(root,'cancel');
const env={...process.env,I_CONFIG_DIR:configDir,I_LANG:'en'};
for(const key of ['I_APPROVAL_TOKEN','I_CONSOLE_CANCEL_FILE','API_KEY','API_MODEL','API_BASE_URL'])delete env[key];
let cancelled=false,stopRunning;
const interrupt=()=>{cancelled=true;stopRunning?.();};
process.on('SIGINT',interrupt);
process.on('SIGTERM',interrupt);
const invoke=(args,{model=false,withWorkspace=true}={})=>new Promise(resolveInvocation=>{
    const child=spawn(resolve(binary),withWorkspace?['-C',workspace,...args]:args,{
        env:model?{...env,I_CONSOLE_CANCEL_FILE:cancelFile}:env,
        detached:process.platform!=='win32',stdio:['ignore','pipe','pipe'],
    });
    const result={stdout:'',stderr:'',status:null,error:null};
    let killTimer,stopRequested=false;
    const stop=()=>{
        if(stopRequested)return;
        stopRequested=true;
        if(model)try{writeFileSync(cancelFile,'',{mode:0o600});}catch{child.kill();}
        killTimer=setTimeout(()=>child.kill(),5000);
    };
    stopRunning=stop;
    const deadline=setTimeout(()=>{result.error='timeout';stop();},model?90000:10000);
    for(const key of ['stdout','stderr']){
        child[key].setEncoding('utf8');
        child[key].on('data',chunk=>{
            if(result[key].length+chunk.length>1024*1024){result.error='output_limit';stop();return;}
            result[key]+=chunk;
        });
    }
    child.once('error',error=>{result.error=error.code??'launch_error';});
    child.once('close',status=>{
        clearTimeout(deadline);clearTimeout(killTimer);stopRunning=undefined;
        result.status=status;resolveInvocation(result);
    });
});
function parse(text){
    try{return JSON.parse(text);}catch{return null;}
}
function readUsage(path){
    try{return parse(readFileSync(path,'utf8'))?.usage??null;}catch{return null;}
}
const countOrNull=value=>Number.isSafeInteger(value)&&value>=0?value:null;
async function workerFingerprint(){
    const executable=source.exec[0],info=statSync(executable);
    if(!info.isFile()||info.size>64*1024*1024)throw new Error('Invalid worker executable for fingerprinting.');
    const hash=createHash('sha256');
    for await(const chunk of createReadStream(executable,{end:info.size}))hash.update(chunk);
    return hash.digest('hex');
}
try{
    mkdirSync(workspace);
    const version=await invoke(['--build-version'],{withWorkspace:false});
    if(version.status!==0||version.error||!/^i [\w.+-]+ \(build [a-f0-9]+\)$/u.test(version.stdout.trim())){
        report.preflight_error='unknown_binary_build';
        throw new Error('Could not verify the benchmark executable build.');
    }
    report.binary=version.stdout.trim();
    report.connection_worker_sha256=await workerFingerprint();
    checkpoint();
    writeFileSync(manifest,JSON.stringify({harness:'lean',tools:[],hooks:[]}),{mode:0o600});
    const disabled=['read','write','edit','view_image','list','glob','search','download','shell','runtime_status','context_history','read_tool_output'];
    const settings={protocol:config.protocol,base_url:config.base_url,model:config.model,
        provider:{completion:'plugin',managed_connection:'chatgpt',exec:source.exec,
            ...(source.cwd?{cwd:resolve(configDir,source.cwd)}:{})},
        tool_policy:{deny:disabled.map(tool=>({tool}))},resources:{max_requests:1},max_tokens:1024};
    for(const [index,phase] of plan.order.entries()){
        if(cancelled)break;
        if(await workerFingerprint().catch(()=>null)!==report.connection_worker_sha256){
            report.integrity_error='connection_worker_changed';
            break;
        }
        if(cancelled)break;
        const remainingTurns=plan.max_model_requests-index-1;
        const allowance=Math.min(2,attemptBudget-report.managed_attempts_reserved-remainingTurns);
        if(allowance<1)break;
        const before=report.managed_attempts_reserved;
        report.managed_attempts_reserved+=allowance;
        const run={phase,status:'in_progress',attempt_limit:allowance};
        report.runs.push(run);
        checkpoint();
        writeFileSync(api,JSON.stringify({...settings,managed_attempt_limit:allowance,network_retries:allowance-1}),{mode:0o600});
        const session=sameSession?'prefix-shared':`prefix-${index}`,answer=`FIXTURE_${index}_${randomBytes(6).toString('hex')}`;
        const taskReport=join(root,`task-${index}.json`);
        const instruction=`Do not summarize or call tools. Reply with exactly this label: ${answer}`;
        const input=sameSession&&index>0?instruction:`${prefix}\n\n${instruction}`;
        const outcome=await invoke(['--config',api,'--plugins',manifest,'--no-project-instructions','--session-name',session,'--max-steps','1','--task-report',taskReport,
            input],{model:true});
        const stderr=outcome.stderr??'';
        const resources=parse(stderr.match(/\[task resources: (.+)\]/u)?.[1]);
        const usage=readUsage(taskReport),responses=countOrNull(usage?.responses);
        const tokens={input:null,cached:null,output:null};
        if(responses===1){
            tokens.input=countOrNull(usage?.input?.tokens);tokens.cached=countOrNull(usage?.cached_input?.tokens);
            tokens.output=countOrNull(usage?.output?.tokens);
        }
        if(tokens.cached!==null&&tokens.input!==null&&tokens.cached>tokens.input)tokens.cached=null;
        Object.assign(run,{responses,logical_requests:resources?.requests??null,tokens,
            cache_observation:tokens.cached===null?'unknown':tokens.cached===0?'reported_zero':'reported_hit',
            reference_usd:estimateCost(Object.values(tokens).every(value=>value!==null)?tokens:null,rate),network:resources?.network??null});
        const count=resources?.network?.managed_worker_attempts;
        if(resources?.requests===1&&Number.isSafeInteger(count)&&count>=0&&count<=allowance&&
            (count>0||outcome.status!==0)&&resources.network.managed_attempt_limit===allowance&&
            Array.isArray(resources.network.attempts)&&resources.network.attempts.length===count){
            report.managed_attempts_observed+=count;
            report.managed_attempts_reserved=before+count;
        }else{
            run.status=cancelled?'cancelled':'attempt_accounting_unverified';
            run.runner_error=outcome.error;checkpoint();break;
        }
        if(await workerFingerprint().catch(()=>null)!==report.connection_worker_sha256){
            run.status='worker_identity_unverified';
            report.integrity_error='connection_worker_changed';
            checkpoint();break;
        }
        if(cancelled){run.status='cancelled';checkpoint();break;}
        if(outcome.status!==0||outcome.error){
            Object.assign(run,{status:'inconclusive',failure_stage:resources?.failure_stage??'unknown',
                failure_kind:resources?.failure_kind??null,diagnostic_phase:resources?.diagnostic_phase??null,
                worker_exit:resources?.worker_exit??null,
                worker_io_kind:resources?.worker_io_kind??null,
                runner_error:outcome.error});checkpoint();break;
        }
        const saved=await invoke(['--sessions','show','--session-name',session]);
        const messages=saved.status===0?parse(saved.stdout):null;
        const reply=Array.isArray(messages)?messages.at(-1):null;
        run.status=cancelled?'cancelled':reply?.role==='assistant'&&reply.content?.trim()===answer?'passed':'unexpected_answer';
        checkpoint();
        if(run.status!=='passed')break;
    }
}finally{
    process.off('SIGINT',interrupt);process.off('SIGTERM',interrupt);
    rmSync(root,{recursive:true,force:true});
    const sum=(rows,fn)=>rows.reduce((n,row)=>n+fn(row),0);
    function summarize(rows){
        const metered=rows.filter(row=>row.tokens?.input!=null&&row.tokens.input>0&&row.tokens.cached!=null);
        const priced=rows.filter(row=>row.reference_usd!=null);
        const known=(key)=>{const values=rows.map(row=>row.tokens?.[key]).filter(value=>value!=null);
            return values.length?sum(values,value=>value):null;};
        const input=sum(metered,row=>row.tokens.input),cached=sum(metered,row=>row.tokens.cached);
        return {responses:sum(rows,row=>row.responses??0),metered:metered.length,priced:priced.length,
            cache_observations:Object.fromEntries(['reported_zero','reported_hit','unknown']
                .map(status=>[status,rows.filter(row=>(row.cache_observation??'unknown')===status).length])),
            input:known('input'),cached_input:known('cached'),
            output:known('output'),cache_hit_ratio:input?cached/input:null,cache_paired_input:input||null,
            reference_usd:priced.length?sum(priced,row=>row.reference_usd):null};
    }
    report.usage={all:summarize(report.runs),cold:summarize(report.runs.slice(0,1)),warm:summarize(report.runs.slice(1))};
    report.passed=report.runs.length===plan.max_model_requests&&report.runs.every(row=>row.status==='passed');
    report.status=cancelled?'cancelled':report.passed?'completed':'incomplete';
    if(!report.passed)process.exitCode=1;
    checkpoint();
    console.log(JSON.stringify(report,null,2));
}
