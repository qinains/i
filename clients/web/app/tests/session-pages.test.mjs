import test from 'node:test';
import assert from 'node:assert/strict';
import {paginate} from '../state/session-pages.js';

test('logical session limit counts paged UTF-8 arrays and detached images exactly once',async()=>{
    const record={id:'a',history:[{content:'🙂'.repeat(17000)}],transcript:['a\nb'],draft:'草稿'};
    const room=64*1024*1024-Buffer.byteLength(JSON.stringify(record));
    const {plan,nearLimit}=await paginate(structuredClone(record),room);
    assert.ok(nearLimit);
    assert.equal(plan.history.pages.length,3);
    assert.equal(plan.transcript,undefined);
    await assert.rejects(paginate(structuredClone(record),room+1),/64 MiB/);
});

