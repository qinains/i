import test from 'node:test';
import assert from 'node:assert/strict';
import {archiveBatch,archiveFits,archiveWarns,archiveList,archivePage,archiveSearch} from '../state/output-archive.js';

test('archive tail and adjacent search lines preserve UTF-8 offsets for memory and disk',async()=>{
    const text='discard\nbefore\nneedle\nafter\n你你',payload=new TextEncoder().encode(text);
    for(const entry of [{id:'a',payload},{id:'a',blob:new Blob([payload])}]){
        assert.deepEqual(await archivePage(entry,0,4,true),{offset:payload.length-3,text:'你',next_offset:null});
        assert.deepEqual((await archiveSearch(entry,'needle')).matches,[{offset:15,preview:'before\nneedle\nafter'}]);
    }
});

test('archive metadata is separate from original UTF-8 output and pages do not split code points',async()=>{
    const [entry]=archiveBatch('session',[{id:'a-b-1',tool:'read\u001b',text:'a你é',original_bytes:6}]);
    assert.equal(entry.tool,'read');
    assert.equal(archiveFits([], [entry]),true);
    assert.deepEqual(archiveList([entry]),{outputs:[{id:'a-b-1',tool:'read',bytes:6,original_bytes:6}],next_start:null});
    assert.deepEqual(await archivePage(entry,0,4),{text:'a你',next_offset:4});
    assert.deepEqual(await archivePage(entry,4,4),{text:'é',next_offset:null});
    await assert.rejects(archivePage(entry,2,4));
    assert.throws(()=>archiveBatch('session',[{id:'../escape',tool:'read',text:'x',original_bytes:1}]));
});

test('archive reports crossing the warning threshold without evicting entries',()=>{
    const bytes=size=>({bytes:size}),MiB=1024*1024;
    assert.equal(archiveWarns([bytes(50*MiB)],[bytes(2*MiB)]),true);
    assert.equal(archiveWarns([bytes(52*MiB)],[bytes(MiB)]),false);
    assert.equal(archiveFits([bytes(63*MiB)],[bytes(2*MiB)]),false);
});
