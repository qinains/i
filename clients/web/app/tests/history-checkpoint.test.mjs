import test from 'node:test';
import assert from 'node:assert/strict';
import {historyCheckpoint} from '../state/history-checkpoint.js';

test('deltas require the same acknowledged checkpoint and cannot follow failed storage',async()=>{
    const record={};
    let commits=0;
    const commit=historyCheckpoint(record,async()=>{
        if(++commits===3)throw new Error('storage failed');
    });
    const tail={history_offset:1,history_append:['answer']};
    await assert.rejects(commit(tail));
    assert.equal(await commit({history:['first']}),'history-delta-v1');
    await assert.rejects(commit({...tail,history_offset:0}));
    record.history=['other session'];
    await assert.rejects(commit(tail));
    await commit({history:['full']});
    await assert.rejects(commit({...tail,history_append:[]}),/storage failed/);
    await assert.rejects(commit(tail));
    assert.equal(commits,3);
    await commit({history:['restored']});
    await commit(tail);
    assert.deepEqual(record.history,['restored','answer']);
});

