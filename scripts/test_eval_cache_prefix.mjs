import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {existsSync,mkdirSync,mkdtempSync,readFileSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {test} from 'node:test';
import {compare} from './compare_cache_prefix.mjs';

const script=fileURLToPath(new URL('./eval_cache_prefix.mjs',import.meta.url));
function comparableReports(){
    const meta={model:'gpt-6.2-sol',binary:'fixture',shared_prefix_bytes:26000,
        connection_worker_sha256:'a'.repeat(64),
        reference_rate_usd_per_million:{input:2,cached:0.1,output:10}};
    const run=(phase,cached,reference_usd)=>({phase,status:'passed',cache_paired:true,tokens:{input:1000,cached,output:5},reference_usd});
    return [
        {...meta,max_model_requests:4,runs:[run('cold_candidate',0,.00205),run('warm_candidate_1',0,.00205),
            run('warm_candidate_2',0,.00205),run('warm_candidate_3',0,.00205)]},
        {...meta,max_model_requests:3,session_mode:'same_session',runs:[run('initial',0,.00205),
            run('continuation_1',500,.0011),run('continuation_2',500,.0011)]},
    ];
}

test('comparison uses equal continuation windows, not unequal run totals',()=>{
    const result=compare(...comparableReports());
    assert.equal(result.comparison_kind,'descriptive_not_paired');
    assert.equal(result.compared_continuations_per_arm,2);
    assert.equal(result.fresh.full_report.runs,4);
    assert.equal(result.fresh.continuation.cache_hit_ratio,0);
    assert.equal(result.same_minus_fresh.continuation_cache_hit_ratio,0.5);
    assert.ok(Math.abs(result.same_minus_fresh.continuation_reference_usd - (-.0019))<1e-9);
});

test('separate counts without a verified pair cannot establish a cache delta',()=>{
    const [fresh,same]=comparableReports();
    delete same.runs[1].cache_paired;
    same.runs[2].cache_paired=false;
    const result=compare(fresh,same);
    assert.equal(result.same.continuation.cache_hit_ratio,null);
    assert.equal(result.same_minus_fresh.continuation_cache_hit_ratio,null);
    assert.equal(result.comparable_reference_cost,true);
});

test('partial pricing is a subtotal, not a comparable total',()=>{
    const [fresh,same]=comparableReports();
    same.runs[2].reference_usd=null;
    const result=compare(fresh,same);
    assert.equal(result.same.continuation.recorded_reference_usd,.0011);
    assert.equal(result.same.continuation.reference_usd,null);
    assert.equal(result.same.full_report.reference_usd,null);
    assert.equal(result.same_minus_fresh.continuation_reference_usd,null);
    assert.equal(result.comparable_cache_observation,true);
});

test('comparison preserves failures and never turns unknown usage into zero or savings',()=>{
    const [fresh,same]=comparableReports();
    same.runs=[{phase:'initial',status:'inconclusive',failure_stage:'before_model_submission',failure_kind:'connect_interrupted'}];
    delete fresh.binary;
    const result=compare(fresh,same);
    assert.equal(result.fresh.continuation.cache_hit_ratio,0);
    assert.equal(result.same.continuation.cache_hit_ratio,null);
    assert.equal(result.same_minus_fresh.continuation_cache_hit_ratio,null);
    assert.equal(result.same_minus_fresh.continuation_reference_usd,null);
    assert.equal(result.same.failures[0].failure_kind,'connect_interrupted');
    assert.ok(result.limitations.includes('same_window_incomplete'));
});

test('different worker builds prevent a delta even with identical host builds',()=>{
    const [fresh,same]=comparableReports();
    same.connection_worker_sha256='b'.repeat(64);
    const result=compare(fresh,same);
    assert.ok(result.limitations.includes('different_or_unrecorded_worker'));
    assert.equal(result.same_minus_fresh.continuation_cache_hit_ratio,null);
});
function fixture(t,{mode='partial'}={}){
    const root=mkdtempSync(join(tmpdir(),'i-cache-test-'));
    t.after(()=>rmSync(root,{recursive:true,force:true}));
    const executable=join(root,'fake-i'),configDir=join(root,'config'),report=join(root,'report.json');
    mkdirSync(configDir);
    const config=JSON.stringify({protocol:'responses',model:'gpt-6.2-sol',
        provider:{completion:'plugin',managed_connection:'chatgpt',exec:[executable]}});
    const proxy='{"chatgpt":"http://127.0.0.1:1234"}';
    writeFileSync(join(configDir,'config.json'),config);
    writeFileSync(join(configDir,'proxy.json'),proxy);
    const notes=join(root,'PRIVATE_MEMORY_MUST_NOT_BE_READ');
    writeFileSync(notes,'DO NOT SEND THIS');
    writeFileSync(executable,`#!/usr/bin/env node
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
if(process.argv[2]==='--build-version'){console.log('i 0.1.4 (build abcdef123456)');process.exit(0);}
const args=process.argv.slice(2),arg=key=>args[args.indexOf(key)+1],dir=arg('-C'),saved=path.join(dir,arg('--session-name'));
if(args.includes('--sessions')){console.log(fs.readFileSync(saved,'utf8'));process.exit(0);}
const cfg=JSON.parse(fs.readFileSync(arg('--config'),'utf8')),limit=cfg.managed_attempt_limit;
assert.equal(cfg.resources.max_requests,1);assert.equal(cfg.network_retries,limit-1);
assert.equal(args.includes('--use-memory'),false);assert.equal(args.includes('--no-project-instructions'),true);
assert.equal(args.at(-1).includes('DO NOT SEND THIS'),false);
const state=path.join(dir,'counter'),index=fs.existsSync(state)?Number(fs.readFileSync(state,'utf8')):0;
fs.writeFileSync(state,String(index+1));
const phase=process.env.FAKE_MODE,isFirst=index===0;
if(phase==='fresh')assert.equal(fs.existsSync(saved),false);
else if(!isFirst)assert.equal(fs.existsSync(saved),true);
const input=args.at(-1),long=input.includes('Synthetic cache fixture');
assert.equal(long,phase==='fresh'||isFirst);
const count=isFirst&&limit===2?2:1;
function finish(cancelled){
    const failed=cancelled||phase==='partial'&&index===1;
    const network={managed_worker_attempts:count,managed_attempt_limit:limit,safe_retries:count-1,
        attempts:count===2?[{stage:'before_model_submission',failure_kind:'connect_interrupted'},{stage:'worker_reply_received'}]:
            [{stage:failed?'submission_unknown':'worker_reply_received'}]};
    assert.deepEqual(cfg.resources.rates[cfg.model],{input:2,cached:0.1,output:10});
    const field=tokens=>({tokens,reported_responses:tokens===null?0:1});
    const cached=failed?null:isFirst?0:500;
    const output=failed||phase==='fresh'&&index===1?null:4;
    // A provider can report all three token totals but omit cache write pricing.
    const priced=output!==null && !(phase==='fresh'&&index===2);
    fs.writeFileSync(arg('--task-report'),JSON.stringify({version:1,model:cfg.model,status:failed?'failed':'completed',
        network:phase==='unverified'?null:network,usage:{
        responses:failed?0:1,input:field(failed?null:1000),cached_input:field(cached),output:field(output),
        cache_hit:failed||phase==='fresh'&&index===2
            ?{paired_responses:0,input_tokens:0,cached_input_tokens:0}
            :{paired_responses:1,input_tokens:1000,cached_input_tokens:cached},
        resources:{requests:1,priced_responses:priced?1:0,estimated_usd:priced?((1000-cached)*2+cached*.1+40)/1e6:null}
    }}));
    console.error('[task resources: '+JSON.stringify({requests:1,network,
        ...(failed&&!cancelled?{diagnostic_phase:'response_body'}:{})})+']');
    if(!failed)fs.writeFileSync(saved,JSON.stringify([{role:'assistant',content:input.split('label: ').at(-1)}]));
    process.exitCode=failed?1:0;
    if(phase==='worker_changed')fs.appendFileSync(process.argv[1],'// changed');
}
if(phase==='cancel'){
    fs.writeFileSync(path.join(process.env.I_CONFIG_DIR,'waiting'),'');
    const timer=setInterval(()=>{
        if(fs.existsSync(process.env.I_CONSOLE_CANCEL_FILE)){clearInterval(timer);finish(true);}
    },15);
}else finish(false);
`,{mode:0o700});
    const env={...process.env,I_CONFIG_DIR:configDir,FAKE_MODE:mode};
    return {env,report,configDir,exe:executable,verifyUnchanged(){
        assert.equal(readFileSync(join(configDir,'config.json'),'utf8'),config);
        assert.equal(readFileSync(join(configDir,'proxy.json'),'utf8'),proxy);
        assert.equal(readFileSync(notes,'utf8'),'DO NOT SEND THIS');
    }};
}

test('live entry requires an explicit total attempt budget',()=>{
    const result=spawnSync(process.execPath,[script,'--run','missing-executable'],{encoding:'utf8'});
    assert.equal(result.status,2);assert.match(result.stderr,/--attempt-budget N/u);
});

test('three-turn fresh mode matches the same-session comparison window',()=>{
    const plan=spawnSync(process.execPath,[script,'--plan','--turns','3','--attempt-budget','3'],{encoding:'utf8'});
    assert.equal(plan.status,0,plan.stderr);
    const {max_model_requests,max_managed_attempts,order}=JSON.parse(plan.stdout);
    assert.equal(max_model_requests,3);
    assert.equal(max_managed_attempts,3);
    assert.deepEqual(order,['cold_candidate','warm_candidate_1','warm_candidate_2']);
});

test('worker changes stop the run after preserving the completed attempt', {skip:process.platform==='win32'},t=>{
    const f=fixture(t,{mode:'worker_changed'});
    const result=spawnSync(process.execPath,[script,'--run',f.exe,'--attempt-budget','4','--report',f.report],
        {env:f.env,encoding:'utf8',timeout:10000});
    assert.equal(result.status,1,result.stderr);
    const report=JSON.parse(readFileSync(f.report,'utf8'));
    assert.match(report.connection_worker_sha256,/^[a-f0-9]{64}$/u);
    assert.equal(report.integrity_error,'connection_worker_changed');
    assert.equal(report.managed_attempts_observed,1);
    assert.equal(report.runs[0].status,'worker_identity_unverified');
    f.verifyUnchanged();
});

test('same-session failure preserves completed rows and the attempt budget', {skip:process.platform==='win32'},t=>{
    const f=fixture(t);
    const result=spawnSync(process.execPath,[script,'--run',f.exe,'--same-session','--attempt-budget','4','--report',f.report],
        {env:f.env,encoding:'utf8',timeout:10000});
    assert.equal(result.status,1,result.stderr);
    const report=JSON.parse(readFileSync(f.report,'utf8'));
    assert.equal(report.status,'incomplete');
    assert.equal(report.binary,'i 0.1.4 (build abcdef123456)');
    assert.equal(report.managed_attempts_observed,3);
    assert.equal(report.managed_attempts_reserved,3);
    assert.deepEqual(report.runs.map(run=>[run.status,run.cache_observation,run.attempt_limit]),[
        ['passed','reported_zero',2],['inconclusive','unknown',1],
    ]);
    assert.equal(report.usage.cold.cache_hit_ratio,0);
    assert.equal(report.usage.warm.cache_hit_ratio,null);
    assert.equal(report.runs[0].network.attempts[0].failure_kind,'connect_interrupted');
    assert.equal(report.runs[1].diagnostic_phase,'response_body');
    assert.equal(report.runs[1].failure_stage,'unknown');
    f.verifyUnchanged();
});

test('fresh-session comparison distinguishes missing cost from reported cache hit', {skip:process.platform==='win32'},t=>{
    const f=fixture(t,{mode:'fresh'});
    const result=spawnSync(process.execPath,[script,'--run',f.exe,'--attempt-budget','4','--report',f.report],
        {env:f.env,encoding:'utf8',timeout:10000});
    assert.equal(result.status,0,result.stderr);
    const report=JSON.parse(result.stdout);
    assert.deepEqual(JSON.parse(readFileSync(f.report,'utf8')),report);
    assert.equal(report.managed_attempts_observed,4);
    assert.equal(report.usage.warm.cache_hit_ratio,0.5);
    assert.equal(report.usage.warm.metered,2);
    assert.equal(report.usage.warm.cache_paired_input,2000);
    assert.equal(report.usage.warm.input,3000);
    assert.equal(report.runs[1].reference_usd,null);
    assert.equal(report.runs[2].reference_usd,null);
    assert.equal(report.usage.warm.priced,1);
    assert.equal(report.usage.warm.recorded_reference_usd,.00109);
    assert.equal(report.usage.warm.reference_usd,null);
    f.verifyUnchanged();
});

test('existing report is never overwritten or used to launch a run', {skip:process.platform==='win32'},t=>{
    const f=fixture(t,{mode:'cancel'});
    writeFileSync(f.report,'keep this report');
    const result=spawnSync(process.execPath,[script,'--run',f.exe,'--attempt-budget','4','--report',f.report],
        {env:f.env,encoding:'utf8',timeout:5000});
    assert.equal(result.status,1);
    assert.match(result.stderr,/EEXIST/u);
    assert.equal(readFileSync(f.report,'utf8'),'keep this report');
    assert.equal(existsSync(join(f.configDir,'waiting')),false);
    f.verifyUnchanged();
});

test('missing attempt accounting retains the reservation and stops before a second task', {skip:process.platform==='win32'},t=>{
    const f=fixture(t,{mode:'unverified'});
    const result=spawnSync(process.execPath,[script,'--run',f.exe,'--same-session','--attempt-budget','4','--report',f.report],
        {env:f.env,encoding:'utf8',timeout:10000});
    assert.equal(result.status,1,result.stderr);
    const report=JSON.parse(readFileSync(f.report,'utf8'));
    assert.equal(report.managed_attempts_observed,0);
    assert.equal(report.managed_attempts_reserved,2);
    assert.deepEqual(report.runs.map(run=>run.status),['attempt_accounting_unverified']);
    f.verifyUnchanged();
});

test('interrupt cancels through the child marker and persists a cancelled report', {skip:process.platform==='win32'},async t=>{
    const f=fixture(t,{mode:'cancel'});
    const child=spawn(process.execPath,[script,'--run',f.exe,'--same-session','--attempt-budget','3','--report',f.report],
        {env:f.env,stdio:'ignore'});
    const exited=new Promise(resolve=>child.once('close',resolve));
    t.after(()=>{if(child.exitCode===null)child.kill('SIGKILL');});
    const deadline=Date.now()+5000;
    while(!existsSync(join(f.configDir,'waiting'))){
        assert.ok(Date.now()<deadline,'fixture did not start');await new Promise(resolve=>setTimeout(resolve,25));
    }
    const pending=JSON.parse(readFileSync(f.report,'utf8'));
    assert.equal(pending.runs[0].status,'in_progress');
    assert.equal(pending.managed_attempts_reserved,1);
    child.kill('SIGINT');
    assert.equal(await exited,1);
    const report=JSON.parse(readFileSync(f.report,'utf8'));
    assert.equal(report.status,'cancelled');
    assert.equal(report.runs.length,1);
    assert.equal(report.managed_attempts_observed,1);
    f.verifyUnchanged();
});
