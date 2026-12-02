import {test} from 'node:test';
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
import {runHandoff} from './run.mjs';

const events=(items,ok=true)=>({events:(async function*(){yield* items;})(),done:Promise.resolve(ok)});
test('a started Codex turn returns an acceptance receipt followed by its confirmed result',async()=>{
    const requests=[];
    const request=body=>{
        requests.push(body);
        return body.op==='claim'?{claimed:true,task:{text:'Review the build.'}}:body;
    };
    const result=await runHandoff('id',request,text=>{
        assert.equal(text,'Review the build.');
        return events([{type:'turn.started'},{type:'item.completed',item:{type:'agent_message',text:JSON.stringify({outcome:'completed',text:'Tests passed.'})}},{type:'turn.completed'}]);
    });
    assert.deepEqual(requests.map(item=>item.op),['claim','accept','reply']);
    assert.equal(result.outcome,'completed');assert.equal(result.text,'Tests passed.');
});
test('a successfully executed Codex turn can still report a blocked task',async()=>{
    const result=await runHandoff('id',body=>body.op==='claim'?{claimed:true,task:{text:'Task'}}:body,
        ()=>events([{type:'turn.started'},{type:'item.completed',item:{type:'agent_message',text:JSON.stringify({outcome:'blocked',text:'Changes require write access.'})}},{type:'turn.completed'}]));
    assert.equal(result.outcome,'blocked');
});
test('turn.failed returns a failure receipt even if the subprocess exits successfully',async()=>{
    const calls=[];
    const result=await runHandoff('id',body=>{
        calls.push(body.op);
        return body.op==='claim'?{claimed:true,task:{text:'Task'}}:body;
    },()=>events([{type:'turn.started'},{type:'turn.failed'}]));
    assert.deepEqual(calls,['claim','accept','reply']);assert.equal(result.outcome,'failed');
});
test('an invalid workspace path is not reported as a mailbox request failure',()=>{
    const file=fileURLToPath(new URL('./run.mjs',import.meta.url));
    const missing=fileURLToPath(new URL('./nonexistent-workspace',import.meta.url));
    const result=spawnSync(process.execPath,[file,'codex','task',missing],{encoding:'utf8',env:{...process.env,I_HANDOFF_TOKEN:'test'}});
    assert.equal(result.status,1);assert.match(result.stderr,/ENOENT/u);
    assert.doesNotMatch(result.stderr,/Handoff adapter request failed/u);
});
test('a duplicate claim cannot dispatch, and process success without a completed turn is not task success',async()=>{
    assert.deepEqual(await runHandoff('id',()=>({claimed:false,task:{status:'dispatching'}}),()=>assert.fail('duplicate dispatch')),{status:'dispatching'});
    const requests=[];
    const result=await runHandoff('id',body=>{
        requests.push(body.op);
        return body.op==='claim'?{claimed:true,task:{text:'Task'}}:body;
    },()=>events([{type:'item.completed',item:{type:'agent_message',text:'not a completion'}}]));
    assert.deepEqual(requests,['claim','reply']);assert.equal(result.outcome,'failed');
});
