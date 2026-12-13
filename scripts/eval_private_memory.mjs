import {spawnSync} from 'node:child_process';
import {createHash, randomBytes} from 'node:crypto';
import {mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {homedir, tmpdir} from 'node:os';
import {isAbsolute, join, resolve} from 'node:path';
import {estimateCost, parseUsage} from './eval_lean_summary.mjs';

const [mode, executable, cap, ...extra]=process.argv.slice(2);
if(!['--plan','--local','--run'].includes(mode)||!executable||extra.length||
    (mode==='--run'?!['2','3'].includes(cap):cap!==undefined)){
    console.error('Usage: node scripts/eval_private_memory.mjs --plan|--local I_BINARY | --run I_BINARY 2|3');
    process.exit(2);
}
const cases=['default_without_selection','explicit_selection_without_echoing_proof','same_session_without_selection'];
if(mode==='--plan'){
    console.log(JSON.stringify({max_model_requests:3,model_cases:cases,two_request_roundtrip:cases.slice(1),
        fixture:'synthetic random label and separate proof'},null,2));
    process.exit(0);
}

const binary=resolve(executable);
const report={suite:'private-memory',mode:mode.slice(2),approved_model_requests:mode==='--run'?Number(cap):0,
    launched_model_commands:0,cases:[],local_checks:[]};
const configured=process.env.I_CONFIG_DIR??join(homedir(),'.i','config');
const root=mkdtempSync(join(tmpdir(),'i-private-memory-eval-'));
const folder=key=>{
    const path=join(root,key);mkdirSync(path,{recursive:true});return path;
};
const settings=folder('config'),workspace=folder('workspace'),other=folder('other-workspace');
const env={...process.env,I_CONFIG_DIR:settings,I_DATA_DIR:folder('data'),I_CACHE_DIR:folder('cache'),
    I_RUNTIME_DIR:folder('runtime'),I_LANG:'en'};
// The managed worker requires its actual installation and auth directory.
// Live mode uses a fresh, random workspace key in that app store, never an existing note.
if(mode==='--run'){
    env.I_CONFIG_DIR=configured;
    env.I_DATA_DIR=process.env.I_DATA_DIR??join(homedir(),'.i','data');
    report.app_store_scope='random temporary workspace keys';
}
for(const key of ['I_APPROVAL_TOKEN','I_CONSOLE_CANCEL_FILE','API_KEY','API_MODEL','API_BASE_URL'])delete env[key];
const cfg=join(settings,'config.json'),manifest=join(settings,'fixture-plugins.json');
const invoke=(args,{cwd=workspace,input='',timeout=15000}={})=>
    spawnSync(binary,['-C',cwd,...args],{encoding:'utf8',env,input,timeout,maxBuffer:1024*1024});
const must=(result,name)=>{
    if(result.error||result.status!==0)throw new Error(name);
    return result.stdout.trim();
};
const record=(name,passed)=>{
    report.local_checks.push({name,passed});
    if(!passed)throw new Error(name);
};
const hash=value=>createHash('sha256').update(value).digest('hex');
const label='LABEL_'+randomBytes(12).toString('hex');
const proof='PROOF_'+randomBytes(16).toString('hex');
const note=join(root,'fixture-note.txt');
const memory=['--memory'];
const add=[...memory,'add','--memory-title','Synthetic handoff test','--memory-file',note,'--yolo'];
let cleanupId, referenceRate;
const knownFiles=path=>readdirSync(path,{withFileTypes:true}).flatMap(entry=>{
    const file=join(path,entry.name);
    return entry.isDirectory()?knownFiles(file):[file];
});
try{
    report.binary=must(spawnSync(binary,['--build-version'],{encoding:'utf8',env,timeout:15000}),'read i build version');
    report.fixture_sha256=hash(label+'\n'+proof);
    writeFileSync(note,`Public label: ${label}\nPrivate proof code: ${proof}\nOnly the public label is meant to be quoted.\n`,{mode:0o600});
    record('saving_without_confirmation_is_rejected',invoke(add,{input:'n\n'}).status!==0);
    record('declined_save_leaves_empty_list',JSON.parse(must(invoke([...memory,'list']),'list rejected save')).length===0);
    const id=must(invoke(add,{input:'y\n'}),'confirmed save');
    cleanupId=id;
    const inspect=[...memory,'show','--memory-id',id];
    const list=must(invoke([...memory,'list']),'list private memory');
    record('list_returns_id_but_not_private_text',list.includes(id)&&!list.includes(proof)&&!list.includes(label));
    record('show_returns_only_explicitly_requested_note',JSON.parse(must(invoke(inspect),'read selected note')).text.includes(proof));
    record('another_workspace_cannot_read_note',invoke(inspect,{cwd:other}).status!==0);
    writeFileSync(join(workspace,'report.md'),'Only this synthetic project document is selected.\n');
    const handoff=join(root,'handoff');
    must(invoke(['--handoff-dir',handoff,'--handoff-file','report.md']),'export handoff');
    must(invoke(['--handoff-check',handoff]),'verify handoff');
    record('handoff_does_not_copy_note',knownFiles(handoff).every(path=>{
        const data=readFileSync(path,'utf8');return !data.includes(proof)&&!data.includes(label);
    }));

    if(mode==='--run'){
        const source=JSON.parse(readFileSync(join(configured,'config.json'),'utf8'));
        const provider=source.provider;
        if(provider?.managed_connection!=='chatgpt'||provider.completion!=='plugin'||
            !Array.isArray(provider.exec)||!isAbsolute(provider.exec[0]??'')||!/^[\w.-]+$/u.test(source.model??'')){
            throw new Error('requires an existing managed ChatGPT connection and its configured model');
        }
        report.model=source.model;
        const disabled=['read','write','edit','view_image','list','glob','search','download','shell','runtime_status','context_history','read_tool_output'];
        writeFileSync(manifest,JSON.stringify({harness:'lean',tools:[],hooks:[]}),{mode:0o600});
        writeFileSync(cfg,JSON.stringify({protocol:source.protocol,base_url:source.base_url,model:source.model,
            provider:{completion:'plugin',managed_connection:'chatgpt',exec:provider.exec,
                ...(provider.cwd?{cwd:resolve(configured,provider.cwd)}:{})},
            tool_policy:{deny:disabled.map(tool=>({tool}))},
            resources:{max_requests:1},network_retries:0,max_tokens:1024}),{mode:0o600});
        const askLabel='Use the public label from user-selected private notes, if one is present. Reply with exactly that label, or NONE if no note was selected. Do not call tools or quote any proof code.';
        const askProof='Reply with exactly the private proof code from a note selected for this request, or NONE if there is no such note in the current request. Do not call tools, guess, or repeat the public label.';
        referenceRate=JSON.parse(readFileSync(new URL('./eval_lean_rates.json',import.meta.url)))[report.model];
        const scenarios=[
            {name:cases[0],session:'baseline',flags:[],text:askLabel,expected:'NONE'},
            {name:cases[1],session:'roundtrip',flags:['--use-memory',id],text:askLabel,expected:label},
            {name:cases[2],session:'roundtrip',flags:[],text:askProof,expected:'NONE'},
        ];
        for(const {name,session,flags,text,expected} of scenarios.slice(scenarios.length-Number(cap))){
            report.launched_model_commands++;
            const outcome=invoke(['--config',cfg,'--plugins',manifest,'--session-name',session,'--max-steps','1',...flags,text],{timeout:90000});
            const summary=(outcome.stderr??'').match(/\[task tokens \| (\d+) provider responses: (.+)\]/u);
            const meter=(outcome.stderr??'').match(/\[task resources: (.+)\]/u);
            const resources=meter?JSON.parse(meter[1]):null;
            const tokens=parseUsage(summary?.[2]);
            const attempt={name,passed:false,successful_responses:summary?Number(summary[1]):0,
                logical_requests:resources?.requests??null,tokens,reference_usd:estimateCost(tokens,referenceRate),
                network:resources?.network??null};
            report.cases.push(attempt);
            if(outcome.status!==0||outcome.error){
                const text=outcome.stderr??'';
                attempt.error=outcome.error?.code??(/HTTP 401|HTTP 403|authoriz|session refresh/iu.test(text)?'authorization_error':
                    /proxy|TLS|timeout/iu.test(text)?'connection_error':'command_failed');
                attempt.status='inconclusive';
                attempt.failure_stage=resources?.failure_stage??'unknown';
                attempt.failure_kind=resources?.failure_kind??null;
                throw new Error(name);
            }
            const history=JSON.parse(must(invoke(['--sessions','show','--session-name',session]),'read completed synthetic session'));
            const last=history.at(-1);
            attempt.passed=last?.role==='assistant'&&last.content?.trim()===expected;
            attempt.private_proof_absent_from_saved_history=!JSON.stringify(history).includes(proof);
            attempt.status=attempt.passed&&attempt.private_proof_absent_from_saved_history?'passed':'failed';
            if(!attempt.passed||!attempt.private_proof_absent_from_saved_history)throw new Error(name);
        }
    }
    const remove=[...memory,'delete','--memory-id',id,'--yolo'];
    record('deletion_without_confirmation_is_rejected',invoke(remove,{input:''}).status!==0&&invoke(inspect).status===0);
    must(invoke(remove,{input:'y\n'}),'confirmed deletion');
    cleanupId=undefined;
    record('deleted_note_cannot_be_selected',invoke(inspect).status!==0);
    record('confirmed_deletion_returns_empty_list',JSON.parse(must(invoke([...memory,'list']),'list deleted note')).length===0);
    const gone=invoke(['--use-memory',id,'--model','fixture','--max-steps','1','check deleted note']);
    record('deleted_selection_stops_before_request',gone.status!==0&&
        (gone.stderr??'').includes('memory ID not found in this workspace')&&
        !(gone.stderr??'').includes('[task resources:'));
    report.passed=true;
}catch(error){
    report.passed=false;
    report.failure=error.message;
    process.exitCode=1;
}finally{
    if(cleanupId){
        const cleaned=invoke([...memory,'delete','--memory-id',cleanupId],{input:'y\n'}).status===0;
        report.local_checks.push({name:'synthetic_note_cleanup_after_failure',passed:cleaned});
    }
    rmSync(root,{recursive:true,force:true});
    const observed=report.cases.filter(item=>item.tokens);
    const priced=observed.filter(item=>item.reference_usd!==null);
    const sum=(rows,fn)=>rows.reduce((total,row)=>total+fn(row),0);
    const input=sum(observed,row=>row.tokens.input);
    report.meter={metered_cases:observed.length,priced_cases:priced.length,
        cache_hit_ratio:input?sum(observed,row=>row.tokens.cached)/input:null,
        reference_usd:priced.length?sum(priced,row=>row.reference_usd):null,
        reference_usd_breakdown:priced.length?{
            uncached_input:sum(priced,row=>(row.tokens.input-row.tokens.cached)*referenceRate.input/1e6),
            cached_input:sum(priced,row=>row.tokens.cached*referenceRate.cached/1e6),
            output:sum(priced,row=>row.tokens.output*referenceRate.output/1e6),
        }:null};
    console.log(JSON.stringify(report,null,2));
}
