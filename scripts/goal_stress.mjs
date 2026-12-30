// A real provider is opt-in. The native regression suite supplies a loopback provider instead.
import assert from 'node:assert/strict';
import {randomBytes} from 'node:crypto';
import {spawn} from 'node:child_process';
import {mkdtemp, mkdir, writeFile, readFile, realpath, rm, readdir} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, dirname, basename} from 'node:path';
import {pathToFileURL} from 'node:url';

// Read-only: never modify reservations or dispatch a provider request.
export async function auditStress(root,workspace){
    const load=async path=>JSON.parse(await readFile(path,'utf8'));
    const goal=await load(join(workspace,'goals','stress.json'));
    const {items}=await load(join(workspace,'sessions','stress.json.context','transcript.last_good.json'));
    const {used,settled,total_tokens}=goal.budget;
    const turns=goal.continuous.completed_turns;
    const replies=items.filter(m=>m.role==='assistant');
    const tokens=replies.reduce((sum,m)=>sum+m._usage.tokens.total_tokens,0);
    assert.equal(tokens,total_tokens,'Token records differ from the checkpoint');
    assert.equal(replies.length,settled,'Missing or extra settled replies');
    assert.ok(used>=settled && Number.isInteger(turns) && turns>=0 && turns<=100);
    const starts=items.flatMap((m,i)=>m.role==='user'?[i]:[]);
    assert.equal(starts.length,turns,'Inspect partial turn before continuation');
    for(const [i,start] of starts.entries()){
        const rows=items.slice(start,starts[i+1]);
        const file=`part${i+1}.txt`;
        const value=await readFile(join(root,'work',file),'utf8');
        assert.match(value,/^[0-9a-f]{16}$/);
        const calls=rows.flatMap(m=>m.tool_calls??[]);
        const reads=calls.filter(c=>c.function.name==='read');
        assert.equal(reads.length,1);
        assert.deepEqual(JSON.parse(reads[0].function.arguments).files.map(f=>f.path),[file]);
        const result=rows.find(m=>m.role==='tool'&&m.tool_call_id===reads[0].id);
        assert.ok(JSON.parse(result.content).results.some(r=>r.path===file&&r.content.includes(value)));
        const updates=calls.filter(c=>c.function.name==='update_goal');
        assert.equal(updates.length,1);
        assert.equal(JSON.parse(updates[0].function.arguments).evidence,value);
        assert.equal(rows.at(-1).role,'assistant');
        assert.equal(rows.at(-1).content.trim(),`PROOF: ${value}`);
    }
    return {verified:turns,used,settled,tokens,unknown:used-settled};
}

export async function runStress({binary, tokenLimit, offline}) {
    assert.ok(Number.isSafeInteger(tokenLimit) && tokenLimit > 0, 'Specify a positive token budget');
    const root=await realpath(await mkdtemp(join(tmpdir(),'i-goal-stress-')));
    const cwd=join(root,'work'), data=join(root,'data');
    const proofs=Array.from({length:100},()=>randomBytes(8).toString('hex'));
    let verified=false;
    if(!offline) console.log('Stress root:',root);
    try {
        await mkdir(cwd);
        for (const [i,value] of proofs.entries()) await writeFile(join(cwd,`part${i+1}.txt`),value);
        // Live provider plugins are installed under the user's data directory.
        const env={...process.env,I_LANG:'en',I_GOAL_REVIEW:'0',I_GOAL_RECONNECT:'0'};
        const flags=[];
        if(offline){
            Object.assign(env,{I_DATA_DIR:data,I_CONFIG_DIR:join(root,'config'),I_RUNTIME_DIR:join(root,'runtime'),I_CACHE_DIR:join(root,'cache'),NO_PROXY:'127.0.0.1',no_proxy:'127.0.0.1',API_KEY:''});
            flags.push('--base-url',`http://127.0.0.1:${offline.port}/v1`,'--protocol','openai','--model','offline-fixture');
        }
        const child=spawn(binary,['start','--ask','--no-logo','--no-project-instructions','--session-name','stress','--max-steps','6',...flags],{cwd,env,timeout:offline?240000:7200000});
        const objective='Inspect 100 parts in exactly 100 separate goal turns using one persistent checklist item. On Continuous goal turn N, read only partN.txt (N is the decimal turn number without padding) via read. No shell, writes or other file access. Save the exact file value as evidence in update_goal. Keep the same item in_progress and active through turn 99. Only on turn 100 mark it done and complete with review. End each turn immediately after its update with the short reply PROOF: followed by the exact value. Do not batch parts.';
        let output='', reported=0;
        function collect(chunk){
            output+=chunk;
            if(!offline){
                const n=output.match(/PROOF:\s*[0-9a-f]{16}/g)?.length??0;
                if(n>reported){reported=n;console.log('proofs received:',n);}
            }
            if(!child.stdin.writableEnded && /goal saved;|Goal complete|目标已完成/.test(output))child.stdin.end('/exit\n');
        }
        for(const stream of [child.stdout,child.stderr])stream.setEncoding('utf8').on('data',collect);
        child.stdin.on('error',()=>{}); // Early exit is checked below, never retry a paid run.
        const closed=new Promise((resolve,reject)=>{
            child.once('error',reject);
            child.once('close',(code,signal)=>resolve(code??signal));
        });
        child.stdin.write(`/goal budget 450 ${tokenLimit} - ${objective}\n`);
        // Keep the supervisor alive until the foreground child has stopped.
        const signals=['SIGINT','SIGTERM','SIGHUP'];
        let cancelled=false;
        function stop(){
            if(!cancelled){cancelled=true; child.kill('SIGINT');}
        }
        for(const sig of signals) process.on(sig,stop);
        const exit=await closed.finally(()=>{
            for(const sig of signals) process.off(sig,stop);
        });
        assert.ok(!cancelled,'Interrupted; audit the retained checkpoint before any retry');
        let checkpoint;
        if(offline){
            const paths=(await readdir(data,{recursive:true})).filter(p=>basename(dirname(p))==='goals'&&p.endsWith('.json'));
            assert.equal(paths.length,1,'Expected one goal checkpoint');
            checkpoint=join(data,paths[0]);
        }else{
            const workspace=output.match(/\[session: (.*?)\/sessions\/stress\.json\]/)?.[1];
            assert.ok(workspace,'Expected live stress workspace');
            checkpoint=join(workspace,'goals','stress.json');
        }
        const goal=JSON.parse(await readFile(checkpoint,'utf8'));
        const {used,settled,total_tokens}=goal.budget;
        const turns=goal.continuous.usage.turns;
        console.log({exit,turns,requests:used,settled,tokens:total_tokens,status:goal.latest?.status});
        assert.equal(exit,0);
        assert.equal(goal.done,true);
        assert.equal(turns,100);
        assert.equal(goal.continuous.completed_turns,99);
        assert.equal(goal.checklist.length,1);
        assert.equal(goal.checklist[0].status,'done');
        assert.ok(used<=450 && used>=100 && used===settled && total_tokens>0);
        const answers=Array.from(output.matchAll(/PROOF:\s*([0-9a-f]{16})/g),match=>match[1]);
        assert.deepEqual(answers,proofs,'Missing, duplicate or out-of-order file proof');
        verified=true;
        return output;
    } finally {if(offline||verified) await rm(root,{recursive:true,force:true});}
}

if(process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href){
    if(process.argv[2]==='--audit' && process.argv.length===5){
        const report=await auditStress(process.argv[3],process.argv[4]);
        console.log(report);
        if(report.unknown) process.exitCode=2;
    }else{
        assert.ok(process.argv.length===4 && process.argv[2]==='--live','Paid run requires --live TOKEN_LIMIT');
        await runStress({binary:'i',tokenLimit:Number(process.argv[3])});
    }
}
