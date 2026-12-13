import test from 'node:test';
import assert from 'node:assert/strict';
import {goalCommand} from '../goal.js';

const plan='{"checks":[{"kind":"file_exists","path":"result.txt"}]}';

test('only a host-verified proposal for the latest goal attempt can finish',async()=>{
    const record={history:[]},calls=[];
    let checkpoint;
    const sessions={async save(r){checkpoint=structuredClone(r);}};
    const tasks={async send(r,prompt,images,entry,memory,criteria){
        assert.deepEqual(checkpoint,r);
        assert.equal(criteria,plan);
        calls.push(prompt);
    }};
    const command=arg=>goalCommand(record,arg,{sessions,tasks});
    await command('verify '+plan+'\nWrite the result');
    record.history=[{role:'user',content:calls[0]},{role:'assistant',content:'I passed.'}];
    await assert.rejects(command('done'),/not passed/);
    record.history.at(-1)._i_verification_status='passed';
    await command('resume');
    assert.notEqual(calls[0],calls[1]);
    await assert.rejects(command('done'),/not passed/);
    record.history.push({role:'user',content:calls[1]},{role:'user',_i_verification:true},
        {role:'assistant',_i_verification_status:'passed'});
    await command('done');
    assert.equal(checkpoint.goal.done,true);
    await assert.rejects(command('resume'),/No open goal/);
    await command('clear');
    assert.equal(checkpoint.goal,null);
    assert.equal(calls.length,2);
});

test('browser never sends unsupported goal modes or dispatches after save failure',async()=>{
    const record={},tasks={send:()=>assert.fail('unexpected request')};
    const sessions={save:async()=>{throw new Error('disk full');}};
    const command=arg=>goalCommand(record,arg,{tasks,sessions});
    for(const arg of ['auto 2 task','budget 4 - - task'])await assert.rejects(command(arg),/native/);
    await assert.rejects(command('verify {"checks":[{"kind":"command"}]}\ntask'),/file checks/);
    await assert.rejects(command('task'),/disk full/);
    assert.equal(record.goal,undefined);
    record.journal={};
    await assert.rejects(command('task'),/recovery/);
});
