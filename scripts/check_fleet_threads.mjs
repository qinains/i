// Real CLI, temporary desktop, no credentials. Each pipe is a single worker slot.
// Compare the same cases with each binary, including versions without control:
// node scripts/check_fleet_threads.mjs target/debug/i 128 --measure [all|local|static|dynamic|fault]
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {createInterface} from 'node:readline';
import {mkdtempSync,writeFileSync,readFileSync,mkdirSync,rmSync,readdirSync,statSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';

const binary=resolve(process.argv[2]??'target/debug/i');
const n=Number(process.argv[3]??100);
assert(Number.isInteger(n)&&n>=4&&n<=100_000);
const mode=process.argv[4], measure=mode==='--measure', scenario=process.argv[5]??'all';
assert([undefined,'--dynamic','--local-only','--both','--measure'].includes(mode));
assert(measure ? ['all','local','static','dynamic','fault'].includes(scenario) : process.argv[5]===undefined);
assert(!measure||['darwin','linux'].includes(process.platform),'RSS requires macOS or GNU /usr/bin/time');
const darwin=process.platform==='darwin';
const executable=measure?'/usr/bin/time':binary;
const prefix=measure?[...(darwin?['-l']:['-f','fleet_rss_kib=%M']),binary]:[];
let peakRss=0;
function sample(stderr){
    if(!measure)return;
    const rss=darwin?stderr.match(/^[ \t]*(\d+)\s+maximum resident set size/m):stderr.match(/^fleet_rss_kib=(\d+)/m);
    assert(rss&&Number(rss[1])>0,'missing /usr/bin/time RSS');
    peakRss=Math.max(peakRss,Number(rss[1])*(darwin?1:1024));
}
// Older binaries lack these fields. Unknown is not a zero-duration sample.
function totals(rows){
    if(!rows||rows.every(row=>row==null))return null;
    const result={};
    for(const key of ['elapsed_us','busy_us','queue_wait_us','lock_wait_us','wakeups']){
        assert(rows.every(row=>Number.isSafeInteger(row?.[key])&&row[key]>=0),key);
        result[key]=rows.reduce((sum,row)=>sum+row[key],0);
    }
    if(rows.some(row=>row.writer_queue_us!==undefined)){
        assert(rows.every(row=>Number.isSafeInteger(row.writer_queue_us)&&row.writer_queue_us>=0));
        result.writer_queue_us=rows.reduce((sum,row)=>sum+row.writer_queue_us,0);
    }
    assert(rows.every(r=>r.busy_us<=r.elapsed_us&&r.busy_ratio>=0&&r.busy_ratio<=1));
    result.busy_ratio=result.elapsed_us?result.busy_us/result.elapsed_us:null;
    return result;
}
// Include idle workers in Jain's denominator. Zero work has no distribution.
function localFairness(counts,expected){
    assert(counts.every(count=>Number.isSafeInteger(count)&&count>=0));
    const total=counts.reduce((sum,count)=>sum+count,0);
    assert.equal(total,expected,'local worker completions');
    const squares=counts.reduce((sum,count)=>sum+count**2,0);
    return {active:counts.filter(count=>count>0).length,
        peak_share:total?Math.max(...counts)/total:null,
        jain:total?total**2/(counts.length*squares):null};
}
const root=mkdtempSync(join(tmpdir(),'i-fleet-threads-'));
const env={HOME:root,I_LANG:'en',I_CONFIG_DIR:join(root,'config'),I_DATA_DIR:join(root,'data'),
    I_CACHE_DIR:join(root,'cache'),I_RUNTIME_DIR:join(root,'runtime')};
if(process.env.LLVM_PROFILE_FILE)env.LLVM_PROFILE_FILE=process.env.LLVM_PROFILE_FILE;
if(measure)env.LC_ALL='C';
const run=(args,input,fail=false)=>{
    const res=spawnSync(executable,[...prefix,'--fleet',...args],{cwd:root,env,encoding:'utf8',timeout:args[0]==='run'?600000:180000,
        input:input===undefined?'':JSON.stringify(input)});
    assert.ifError(res.error);
    assert.equal(res.status===0,!fail,JSON.stringify({args,stderr:res.stderr,status:res.status}));
    sample(res.stderr);
    return fail?res.stderr:JSON.parse(res.stdout);
};
const planFile=join(root,'plan.json');
const init=(name,tasks,spare=0,fail=false)=>{
    writeFileSync(planFile,JSON.stringify({version:1,context:'project',tasks,budget:tasks.length+spare,concurrency:name==='local'?128:32}));
    return run(['init',name,planFile],undefined,fail);
};
const agent=(id,payload)=>({id,op:'agent',instruction:'classify even or odd',input:String(payload)});
const policy=(enabled,requests=n+10)=>writeFileSync(join(env.I_CONFIG_DIR,'fleet.json'),JSON.stringify({
    global:{collaboration:enabled,requests,concurrency:128},models:{},min_quality:0,min_reliability:0,context_tokens:8192}));
const workers=new Set();
async function stream(slot,graph='reviewers',reply,observed){
    const child=spawn(executable,[...prefix,'--fleet','stream',graph,'slot-'+slot],{cwd:root,env,stdio:['pipe','pipe',measure?'pipe':'inherit']});
    workers.add(child);
    const exit=once(child,'close');
    let done=0,received,stderr='';
    child.stderr?.setEncoding('utf8').on('data',data=>{stderr+=data;});
    for await(const line of createInterface({input:child.stdout})){
        const frame=JSON.parse(line);
        if(!frame.ticket){
            received=frame.received;
            if(observed){
                if(frame.metrics)assert(['ready','temporary','human','finished'].includes(frame.availability));
                observed[slot]={metrics:frame.metrics,availability:frame.availability??null};
            }
            break;
        }
        assert(!('expected' in frame));
        assert.equal(frame.context,'project');
        if(!reply && frame.ticket.id>1)assert.equal(frame.dependencies.length,1);
        const result=reply?reply(frame):{answer:Number(frame.input)%2===0?'even':'odd'};
        child.stdin.write(JSON.stringify({ticket:frame.ticket,...result})+'\n');
        done++;
    }
    child.stdin.end();
    assert.equal((await exit)[0],0,stderr);
    sample(stderr);
    workers.delete(child);
    assert.equal(received,done);
    return done;
}
function observedStreams(slots){
    return {stream_metrics:totals(slots.map(s=>s.metrics)),availability:slots.map(s=>s.availability)};
}

async function dynamic(){
    const start=performance.now();
    const observed=[];
    const fanout=64;
    const parents=Math.ceil((n-1)/fanout);
    const spent=n+parents;
    policy(true,spent+2);
    writeFileSync(planFile,JSON.stringify({version:1,context:'project',tasks:[{...agent(1,1),expected:'verified'}],
        budget:spent+2,concurrency:128,expansion:{max_nodes:n,max_depth:4,max_fanout:fanout,
            deadline:Math.floor(Date.now()/1000)+3600,reserve:2,expected:'verified'}}));
    run(['init','tree',planFile]);
    // Breadth-first IDs are derived from the ticket, never from worker arrival order.
    const children=id=>{
        const first=fanout*(id-1)+2;
        return Array.from({length:Math.min(fanout,n-first+1)},(_,i)=>{
            const child=first+i;
            return child<=parents?agent(child,child):
                {id:child,op:'count',instruction:'FIXME',input:'FIXME '+child};
        });
    };
    const {ticket}=run(['pull','tree','root']);
    const proposal={ticket,tasks:children(1)};
    run(['expand','tree'],proposal);
    const snapshot=run(['status','tree']);
    run(['expand','tree'],proposal,true);
    assert.deepEqual(run(['status','tree']),snapshot);
    // Closing all pipes between phases forces a fresh process to reconstruct
    // the graph and budget from disk. No worker holds a ticket across restart.
    const split=await stream(0,'tree',frame=>{
        assert(!frame.expanded && frame.ticket.epoch===1);
        assert.equal(frame.dependencies.length,0);
        return {tasks:children(frame.ticket.id)};
    },observed);
    assert.equal(split+1,parents);
    const before=run(['status','tree']);
    assert.equal(before.nodes,n);
    assert.equal(before.budget.settled,parents);
    const local=run(['run','tree']);
    assert.equal(local.state.done,n-parents);
    assert(local.worker_peak>0&&local.worker_peak<=4);
    const merged=await stream(measure?1:0,'tree',frame=>{
        assert(frame.expanded && frame.ticket.epoch===2);
        assert.deepEqual(frame.dependencies,children(frame.ticket.id).map(t=>[t.id,t.op==='count'?'1':'verified']));
        return {answer:'verified'};
    },observed);
    assert.equal(merged,parents);
    const final=run(['status','tree']);
    assert.equal(final.complete,true);
    assert.deepEqual(final.state,{done:n});
    assert.deepEqual(final.budget,{available:2,reserved:0,settled:spent,unconfirmed:0});
    assert.equal(final.expansion.spare,0);
    return {n,dynamic_ms:Math.round(performance.now()-start),split:split+1,merged,
        ...(measure?{local_metrics:totals(local.metrics),local_fairness:localFairness(local.workers,n-parents),
            stream_workers:[split,merged],...observedStreams(observed)}:{}),
        local_workers:local.workers,worker_peak:local.worker_peak,peak:final.peak_leases,budget:final.budget};
}
function checkCommands(){
    const worker=input=>spawnSync(binary,['--fleet-local-worker'],{cwd:root,env,input,encoding:'utf8',timeout:5000});
    const frame=JSON.stringify([{op:'count',input:'xx',needle:'x'},{op:'sum',values:[1,2]}]);
    const replies=worker(frame+'\n'+frame+'\n');
    assert.equal(replies.status,0,replies.stderr);
    assert.equal(replies.stdout,'[2,3]\n[2,3]\n');
    assert.match(worker(frame).stderr,/invalid local frame/);
    assert.match(worker('[]\n').stderr,/invalid batch/);
    const offline=batch=>spawnSync(binary,['--fleet-offline-worker'],{cwd:root,env,
        input:JSON.stringify(batch)+'\n',encoding:'utf8',timeout:5000});
    assert.equal(offline([['mock-a',[2]],['mock-b',[2,3]],['exam-a',[3]]]).stdout,'[2,5,3]\n');
    for(const bad of [['mock-a',[1,2]],['mock-b',[1]],['other',[1]]]){
        const rejected=offline([['mock-a',[1]],bad]);
        assert.match(rejected.stderr,/unknown route/);
        assert.equal(rejected.stdout,'');
    }
    assert.match(run(['init'],undefined,true),/values required/);
    assert.match(run(['status','../a'],undefined,true),/invalid thread name/);
    assert.match(run(['status','a'.repeat(65)],undefined,true),/invalid thread name/);
    const jobs=[agent(1,8),{...agent(2,15),depends_on:[1]}];
    assert.match(init('fork',jobs,1,true),/disabled/);
    policy(true);
    init('control',[...jobs,agent(3,5)],1);
    const control=(id,epoch,action,input,fail)=>run(['control','control',String(id),String(epoch),action],input,fail);
    assert.equal(control(1,0,'pause').paused,true);
    const sibling=run(['pull','control','beta']);
    assert.equal(sibling.ticket.id,3);
    run(['submit','control'],{ticket:sibling.ticket,answer:'independent'});
    run(['review','control','3','1','accept']);
    assert.equal(run(['pull','control','alpha']),null);
    control(1,0,'resume');
    const original=run(['pull','control','alpha']);
    control(1,1,'steer',{text:'new parity constraint',accept:true},true);
    control(1,1,'steer',{text:'new parity constraint'});
    assert.equal(run(['pull','control','beta']),null);
    run(['submit','control'],{ticket:original.ticket,answer:'obsolete'});
    const revised=run(['pull','control','alpha']);
    assert.match(revised.instruction,/new parity constraint/);
    assert.ok(revised.ticket.epoch>original.ticket.epoch);
    control(1,1,'cancel',undefined,true);
    control(1,revised.ticket.epoch,'cancel');
    const states=run(['results','control']).map(r=>r.state);
    assert.equal(states[2],'done');
    assert.equal(run(['pull','control','alpha']),null);
    assert.match(init('bad',[{...agent(1,2),depends_on:[1]}],0,true),/cycle/);
    init('fork',jobs,1);
    run(['results','fork','1','2'],undefined,true);
    run(['history','fork','1','1','2'],undefined,true);
    writeFileSync(planFile,JSON.stringify({version:1,tasks:jobs,budget:2,concurrency:129}));
    assert.match(run(['init','excess',planFile],undefined,true),/authorized limits/);
    run(['results','fork','-1'],undefined,true);
    assert.match(run(['invalid','fork'],undefined,true),/invalid fleet command/);
    assert.match(run(['submit','fork'],'x'.repeat(65536),true),/too large/);
    const {ticket}=run(['pull','fork','alpha']);
    assert.equal(run(['pull','fork','beta']),null);
    run(['heartbeat','fork'],ticket);
    run(['submit','fork'],{ticket,answer:'draft'});
    run(['submit','fork'],{ticket,answer:'draft'});
    run(['submit','fork'],{ticket,answer:'different'},true);
    assert.equal(run(['results','fork'])[0].state,'review');
    const branch=run(['fork','fork','1','1']);
    assert.match(branch.resume,/^\/resume console-[a-z0-9]{32}$/);
    writeFileSync(planFile,JSON.stringify({version:1,parent:branch.session,context:'explicit excerpt',concurrency:1,budget:1,tasks:[agent(1,3)]}));
    assert.equal(run(['init','child',planFile]).origin.through,2);
    const child=run(['pull','child','reviewer']);
    assert.equal(child.origin.parent,branch.session);
    assert(!JSON.stringify(child).includes('draft'));
    run(['submit','child'],{ticket:child.ticket,answer:'odd'});
    assert.equal(run(['review','child','1','1','accept']).complete,true);
    const parent=join(root,readdirSync(root,{recursive:true}).find(p=>p.endsWith(branch.session+'.json')));
    const snapshot=JSON.parse(readFileSync(parent,'utf8'));
    assert.equal(snapshot.fork_origin.fleet,'fork');
    assert(!JSON.stringify(snapshot).includes(ticket.fence));
    snapshot.message_runs[0][1]='2b8a7929-f8e4-467c-99a7-6c8c22116fb7';
    writeFileSync(parent,JSON.stringify(snapshot));
    assert.match(run(['fork','child','1','1'],undefined,true),/checkpoint changed/);
    run(['review','fork','1','1','retry']);
    const again=run(['pull','fork','beta']);
    assert.equal(again.previous_answer,'draft');
    run(['submit','fork'],{ticket:again.ticket,answer:'even'});
    run(['review','fork','1','1','accept'],undefined,true);
    run(['review','fork','1','2','accept']);
    assert.equal(run(['history','fork','1']).events.at(-1).state,'done');
    policy(false);
    run(['pull','fork','gamma'],undefined,true);
    policy(true);
    const last=run(['pull','fork','gamma']);
    assert.deepEqual(last.dependencies,[[1,'even']]);
    assert.equal(run(['cancel','fork']).budget.unconfirmed,1);
    run(['submit','fork'],{ticket:last.ticket,answer:'late'},true);
    assert.equal(run(['status','fork']).cancelled,true);
    init('severed',[agent(1,7)]);
    assert.match(run(['stream','severed','dropped'],undefined,true),/disconnected/);
    assert.equal(run(['pull','severed','other']),null);
    assert.equal(run(['status','severed']).budget.unconfirmed,1);
    init('overlong',[agent(1,7)]);
    assert.match(run(['stream','overlong','oversize'],'x'.repeat(65536),true),/disconnected/);
    assert.equal(run(['status','overlong']).budget.unconfirmed,1);
    init('recheck',[{...agent(1,7),expected:'odd'}]);
    const pending=run(['pull','recheck','first']);
    policy(false);
    assert.equal(run(['submit','recheck'],{ticket:pending.ticket,answer:'odd'}).requires_revalidation,true);
    assert.equal(run(['results','recheck'])[0].state,'review');
    run(['review','recheck','1','1','accept'],undefined,true);
    policy(true);
    assert.equal(run(['review','recheck','1','1','accept']).complete,true);
}
async function checkStreamHandoff(){
    // Leave room for an erroneous replay: a zero budget could hide one.
    init('handoff',[{...agent(1,1),expected:'odd'},{...agent(2,2),depends_on:[1],expected:'even'}],1);
    const child=spawn(binary,['--fleet','stream','handoff','lost'],{cwd:root,env,timeout:60000,stdio:['pipe','pipe','inherit']});
    workers.add(child);
    const exit=once(child,'close');
    let first,second;
    for await(const line of createInterface({input:child.stdout})){
        const {ticket,dependencies}=JSON.parse(line);
        assert.equal(ticket.epoch,1);
        if(!first){
            assert.equal(ticket.id,1);
            first={ticket,answer:'odd'};
            child.stdin.write(JSON.stringify(first)+'\n');
            continue;
        }
        assert.equal(ticket.id,2);
        assert.deepEqual(dependencies,[[1,'odd']]);
        second={ticket,answer:'even'};
        assert(child.kill('SIGKILL'));
        break;
    }
    assert.deepEqual(await exit,[null,'SIGKILL']);
    workers.delete(child);
    const rows=()=>run(['results','handoff']).map(r=>[r.id,r.epoch,r.state,r.answer]);
    assert.deepEqual(rows(),[[1,1,'done','odd'],[2,1,'sent',null]]);
    const held=run(['status','handoff']);
    assert.deepEqual(held.budget,{available:1,reserved:0,settled:1,unconfirmed:1});
    run(['submit','handoff'],first);
    assert.equal(run(['pull','handoff','retry']),null);
    assert.deepEqual(run(['status','handoff']),held);
    run(['submit','handoff'],second);
    run(['submit','handoff'],second);
    assert.deepEqual(rows(),[[1,1,'done','odd'],[2,1,'done','even']]);
    const final=run(['status','handoff']);
    assert.equal(final.complete,true);
    assert.deepEqual(final.budget,{available:1,reserved:0,settled:2,unconfirmed:0});
}
try{
    mkdirSync(env.I_CONFIG_DIR);
    if(measure){
        const cases=scenario==='local'?{local:fixed}:{static:fixed,dynamic,fault};
        for(const [name,execute] of Object.entries(cases)){
            if(scenario!=='all'&&scenario!==name)continue;
            policy(true);
            peakRss=0;
            const result=await execute();
            console.log(JSON.stringify({scenario:name,...result,peak_cli_rss_bytes:peakRss}));
        }
    }else{
        checkCommands();
        await checkStreamHandoff();
        if(mode!=='--dynamic')console.log(JSON.stringify(await fixed()));
        if(mode==='--dynamic'||mode==='--both')console.log(JSON.stringify(await dynamic()));
    }
}finally{
    for(const child of workers){
        child.stdin.end();
        child.kill();
    }
    rmSync(root,{recursive:true,force:true});
}

async function fixed(){
    const start=performance.now();
    const nodes=[];
    for(let id=1;id<=n;id++){
        const deps=[2*id,2*id+1].filter(child=>child<=n);
        nodes.push(deps.length?{id,op:'sum',depends_on:deps}:{id,op:'count',instruction:'FIXME',input:'FIXME test\nFIXME'});
    }
    init('local',nodes);
    const local=run(['run','local']);
    assert.equal(local.complete,true);
    assert.equal(local.budget.settled,n);
    assert.equal(run(['results','local'])[0].result,2*Math.ceil(n/2));
    assert.equal(run(['run','local']).workers.reduce((x,y)=>x+y),0);
    const elapsed=()=>Math.round(performance.now()-start);
    assert(local.worker_peak>0&&local.worker_peak<=4);
    const report={n,local_ms:elapsed(),local_workers:local.workers,worker_peak:local.worker_peak,peak:local.peak_leases};
    if(measure)Object.assign(report,{local_metrics:totals(local.metrics),local_budget:local.budget,
        local_fairness:localFairness(local.workers,n)});
    if(mode!=='--local-only'&&scenario!=='local'){
        const t=elapsed();
        const slots=4;
        const observed=[];
        const batch=Array.from({length:n},(_,i)=>({...agent(i+1,i+101),
            depends_on:i?[Math.floor((i+1)/2)]:[],expected:(i+101)%2===0?'even':'odd'}));
        init('reviewers',batch);
        const counts=await Promise.all(Array.from({length:slots},(_,i)=>stream(i,'reviewers',undefined,observed)));
        const final=run(['status','reviewers']);
        assert.deepEqual(final.state,{done:n});
        assert.deepEqual(final.budget,{available:0,reserved:0,settled:n,unconfirmed:0});
        Object.assign(report,{stream_ms:elapsed()-t,stream_workers:counts,stream_budget:final.budget});
        if(measure)Object.assign(report,{stream_peak:final.peak_leases,...observedStreams(observed)});
    }
    report.database_bytes=readdirSync(root,{recursive:true}).filter(p=>p.endsWith('.sqlite')).reduce((n,p)=>n+statSync(join(root,p)).size,0);
    return report;
}

async function fault(){
    const start=performance.now();
    const expected=id=>id%2===0?'even':'odd';
    const tasks=Array.from({length:n},(_,i)=>({...agent(i+1,i+1),
        expected:expected(i+1),depends_on:i===1?[1]:[]}));
    init('fault',tasks);
    // Kill the actual worker, not a time(1) wrapper. The remaining timed
    // invocations report peak per-command RSS, not a sum over concurrent PIDs.
    const child=spawn(binary,['--fleet','stream','fault','lost'],{cwd:root,env,timeout:60000,stdio:['pipe','pipe','inherit']});
    workers.add(child);
    const exit=once(child,'close');
    let ticket;
    for await(const line of createInterface({input:child.stdout})){
        ticket=JSON.parse(line).ticket;
        assert.equal(ticket.id,1);
        assert.equal(ticket.epoch,1);
        assert(child.kill('SIGKILL'));
        break;
    }
    assert.deepEqual(await exit,[null,'SIGKILL']);
    workers.delete(child);
    const snapshot=run(['status','fault']);
    assert.deepEqual(snapshot.budget,{available:n-1,reserved:0,settled:0,unconfirmed:1});
    const observed=[];
    const counts=await Promise.all(Array.from({length:4},(_,slot)=>stream(slot,'fault',work=>{
        assert(work.ticket.id>2&&work.ticket.epoch===1);
        return {answer:expected(work.ticket.id)};
    },observed)));
    assert.equal(counts.reduce((sum,n)=>sum+n,0),n-2);
    assert.equal(run(['pull','fault','retry']),null);
    const held=run(['status','fault']);
    assert.deepEqual(held.budget,{available:1,reserved:0,settled:n-2,unconfirmed:1});
    const late={ticket,answer:expected(1)};
    run(['submit','fault'],late);
    run(['submit','fault'],late);
    run(['submit','fault'],{ticket,answer:'conflict'},true);
    const resumed=await stream(4,'fault',work=>{
        assert.equal(work.ticket.id,2);
        assert.deepEqual(work.dependencies,[[1,expected(1)]]);
        return {answer:expected(2)};
    },observed);
    assert.equal(resumed,1);
    const final=run(['status','fault']);
    assert.deepEqual(final.state,{done:n});
    assert.deepEqual(final.budget,{available:0,reserved:0,settled:n,unconfirmed:0});
    return {n,fault_ms:Math.round(performance.now()-start),lost:1,stream_workers:counts,resumed,
        ...observedStreams(observed),peak:final.peak_leases,held:held.budget,budget:final.budget};
}
