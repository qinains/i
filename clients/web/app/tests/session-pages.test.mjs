import test from 'node:test';
import assert from 'node:assert/strict';
import {paginate} from '../state/session-pages.js';

test('append reuses complete UTF-8 pages but edits and truncations invalidate the prefix',async()=>{
    const rows=[{content:'🙂'.repeat(25000),calls:[{pending:true}]}];
    const save=async previous=>(await paginate({history:rows,transcript:[]},0,previous)).plan.history;
    const first=await save();
    rows.push({content:'你好'});
    const second=await save({history:first.digest});
    assert.equal(first.pages[0],second.pages[0]);
    assert.equal(second.digest.root,(await save()).digest.root);
    rows[0].calls[0].pending=false;
    const third=await save({history:second.digest});
    assert.notEqual(third.digest.root,second.digest.root);
    assert.equal(third.digest.root,(await save()).digest.root);
    rows.pop();
    assert.equal((await save({history:third.digest})).digest.root,(await save()).digest.root);
});

test('logical session limit counts paged UTF-8 arrays and detached images exactly once',async()=>{
    const record={id:'a',history:[{content:'🙂'.repeat(17000)}],transcript:['a\nb'],draft:'草稿'};
    const room=64*1024*1024-Buffer.byteLength(JSON.stringify(record));
    const {plan,nearLimit}=await paginate(structuredClone(record),room);
    assert.ok(nearLimit);
    assert.equal(plan.history.pages.length,3);
    assert.equal(plan.transcript,undefined);
    await assert.rejects(paginate(structuredClone(record),room+1),/64 MiB/);
});

