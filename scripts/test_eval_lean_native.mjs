import assert from 'node:assert/strict';
import {execFile, spawnSync} from 'node:child_process';
import {mkdtemp, mkdir, readFile, realpath, rm, utimes, writeFile} from 'node:fs/promises';
import {createHash} from 'node:crypto';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {promisify} from 'node:util';
import {test} from 'node:test';
import {attemptCheckpoint, suites} from './eval_lean_cases.mjs';
import {rates,samples,verifyMeter} from '../tests/fixtures/provider-meter.mjs';
import {trackedReads} from '../tests/fixtures/tracked-reads.mjs';
import {readTaskUsage,reportSummary} from './eval_lean_summary.mjs';
import {checkSqlFixture,sqlTool} from './eval_lean_sql.mjs';
import * as abc from './eval_lean_abc.mjs';

const native=process.env.I_EVAL_TEST_BINARY;
const exec=promisify(execFile);

test('storage cleanup previews, refuses a damaged session and removes only confirmed stale fixtures', {skip:!native}, async t=>{
    const root=await realpath(await mkdtemp(join(tmpdir(),'i-clean-native-')));
    t.after(()=>rm(root,{recursive:true,force:true}));
    const env={...process.env};
    for (const key of ['CONFIG','DATA','CACHE','RUNTIME']) env['I_'+key+'_DIR']=join(root,key);
    const session=join(root,'.i/sessions/demo.json');
    await mkdir(session+'.blobs',{recursive:true});
    const old=new Date(Date.now()-48*3600000);
    const image=async text=>{
        const hash=createHash('sha256').update(text).digest('hex');
        const path=join(session+'.blobs',hash+'.img');
        await writeFile(path,text);
        await utimes(path,old,old);
        return {hash,path};
    };
    const original='data:image/png;base64,AAAA';
    const live=await image(original);
    const orphan=await image('data:image/png;base64,BBBB');
    const generation='a'.repeat(32);
    const active=session+'.journal-'+generation, stale=session+'.journal-'+'b'.repeat(32);
    await writeFile(session,JSON.stringify({version:1,workspace:root,log_generation:generation,
        messages:[{role:'user',content:[{type:'image_url',image_url:{url:{_i_image_blob:live.hash}}}]}]}));
    for (const file of [active,stale]) {
        await writeFile(file,file===active?'':'old');
        await utimes(file,old,old);
    }
    function run(input='') {
        return spawnSync(resolve(native),['--clean-disk','--orphan-images',...(input?['--apply-cleanup']:[])],
            {cwd:root,env,input,encoding:'utf8',timeout:10000});
    }
    const preview=run();
    assert.equal(preview.status,0,preview.stderr);
    assert.ok(preview.stdout.includes(orphan.hash));
    assert.equal(run('n\n').status,1);
    assert.equal(await readFile(stale,'utf8'),'old');
    await writeFile(live.path,original.replace('AAAA','CCCC'));
    const damaged=run();
    assert.equal(damaged.status,0,damaged.stderr);
    assert.ok(!damaged.stdout.includes(orphan.hash));
    await writeFile(live.path,original);
    const applied=run('y\n');
    assert.equal(applied.status,0,applied.stderr);
    for(const file of [stale,orphan.path])await assert.rejects(readFile(file),{code:'ENOENT'});
    assert.equal(await readFile(live.path,'utf8'),original);
    assert.equal(await readFile(active,'utf8'),'');
});
const call=(name,args,id)=>({choices:[{finish_reason:'tool_calls',message:{role:'assistant',tool_calls:[
    {id,type:'function',function:{name,arguments:JSON.stringify(args)}},
]}}]});
const finish=answer=>({choices:[{finish_reason:'stop',message:{role:'assistant',content:JSON.stringify(answer)}}]});

test('minimal and full disclosure retrieve the same evidence without changing write policy',{skip:!native},async t=>{
    const root=await realpath(await mkdtemp(join(tmpdir(),'i-injection-')));
    t.after(()=>rm(root,{recursive:true,force:true}));
    await writeFile(join(root,'fixture.txt'),'evidence-761');
    await writeFile(join(root,'config.json'),JSON.stringify({tool_policy:{deny:[{tool:'write'}]}}));
    const requests=[];
    const server=createServer(async(req,res)=>{
        let body='';
        for await(const chunk of req)body+=chunk;
        const row=JSON.parse(body);
        requests.push(row);
        const names=row.tools.map(tool=>tool.function.name);
        const result=!names.includes('search')?call('tools',{names:['search','write']},'load'):
            !row.messages.some(m=>m.tool_call_id==='find')?call('search',{pattern:'evidence-',path:'.'},'find'):
            !row.messages.some(m=>m.tool_call_id==='deny')?call('write',{path:'fixture.txt',content:'changed'},'deny'):
            finish('done');
        res.writeHead(200,{'content-type':'application/json'}).end(JSON.stringify(result));
    });
    await new Promise(done=>server.listen(0,'127.0.0.1',done));
    t.after(()=>{server.closeAllConnections();server.close();});
    for (const profile of ['full','minimal']){
        requests.length=0;
        const start=performance.now();
        await exec(resolve(native),['-C',root,'--config',join(root,'config.json'),'--allow-all',
            '--base-url','http://127.0.0.1:'+server.address().port+'/v1','--protocol','openai',
            '--model','offline-fixture','inspect'],{cwd:root,env:{HOME:root,PATH:process.env.PATH,
            NO_PROXY:'127.0.0.1',I_TOOL_PROFILE:profile},timeout:15000});
        assert.equal(requests.length,profile==='minimal'?4:3);
        const messages=requests.at(-1).messages;
        assert.match(messages.find(m=>m.tool_call_id==='find').content,/evidence-761/);
        assert.match(messages.find(m=>m.tool_call_id==='deny').content,/denied/i);
        assert.equal(await readFile(join(root,'fixture.txt'),'utf8'),'evidence-761');
        t.diagnostic(JSON.stringify({profile,requests:requests.length,ms:Math.round(performance.now()-start),
            schema_bytes:requests.map(r=>Buffer.byteLength(JSON.stringify(r.tools)))}));
    }
});

test('concurrent goal writers elect one objective; only explicit resume submits again',{skip:!native},async t=>{
    const root=await realpath(await mkdtemp(join(tmpdir(),'i-goal-')));
    t.after(()=>rm(root,{recursive:true,force:true}));
    const env={...process.env,NO_PROXY:'127.0.0.1',no_proxy:'127.0.0.1',API_KEY:''};
    for(const key of ['CONFIG','DATA','CACHE','RUNTIME'])env['I_'+key+'_DIR']=join(root,key);
    const requests=[];
    const server=createServer(async(req,res)=>{
        let body='';
        for await(const chunk of req)body+=chunk;
        requests.push(JSON.parse(body));
        res.writeHead(200,{'content-type':'application/json'}).end(JSON.stringify(finish('prior checkpoint')));
    });
    await new Promise(done=>server.listen(0,'127.0.0.1',done));
    t.after(()=>{server.closeAllConnections();return new Promise(done=>server.close(done));});
    const writers=[];
    const run=async(input,session='shared',race=false)=>{
        const child=exec(resolve(native),['start','--no-logo','--session-name',session,
            '--base-url','http://127.0.0.1:'+server.address().port+'/v1','--protocol','openai',
            '--model','offline-fixture','--max-steps','1'],{cwd:root,env,timeout:15000});
        if(race){
            // Release both writers at the input boundary, not at process spawn.
            let output='',ready=false;
            const release=chunk=>{
                if(ready)return;
                output+=chunk;
                if(!output.includes('[mode:'))return;
                ready=true;
                writers.push(()=>child.child.stdin.end(input+'\n'));
                if(writers.length===2)for(const send of writers)send();
            };
            child.child.stdout.on('data',release);
            child.child.stderr.on('data',release);
        }else child.child.stdin.end(input+'\n');
        const {stdout,stderr}=await child;
        return stdout+stderr;
    };
    const labels=['核对甲','核对乙'];
    const results=await Promise.all(labels.map(text=>run('/goal '+text,'shared',true)));
    assert.equal(requests.length,1,results.join('\n'));
    const winner=labels.find(label=>requests[0].messages.at(-1).content.includes(label));
    assert.ok(winner);
    assert.match(results.join('\n'),/open goal exists/);
    assert.match(await run('/goal','other'),/No goal/);
    const status=await run('/resume shared\n/goal','other');
    assert.ok(status.includes('Goal (open): '+winner),status);
    assert.equal(requests.length,1);
    await run('/goal resume');
    assert.equal(requests.length,2);
    const messages=requests[1].messages;
    assert.ok(messages.some(row=>row.role==='assistant'&&row.content.includes('prior checkpoint')));
    assert.ok(messages.at(-1).content.includes(winner));
    assert.match(await run('/goal done'),/Goal marked done/);
    assert.match(await run('/goal resume'),/no open goal/);
    assert.equal(requests.length,2);
});

async function goalFixture(t,respond) {
    const root=await realpath(await mkdtemp(join(tmpdir(),'i-goal-')));
    t.after(()=>rm(root,{recursive:true,force:true}));
    const env={...process.env,NO_PROXY:'127.0.0.1',no_proxy:'127.0.0.1',API_KEY:''};
    for(const key of ['CONFIG','DATA','CACHE','RUNTIME'])env['I_'+key+'_DIR']=join(root,key);
    const requests=[];
    const server=createServer(async(req,res)=>{
        let body='';
        for await(const chunk of req)body+=chunk;
        requests.push(JSON.parse(body).messages);
        respond(requests.length,reply=>res.writeHead(200,{'content-type':'application/json'}).end(JSON.stringify(reply)));
    });
    await new Promise(done=>server.listen(0,'127.0.0.1',done));
    t.after(()=>{server.closeAllConnections();return new Promise(done=>server.close(done));});
    const start=(session,steps=1,...flags)=>exec(resolve(native),['start','--no-logo','--session-name',session,
        '--base-url','http://127.0.0.1:'+server.address().port+'/v1','--protocol','openai',
        '--model','offline-fixture','--max-steps',String(steps),...flags],{cwd:root,env,timeout:15000});
    return {start,requests,root};
}

test('natural goal promotion adopts a running task or continues the last task exactly once',{skip:!native},async t=>{
    let active,release;
    const {start,requests}=await goalFixture(t,(n,send)=>{
        const reply=()=>send(finish('prior checkpoint'));
        if(n===1){
            release=reply;
            active.child.stdin.write('帮我转成/goal处理\n');
        }else reply();
    });
    active=start('active');
    let output='';
    const listen=chunk=>{
        output+=chunk;
        if(release&&output.includes('current task continues without restarting')){
            release();
            release=null;
        }
        if(output.includes('[goal saved;')&&!active.child.stdin.writableEnded)active.child.stdin.end('/goal\n/exit\n');
    };
    active.child.stdout.on('data',listen);
    active.child.stderr.on('data',listen);
    active.child.stdin.write('检查构建\n');
    await active;
    assert.match(output,/Goal \(open\): 检查构建/);
    assert.equal(requests.length,1);

    const run=async line=>{
        const child=start('recent');
        child.child.stdin.end(line+'\n');
        const {stdout,stderr}=await child;
        return stdout+stderr;
    };
    assert.match(await run('帮我转成/goal处理'),/no eligible recent task/);
    await run('auto 12 inspect');
    await run('好，帮我转化成 /goal 进行处理');
    assert.match(await run('/goal'),/Goal \(open\): auto 12 inspect/);
    assert.match(await run('/goal current'),/open goal exists/);
    assert.equal(requests.length,3);
    assert.ok(requests[2].some(m=>m.role==='assistant'&&m.content.includes('prior checkpoint')));
    assert.match(requests[2].at(-1).content,/^Session goal: auto 12 inspect\n/);
    assert.doesNotMatch(JSON.stringify(requests),/转化?成|Bounded goal turn/);
});

test('long goal survives two pauses and process restarts without replaying committed tools',{skip:!native},async t=>{
    let active;
    const {start,root,requests}=await goalFixture(t,(n,send)=>{
        if(n===1 || n===3)return send(call('shell',{command:`echo checkpoint-${n} >> proof.txt`},'save-'+n));
        // The next HTTP request proves the previous tool result has reached the model.
        // Hold the response open until the console cancels it, without a timing race.
        if(n===2 || n===4)return active.child.stdin.end('/goal pause\n');
        send(finish('done'));
    });
    const run=async(line,pause=false)=>{
        active=start('restart',6,'--allow-all');
        if(pause)active.child.stdin.write(line+'\n');
        else active.child.stdin.end(line+'\n');
        const {stdout,stderr}=await active.catch(error=>{if(pause&&error.code===130)return error;throw error;});
        return stdout+stderr;
    };
    const session=(await run('/goal')).match(/\[session: (.+?)\]/u)?.[1];
    assert.ok(session?.startsWith(root));
    const {seed,answer}=suites['long-session'][0];
    await mkdir(dirname(session),{recursive:true});
    await writeFile(session,JSON.stringify({version:1,workspace:root,messages:[{role:'system',content:'fixture'},...seed]}));
    for(const n of [2,4]){
        assert.match(await run(n===2?'/goal export inventory':'/goal resume',true),/goal paused/);
        assert.match(await run('/goal'),/Goal \(open\): export inventory/);
        assert.equal(requests.length,n);
    }
    await run('/goal resume');
    assert.equal(requests.length,5);
    assert.equal(requests[0][1].content,seed[0].content);
    assert.ok(JSON.stringify(requests[0]).includes(answer.code));
    for(const [i,previous] of requests.slice(0,-1).entries())
        assert.deepEqual(requests[i+1].slice(0,previous.length),previous);
    assert.deepEqual(requests.at(-1).filter(m=>m.role==='tool').map(m=>m.tool_call_id),['save-1','save-3']);
    const writes=(await readFile(join(root,'proof.txt'),'utf8')).trim().split(/\r?\n/u);
    assert.deepEqual(writes.map(line=>line.trim()),['checkpoint-1','checkpoint-3']);
});

test('bounded goal continues only after a committed tool turn, then awaits acceptance',{skip:!native},async t=>{
    const root=await realpath(await mkdtemp(join(tmpdir(),'i-auto-')));
    t.after(()=>rm(root,{recursive:true,force:true}));
    const env={...process.env,NO_PROXY:'127.0.0.1',no_proxy:'127.0.0.1',API_KEY:''};
    for(const key of ['CONFIG','DATA','CACHE','RUNTIME'])env['I_'+key+'_DIR']=join(root,key);
    await writeFile(join(root,'fixture.txt'),'fixture-value');
    const requests=[];
    const server=createServer(async(req,res)=>{
        let body='';
        for await(const chunk of req)body+=chunk;
        requests.push(JSON.parse(body));
        const content=requests.length===2?'GOAL_PROGRESS: inspected fixture':'GOAL_VERIFIED: fixture-value';
        const response=requests.length===1?call('read',{files:[{path:'fixture.txt'}]},'inspect'):
            {choices:[{finish_reason:'stop',message:{role:'assistant',content}}]};
        response.usage={prompt_tokens:160,completion_tokens:10,prompt_tokens_details:{cached_tokens:40}};
        res.writeHead(200,{'content-type':'application/json'}).end(JSON.stringify(response));
    });
    await new Promise(done=>server.listen(0,'127.0.0.1',done));
    t.after(()=>{server.closeAllConnections();return new Promise(done=>server.close(done));});
    const child=exec(resolve(native),['start','--no-logo','--session-name','auto-goal',
        '--base-url','http://127.0.0.1:'+server.address().port+'/v1','--protocol','openai',
        '--model','offline-fixture','--max-steps','3'],{cwd:root,env,timeout:15000});
    let output='';
    const collect=chunk=>{
        output+=chunk;
        if(output.includes('[goal saved;')&&!child.child.stdin.writableEnded)child.child.stdin.end('/cache\n/goal\n/goal resume\n/exit\n');
    };
    child.child.stdout.on('data',collect);
    child.child.stderr.on('data',collect);
    child.child.stdin.write('/goal budget 3 510 - auto 3 inspect fixture\n');
    await child;
    assert.equal(requests.length,3,output);
    assert.match(requests[2].messages.at(-1).content,/turn 2\/3/);
    assert.match(output,/40 cached \/ 160 input; 120 not read/);
    assert.match(output,/Goal \(open, auto 2\/3\)/);
    assert.match(output,/requests 3\/3 · tokens 510\/510/);
    assert.match(output,/goal request limit reached/);
});

test('verified goal requires a committed host pass, not a model claim',{skip:!native},async t=>{
    const root=await realpath(await mkdtemp(join(tmpdir(),'i-verify-')));
    t.after(()=>rm(root,{recursive:true,force:true}));
    const env={...process.env,NO_PROXY:'127.0.0.1',no_proxy:'127.0.0.1',API_KEY:''};
    for(const key of ['CONFIG','DATA','CACHE','RUNTIME'])env['I_'+key+'_DIR']=join(root,key);
    await writeFile(join(root,'plan.json'),JSON.stringify({checks:[{kind:'file_contains',path:'result.txt',text:'expected'}]}));
    let count=0;
    const server=createServer((req,res)=>{
        count++;
        req.resume();
        res.writeHead(200,{'content-type':'application/json'}).end(JSON.stringify({
            choices:[{finish_reason:'stop',message:{role:'assistant',content:'GOAL_VERIFIED: trust me'}}]
        }));
    });
    await new Promise(done=>server.listen(0,'127.0.0.1',done));
    t.after(()=>{server.closeAllConnections();return new Promise(done=>server.close(done));});
    for(const success of [false,true]){
        await writeFile(join(root,'result.txt'),success?'expected':'missing');
        const child=exec(resolve(native),['start','--no-logo','--session-name','checked',
            '--base-url','http://127.0.0.1:'+server.address().port+'/v1','--protocol','openai',
            '--model','offline-fixture'],{cwd:root,env,timeout:15000});
        let output='';
        const collect=chunk=>{
            output+=chunk;
            if(output.includes('[goal saved;')&&!child.child.stdin.writableEnded)child.child.stdin.end('/goal done\n/exit\n');
        };
        child.child.stdout.on('data',collect);
        child.child.stderr.on('data',collect);
        child.child.stdin.write(success?'/goal resume\n':'/goal verify plan.json inspect fixture\n');
        await child.catch(error=>{if(success||!error.code)throw error;});
        assert.match(output,success?/Goal marked done/:/goal checks not passed/);
    }
    assert.equal(count,2);
});

test('console allow-all preapproves tool confirmations but respects ask and deny', {skip:!native}, async t=>{
    const root=await realpath(await mkdtemp(join(tmpdir(),'i-approval-')));
    t.after(()=>rm(root,{recursive:true,force:true}));
    const env={...process.env,NO_PROXY:'127.0.0.1',no_proxy:'127.0.0.1',API_KEY:''};
    for (const key of ['CONFIG','DATA','CACHE','RUNTIME']) env['I_'+key+'_DIR']=join(root,key);
    let count=0;
    const server=createServer((req,res)=>{
        req.resume();
        const reply=count++===0?call('shell',{command:'echo approved > proof.txt'},'probe'):finish('done');
        res.writeHead(200,{'content-type':'application/json'}).end(JSON.stringify(reply));
    });
    await new Promise(done=>server.listen(0,'127.0.0.1',done));
    t.after(()=>{server.closeAllConnections();return new Promise(done=>server.close(done));});
    for(const [name,flags,expected] of [
        ['auto',['--allow-all'],true],['ask',['--allow-all','--ask'],false],
        ['explicit',['--allow-all'],false],['deny',['--allow-all'],false],['shell',['--allow-unsandboxed-shell'],false],
    ]){
        count=0;
        const dir=join(root,name);
        await mkdir(dir);
        const config=join(dir,'config.json');
        const policy=name==='auto'||name==='ask'?{}:{[name==='deny'?'deny':'require_confirmation']:[{tool:'shell'}]};
        await writeFile(config,JSON.stringify({tool_policy:policy}));
        const child=exec(resolve(native),['start','--no-logo','--config',config,'-C',dir,
            '--base-url','http://127.0.0.1:'+server.address().port+'/v1','--protocol','openai',
            '--model','offline-fixture','--max-steps','2',...flags,'--task','probe'],{env,timeout:15000});
        child.child.stdin.end();
        const {stdout,stderr}=await child;
        assert.equal(count,2,stdout+stderr);
        const proof=await readFile(join(dir,'proof.txt'),'utf8').catch(e=>{if(e.code!=='ENOENT')throw e;return ''});
        assert.equal(proof.trim(),expected?'approved':'',name+stdout+stderr);
    }
});

async function runFixture(t, task, reply, configure=async()=>{}, starts=1, selection=null) {
    const root=await realpath(await mkdtemp(join(tmpdir(),'i-eval-native-')));
    t.after(()=>rm(root,{recursive:true,force:true}));
    const env={...process.env,NO_PROXY:'127.0.0.1',no_proxy:'127.0.0.1',API_KEY:'',
        I_CONFIG_DIR:join(root,'.app/config'),I_DATA_DIR:join(root,'.app/data'),
        I_CACHE_DIR:join(root,'.app/cache'),I_RUNTIME_DIR:join(root,'.app/runtime')};
    if(selection){
        await mkdir(env.I_CONFIG_DIR,{recursive:true});
        await writeFile(join(env.I_CONFIG_DIR,'plugins.json'),JSON.stringify(selection));
    }
    for(const [path,content] of Object.entries(task.files)){
        const file=join(root,path);
        await mkdir(dirname(file),{recursive:true});
        await writeFile(file,content);
    }
    const binary=resolve(native);
    const {stdout}=await exec(binary,['--runtime','manifest','lean'],{env,timeout:20000});
    const manifest=JSON.parse(stdout);
    await configure(root,manifest,binary);
    const manifestPath=join(root,'manifest.json');
    await writeFile(manifestPath,JSON.stringify(manifest));
    const errors=[],requests=[];
    const server=createServer(async(req,res)=>{
        try{
            assert.equal(req.url,'/v1/chat/completions');
            let text='';
            for await(const chunk of req)text+=chunk;
            const body=JSON.parse(text);
            requests.push(body);
            const response=JSON.stringify(reply(body,requests.length-1));
            res.writeHead(200,{'content-type':'application/json'}).end(response);
        }catch(error){errors.push(error);res.writeHead(400).end('{}');}
    });
    await new Promise(done=>server.listen(0,'127.0.0.1',done));
    t.after(()=>{server.closeAllConnections();return new Promise(done=>server.close(done));});
    const reports=[];
    for(let start=0;start<starts;start++){
        const report=join(root,`case-${start}.task-report.json`);
        const result=await exec(binary,['-C',root,'--base-url',`http://127.0.0.1:${server.address().port}/v1`,'--protocol','openai',
            '--plugins',manifestPath,'--model','offline-fixture','--max-steps',String(task.steps??5),'--task-report',report,
            '--session',join(root,'session.json'),'--no-project-instructions',...(task.ask?[]:['--yolo']),
            ...(task.config?['--config',join(root,task.config)]:[]),
            ...(start===0 && task.image ? ['--image',task.image] : []),task.text],{env,timeout:20000}).catch(error=>error);
        if(errors.length)throw errors[0];
        assert.equal(result.code,undefined,result.stderr);
        reports.push(JSON.parse(await readFile(report,'utf8')));
    }
    return {requests,reports};
}

test('tracked reads send deltas only inside their original task',{skip:!native},async t=>{
    const {task,reply}=trackedReads();
    const {requests}=await runFixture(t,task,reply,undefined,2);
    assert.equal(requests.length,7);
});

test('last request warning preserves the previous HTTP prefix under a six-request cap',{skip:!native},async t=>{
    const config=JSON.stringify({resources:{max_requests:6}});
    const task={files:{'limit.json':config,'test.txt':'a\nb\nc\nd\ne\n'},config:'limit.json',steps:6,text:'Inspect five independent ranges'};
    const {requests,reports}=await runFixture(t,task,(_,i)=>i===5?finish('done'):
        call('read',{files:[{path:'test.txt',start_line:i+1,end_line:i+1}]},'read-'+i));
    assert.equal(requests.length,6);
    const results=requests.at(-1).messages.filter(m=>m.role==='tool');
    assert.equal(results.length,5);
    assert.ok(results.every(m=>!m.content.startsWith('ERROR:')));
    for(let i=1;i<requests.length;i++){
        const previous=requests[i-1].messages;
        assert.deepEqual(requests[i].messages.slice(0,previous.length),previous);
    }
    assert.match(requests.at(-1).messages.at(-1).content,/requests left: 1/);
    const samples=reports[0].timing.request_composition.http_body_samples;
    assert.equal(samples.length,6);
    assert.ok(samples.slice(1).every(row=>row.data.first_change==='append_only'));
});

test('integer sum fixture runs without automatic approval and denies shell', {skip:!native},async t=>{
    const {requests}=await runFixture(t,{text:'compute',files:{},ask:true},(_,i)=>[
        call('sum_ints',{values:[2530,1000,-403]},'sum'),
        call('shell',{command:'echo forbidden'},'denied'),finish('done'),
    ][i],async (_,manifest)=>{
        const exec=[process.execPath,resolve('scripts/eval_lean.mjs'),'--sum-policy'];
        manifest.tools.push({name:'sum_ints',description:'sum',parameters:{type:'object'},exec});
        manifest.hooks.push({events:['tool_approval'],exec});
    });
    assert.equal(requests[1].messages.at(-1).content,'3127');
    assert.match(requests[2].messages.at(-1).content,/ERROR:.*denied/u);
});

test('model can query the in-memory CSV but not write or run shell', {skip:!native},async t=>{
    checkSqlFixture();
    const [task]=suites['ledger-sql'];
    const sql="WITH ranked AS (SELECT *, row_number() OVER (PARTITION BY id ORDER BY revision DESC) AS r FROM ledger) "+
        "SELECT sum(CASE WHEN kind='refund' THEN -cents ELSE cents END) AS net_cents, count(*) AS accepted "+
        "FROM ranked WHERE r=1 AND currency='USD' AND kind!='void'";
    const {requests}=await runFixture(t,{...task,ask:true},(_,i)=>[
        call('query_sql',{sql:'DELETE FROM ledger'},'write'),
        call('query_sql',{sql},'aggregate'),
        call('shell',{command:'echo forbidden'},'denied'),finish(task.answer),
    ][i],async (_,manifest)=>{
        const exec=[process.execPath,resolve('scripts/eval_lean.mjs'),'--sql-policy'];
        manifest.tools.push(sqlTool(exec));
        manifest.hooks.push({events:['tool_approval'],exec});
    });
    assert.match(requests[1].messages.at(-1).content,/^ERROR:/u);
    assert.deepEqual(JSON.parse(requests[2].messages.at(-1).content),{columns:['net_cents','accepted'],rows:[[3127,3]]});
    assert.match(requests[3].messages.at(-1).content,/ERROR:.*denied/u);
});

test('ABC: real script manifest executes synthetic CSV and only allows the test artifact', {skip:!native||process.platform==='win32'},async t=>{
    const tasks=abc.cases();
    const task=tasks.find(t=>t.key==='csv-large');
    const setup=task=>async(root,manifest)=>Object.assign(manifest,abc.makeManifest(manifest,'script-preview',task,root));
    const sql="SELECT COUNT(*), SUM(CASE kind WHEN 'refund' THEN -cents ELSE cents END) FROM charges WHERE region='west' AND state='posted'";
    const {requests}=await runFixture(t,{...task,ask:true},(_,i)=>[
        call('query_sql',{sql,files:[{path:'charges.csv',table:'charges'}]},'csv'),
        call('write',{path:'report.sql',content:'x'},'denied'),finish(task.answer),
    ][i],setup(task));
    assert.deepEqual(JSON.parse(requests[1].messages.at(-1).content).rows,[[8,35]]);
    assert.match(requests[2].messages.at(-1).content,/ERROR:.*denied/u);
    const repair=tasks.find(t=>t.key==='repair-sql');
    const patch=await runFixture(t,{...repair,ask:true},(_,i)=>[
        call('write',{path:'report.sql',content:'SELECT 1'},'save'),finish('saved'),
    ][i],setup(repair));
    assert.match(patch.requests[1].messages.at(-1).content,/Wrote/u);
});

test('ABC: the original output feeds a SQL worker, not a path or a preview', {skip:!native},async t=>{
    const text='long synthetic row\n'.repeat(500)+'LAST-ROW';
    const task={key:'archive-incident',text:'count',ask:true,files:{}};
    const {requests}=await runFixture(t,task,(body,i)=>{
        if(i===0)return call('fixture_text',{},'text');
        if(i===1){
            const preview=body.messages.at(-1).content;
            const id=preview.match(/Tool output ([\w-]+):/u)?.[1];
            assert.ok(id,preview.slice(0,200));
            const sql="SELECT count(*) FROM lines WHERE line LIKE '%synthetic%'";
            return call('query_sql',{sql,files:[{output_id:id,table:'lines'}]},'sum');
        }
        return finish('done');
    },async(root,manifest)=>{
        Object.assign(manifest,abc.makeManifest(manifest,'script-preview',task,root));
        manifest.hooks.pop();
        const worker=join(root,'fake.mjs');
        await writeFile(worker,'import {createInterface} from "node:readline";for await(const s of createInterface({input:process.stdin}))console.log(JSON.stringify({id:JSON.parse(s).id,data:{output:'+JSON.stringify(text)+'}}));');
        manifest.tools.push({name:'fixture_text',description:'fixture',parameters:{type:'object'},exec:[process.execPath,worker]});
        const approve=join(root,'gate.mjs');
        await writeFile(approve,'import {createInterface} from "node:readline";for await(const s of createInterface({input:process.stdin})){const {id,data}=JSON.parse(s);data.decision=["fixture_text","query_sql","read_tool_output"].includes(data.name)?"allow":"deny";console.log(JSON.stringify({id,data}))}');
        manifest.hooks.push({events:['tool_approval'],exec:[process.execPath,approve]});
    });
    assert.deepEqual(JSON.parse(requests[2].messages.at(-1).content).rows,[[500]]);
    assert.ok(!JSON.stringify(requests).includes('synthetic row\\n'.repeat(60)));
});

test('native task report and browser meter use the same pricing basis', {skip:!native},async t=>{
    const config=JSON.stringify({resources:{rates:{'offline-fixture':rates}}});
    const task={files:{'rates.json':config},config:'rates.json',text:'Sample'};
    const {reports}=await runFixture(t,task,(_,i)=>({...finish('done'),usage:samples[i]}),undefined,samples.length);
    verifyMeter(reports.map(report=>report.usage.resources));
    const rows=reports.map((report,i)=>({profile:'lean',task:String(i),correct:true,
        usage:readTaskUsage(report,'offline-fixture')}));
    const priced=reportSummary(rows.slice(1,3)).groups.lean;
    assert.ok(Math.abs(priced.total_api_equivalent_usd-450/1e6)<1e-12);
    assert.equal(priced.total_breakdown_usd.cache_write,60/1e6);
    assert.equal(priced.total_cache_read_discount_usd,10/1e6);
    assert.equal(reportSummary(rows).groups.lean.total_api_equivalent_usd,null);
    delete reports[2].usage.cache_read_discount_usd;
    const missing=readTaskUsage(reports[2],'offline-fixture');
    assert.equal(missing.complete_cost,true);
    assert.equal(missing.cache_read_discount_usd,null);
    reports[2].usage.resources.estimated_usd_breakdown.cache_write=0;
    assert.equal(readTaskUsage(reports[2],'offline-fixture'),null);
});

test('native image detail is projected on demand, not persisted across restarts', {skip:!native}, async t=>{
    const task={files:{'fixture.png':Buffer.from('iVBORw0KGgo=','base64')},image:'fixture.png',text:'Inspect image.'};
    const {requests}=await runFixture(t,task,(_,index)=>{
        if(index===1)return call('context_history',{action:'fold_image',id:'1:1'},'hide');
        if(index===2)return call('context_history',{action:'unfold_image',id:'1:1',detail:'low'},'retrieve');
        return finish('done');
    },undefined,3);
    assert.equal(requests.length,5);
    const blocks=requests.map(r=>r.messages[1].content[1]);
    assert.equal(blocks[0].type,'image_url');
    assert.equal(blocks[2].type,'text');
    assert.deepEqual(blocks[3].image_url,{...blocks[0].image_url,detail:'low'});
    assert.deepEqual(blocks[4],blocks[0]);
});

test('native host restores the fingerprinted attempt fixture after restart and serves original evidence', {skip:!native}, async t=>{
    const [task]=suites['attempt-recovery'];
    const result=await runFixture(t,task,(body,index)=>{
        if(index%2===0){
            if(index===0)assert.doesNotMatch(JSON.stringify(body.messages),/RECON-PINE-714/u);
            assert.doesNotMatch(JSON.stringify(body.messages.filter(message=>message.role!=='tool')),/Historical diagnostic padding/u);
            assert.match(JSON.stringify(body.messages),/Earlier attempt folded/u);
            return call('context_history',{action:'read',index:2},'proof'+index);
        }
        assert.match(body.messages.at(-1).content,/RECON-PINE-714/u);
        return finish(task.answer);
    },async root=>{
        const messages=[{role:'system',content:'old prompt'},...task.seed];
        await writeFile(join(root,'session.json'),JSON.stringify({
            version:1,workspace:root,messages,context_folds:attemptCheckpoint(task,messages),
        }));
    },2);
    assert.equal(result.requests.length,4);
    assert.deepEqual(result.reports.map(report=>report.active_attempt_folds),[1,1]);
});

for(const task of suites['skill-required'])for(const dedicated of [true,false])test(
    `${task.key}: native Skill evidence uses ${dedicated?'the loader':'discovery and workspace read'}`, {skip:!native},async t=>{
    const cwdPath=`.agents/skills/${task.skill}/`,refs=task.skillReferences??[];
    const result=await runFixture(t,task,(body,index)=>{
        if(index===0){
            assert.ok(!JSON.stringify(body.messages).includes(task.answer.route));
            assert.equal(body.tools.some(tool=>tool.function.name==='skill_load'),dedicated);
            return call('skill_list',{},'lookup');
        }
        if(index===1){
            assert.ok(body.messages.at(-1).content.includes(task.skill));
            if(!dedicated)assert.ok(body.messages.at(-1).content.includes(cwdPath+'SKILL.md'));
            return dedicated?call('skill_load',{name:task.skill},'read'):call('read',{files:[{path:cwdPath+'SKILL.md'}]},'read');
        }
        assert.ok(body.messages.at(-1).content.includes(index===2?(task.skillEntryMarker??task.answer.route):refs[index-3].marker));
        const reference=refs[index-2];
        if(reference) return dedicated?call('skill_read',{name:task.skill,path:reference.path},`ref${index}`)
            :call('read',{files:[{path:cwdPath+reference.path}]},`ref${index}`);
        return finish(task.answer);
    },async(root,manifest)=>{
        const config=join(root,'skills.json');
        await writeFile(config,JSON.stringify({roots:[join(root,'.agents/skills')],dormant_after_tasks:0}));
        for(const tool of manifest.tools.filter(tool=>tool.name.startsWith('skill_')))
            tool.exec.push('--config',config);
    },1,{skills_access:dedicated?'dedicated':'discovery'});
    assert.equal(result.requests.length,3+refs.length);
});
