import {test} from 'node:test';
import assert from 'node:assert/strict';
import {notesFor,saveNote,selectNotes} from '../private-memory.js';

test('workspace-local memory lists titles, resolves explicit selection and enforces limits',()=>{
    const entries=new Map(),storage={
        get length(){return entries.size;},key:index=>[...entries.keys()][index],
        getItem:key=>entries.get(key),setItem:(key,value)=>entries.set(key,value),
    };
    saveNote(storage,'one','id','First','sensitive test fixture');
    assert.deepEqual(notesFor(storage,'one'),[{id:'id',title:'First'}]);
    assert.deepEqual(notesFor(storage,'two'),[]);
    assert.deepEqual(selectNotes(storage,'one',[]),[]);
    assert.throws(()=>selectNotes(storage,'two',['id']),/no longer exists/);
    assert.deepEqual(selectNotes(storage,'one',['id']),[{title:'First',text:'sensitive test fixture'}]);
    assert.throws(()=>selectNotes(storage,'one',['id','id']),/distinct/);
    assert.throws(()=>saveNote(storage,'one','big','Big','a'.repeat(4097)),/4 KiB/);
    saveNote(storage,'one','large1','Large 1','x'.repeat(4096));
    saveNote(storage,'one','large2','Large 2','x'.repeat(4096));
    assert.throws(()=>selectNotes(storage,'one',['large1','large2']),/8 KiB/);
});
