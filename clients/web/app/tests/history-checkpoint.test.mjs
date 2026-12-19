import test from 'node:test';
import assert from 'node:assert/strict';
import {historyCheckpoint,contextVersions,rememberProjection,popProjection} from '../state/history-checkpoint.js';

test('projection undo retains nullable versions, bounded by count and UTF-8 bytes',()=>{
    const record={contextFolds:{n:1},contextUndo:{folds:null}};
    popProjection(record);
    assert.deepEqual(contextVersions(record),[null]);
    for(let n=1;n<=6;n++){
        rememberProjection(record,record.contextFolds,{n});
        record.contextFolds={n};
        rememberProjection(record,{n},{n});
    }
    assert.deepEqual(contextVersions(record).map(v=>v.n),[6,5,4,3,2]);
    popProjection(record);
    assert.deepEqual(contextVersions(record).map(v=>v.n),[5,4,3,2]);
    record.contextUndo.folds={note:'文'.repeat(180000)};
    rememberProjection(record,{n:5},{n:6});
    assert.deepEqual(record.contextUndo,{folds:{n:5},older:[]});
});

test('acknowledged WASM prefixes cannot be changed through nested references',async()=>{
    const record={};
    const save=historyCheckpoint(record,async()=>{});
    const row={content:[{text:'original'}]};
    await save({history:[row]});
    assert.throws(()=>{row.content[0].text='edited';},TypeError);
    assert.throws(()=>{record.history.pop();},TypeError);
    await save({history_offset:1,history_append:[{content:'next'}]});
    assert.equal(record.history[0].content[0].text,'original');
});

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

