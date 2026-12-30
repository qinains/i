// node scripts/check_fleet_scale.mjs BEFORE AFTER [10000] [3]
// Compare identical ready queues, four worker slots, FULL commits and verified answers.
// Queue time is observed externally from ready graph handoff to ticket arrival.
// Costs include process startup, pipe transport, and durable shutdown, not graph setup.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {createInterface} from 'node:readline';
import {mkdirSync,mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';

const [before,after] = process.argv.slice(2,4).map(p=>resolve(p));
const n = Number(process.argv[4] ?? 10000);
const rounds = Number(process.argv[5] ?? 3);
assert(before && after && Number.isInteger(n) && n>=1 && n<=100000);
assert(Number.isInteger(rounds) && rounds>0);
const bytes = x => Buffer.byteLength(JSON.stringify(x));
const quantile = (a,p) => [...a].sort((a,b)=>a-b)[Math.ceil(a.length*p)-1];
const jain = counts => counts.reduce((x,y)=>x+y,0)**2 / (counts.length * counts.reduce((sum,c)=>sum+c*c,0));
const slots = 4;
const context = Array.from({length:48},(_,i)=>'module '+i+': use floor division by '+(i+2)).join('\n');

async function trial(binary,pool,scenario='ready') {
    const mixed=scenario==='mixed', crash=scenario==='crash';
    const root=mkdtempSync(join(tmpdir(),'i-scale-'));
    const config=join(root,'config');
    const env={HOME:root,I_LANG:'en',I_CONFIG_DIR:config,I_CACHE_DIR:join(root,'cache'),
        I_RUNTIME_DIR:join(root,'runtime'),I_DATA_DIR:join(root,'data')};
    if(process.env.LLVM_PROFILE_FILE) env.LLVM_PROFILE_FILE=process.env.LLVM_PROFILE_FILE;
    const children=new Set();
    const invoke=(args,input)=>spawnSync(binary,['--fleet',...args],{env,cwd:root,input,encoding:'utf8',timeout:180000});
    const run=(...args)=>{
        const result=invoke(args);
        assert.equal(result.status,0,result.stderr);
        return JSON.parse(result.stdout);
    };
    try {
        mkdirSync(config);
        const sizes=mixed ? {hot:256,peer:256,batch:512,urgent:3} : {main:crash?slots:n};
        const names=Object.keys(sizes);
        const total=Object.values(sizes).reduce((a,b)=>a+b);
        writeFileSync(join(config,'fleet.json'),JSON.stringify({global:{collaboration:true,concurrency:slots,requests:total},
            models:{},min_quality:0,min_reliability:0,context_tokens:8192}));
        const answer=id=>String(Math.floor(id/(id%48+2)));
        for(const [name,count] of Object.entries(sizes)) {
            const tasks=Array.from({length:count},(_,i)=>({id:i+1,op:'agent',instruction:'Apply module '+((i+1)%48),
                input:String(i+1),expected:answer(i+1)}));
            const plan=join(root,'plan.json');
            writeFileSync(plan,JSON.stringify({version:1,context,concurrency:slots,budget:count,tasks}));
            run('init',name,plan);
        }
        if(crash) {
            const plan=join(root,'expand.json');
            writeFileSync(plan,JSON.stringify({version:1,concurrency:1,budget:4,
                tasks:[{id:1,op:'agent',instruction:'split',expected:'verified'}],
                expansion:{max_nodes:2,max_depth:1,max_fanout:1,reserve:2,
                    deadline:Math.floor(Date.now()/1000)+3600,expected:'verified'}}));
            const initial=run('init','tree',plan);
            const invalid=JSON.stringify({lanes:slots,graphs:[{name:'main',weight:1},{name:'tree',weight:1}]})+'\n';
            const denied=invoke(['pool','invalid'],invalid);
            assert.match(denied.stderr,/expected unmanaged static graph/);
            assert.equal(denied.stdout,'');
            assert.deepEqual(run('status','tree').budget,initial.budget);
            assert.equal(run('status','main').budget.available,slots);
            const child=spawn(binary,['--fleet','pool','lost'],{cwd:root,env,timeout:30000});
            children.add(child);
            const exit=once(child,'close');
            const lines=createInterface({input:child.stdout});
            child.stdin.write(JSON.stringify({lanes:slots,graphs:[{name:'main',weight:1}]})+'\n');
            const [line]=await Promise.race([once(lines,'line'),exit.then(()=>[])]);
            assert(line,'pool closed before first dispatch');
            const {jobs}=JSON.parse(line);
            assert.equal(jobs.length,slots);
            child.kill('SIGKILL');
            assert.equal((await exit)[1],'SIGKILL');
            children.delete(child);
            assert.deepEqual(run('status','main').budget,{available:0,reserved:0,unconfirmed:slots,settled:0});
            assert.equal(run('pull','main','restart'),null);
            for(const {ticket} of jobs) {
                const submit=answer=>invoke(['submit','main'],JSON.stringify({ticket,answer}));
                assert.equal(submit(answer(ticket.id)).status,0);
                assert.equal(submit(answer(ticket.id)).status,0);
                assert.equal(submit('conflict').status,1);
            }
            const result=run('status','main');
            assert.equal(result.complete,true);
            assert.deepEqual(result.budget,{available:0,reserved:0,unconfirmed:0,settled:slots});
            return result.budget;
        }
        let lock=0, wire=0, evidence=0, rss=0;
        const seen=new Set(), waits=[], distribution=Array(slots).fill(0), order=[];
        const start=performance.now();
        async function worker(slot) {
            const darwin=process.platform==='darwin';
            const args=pool?['pool','bench']:['stream','main','w'+slot];
            const proc=spawn('/usr/bin/time',[...(darwin?['-l']:['-f','rss=%M']),binary,'--fleet',...args],
                {cwd:root,env,stdio:['pipe','pipe','pipe'],timeout:600000});
            children.add(proc);
            const exit=once(proc,'close');
            let stderr='', summary;
            proc.stderr.setEncoding('utf8').on('data',s=>stderr+=s);
            if(pool)proc.stdin.write(JSON.stringify({lanes:slots,graphs:names.map(name=>({name,weight:({urgent:4,batch:2})[name]??1}))})+'\n');
            for await(const line of createInterface({input:proc.stdout})) {
                const arrival=performance.now()-start;
                const f=JSON.parse(line);
                if(!f.ticket && !f.jobs) {summary=f; continue;}
                const jobs=pool?f.jobs:[f];
                assert(jobs.length>=1 && jobs.length<=slots);
                assert.equal(f.context,context);
                wire+=Buffer.byteLength(line)+1;
                evidence+=bytes(f.context);
                const replies=jobs.map((job,index)=>{
                    const {ticket,input,instruction}=job;
                    const name=pool?f.graph:'main';
                    assert(ticket.id>0 && ticket.id<=sizes[name] && ticket.epoch===1);
                    assert.equal(input,String(ticket.id));
                    assert.equal(instruction,'Apply module '+(ticket.id%48));
                    assert(!seen.has(name+':'+ticket.id));
                    seen.add(name+':'+ticket.id);
                    waits.push(arrival);
                    order.push(name);
                    distribution[pool?(f.first_lane+index)%slots:slot]++;
                    return {ticket,answer:answer(ticket.id)};
                });
                proc.stdin.write(JSON.stringify(pool?replies:replies[0])+'\n');
            }
            const [status]=await exit;
            children.delete(proc);
            assert.equal(status,0,stderr);
            const peak=darwin?stderr.match(/^\s*(\d+)\s+maximum resident set size/m):stderr.match(/rss=(\d+)/);
            assert(peak);
            rss=Math.max(rss,Number(peak[1])*(darwin?1:1024));
            const metrics=pool?summary.graphs.map(g=>g.metrics):[summary.metrics];
            for(const m of metrics){assert(m.lock_wait_us>=0);lock+=m.lock_wait_us;}
        }
        await Promise.all(Array.from({length:pool?1:slots},(_,i)=>worker(i)));
        const ms=performance.now()-start;
        assert.equal(seen.size,total);
        for(const [name,count] of Object.entries(sizes)){
            const status=run('status',name);
            assert.equal(status.complete,true);
            assert.deepEqual(status.state,{done:count});
            assert.deepEqual(status.budget,{available:0,reserved:0,settled:count,unconfirmed:0});
            assert(status.peak_leases<=slots);
        }
        if(mixed) {
            const last=order.lastIndexOf('urgent');
            const shares=['hot','peer'].map(g=>order.slice(0,256).filter(x=>x===g).length);
            const heavy=order.slice(0,256).filter(x=>x==='batch').length;
            assert(last<slots*3,'small graph starved');
            assert(jain(shares)>=0.95);
            assert(Math.abs(heavy-shares[0]-shares[1])<=2*slots,'incorrect weighted service');
            return {lastUrgent:last,shares,heavy,jain:jain(shares)};
        }
        return {ms,perSecond:total*1000/ms,p50:quantile(waits,.5),p95:quantile(waits,.95),p99:quantile(waits,.99),
            lock,wire,evidence,distribution,jain:jain(distribution),peakProcessRss:rss};
    } finally {
        for(const proc of children)proc.kill();
        rmSync(root,{recursive:true,force:true});
    }
}
const data=[[],[]];
for(let r=0;r<rounds;r++){
    for(const i of [r%2,1-r%2]){
        const sample=await trial([before,after][i],Boolean(i));
        data[i].push(sample);
        console.log(JSON.stringify({n,round:r,mode:i?'pool':'stream',...sample}));
    }
}
const mixed=await trial(after,true,'mixed');
const recovered=await trial(after,true,'crash');
const ratios={};
for(const key of ['perSecond','p95','lock','evidence','wire']){
    const [base,next]=data.map(samples=>quantile(samples.map(s=>s[key]),.5));
    ratios[key]=next/base;
}
console.log(JSON.stringify({n,rounds,mixed,recovered,ratios}));
if(n===10000){
    assert(ratios.perSecond>=1.25 && ratios.p95<=0.7 && ratios.lock<=0.7);
    assert(ratios.evidence<=0.75 && ratios.wire<=0.75);
    assert(data[1].every(s=>s.jain>=.95));
}
