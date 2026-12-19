import test from 'node:test';
import assert from 'node:assert/strict';
import {toolLabel as web} from '../chat-ui.js';
import {toolLabel as share} from '../../../../plugins/share/chat-ui.mjs';
import {revealTool} from '../chat-ui.js';
import {projectWork} from '../render.js';

test('work projection keeps user boundaries, final reply and manual disclosure',()=>{
    const tool=step=>({type:'tool',step,calls:[{step}]});
    const note={type:'assistant',text:'Checking'},user={type:'user',text:'More'};
    const lines=[tool(1),note,tool(2),user,tool(3),note];
    lines[0].expanded=false;
    const snapshot=structuredClone(lines);
    const view=projectWork(lines);
    const live=projectWork(lines.slice(0,3),true);
    assert.equal(live[0],note);
    assert.equal(live[1].calls.length,2);
    assert.equal(view.length,4);
    assert.equal(view[0].source,lines[0]);
    assert.deepEqual(view[0].notes.get(lines[2].calls[0]),[note]);
    assert.deepEqual(view.slice(1),lines.slice(3));
    assert.deepEqual(lines,snapshot);
    const changed={type:'tool',step:1,calls:[{elapsed_ms:1000,diff:{path:'a.rs',rows:[{kind:'add'}]}}]};
    assert.equal(projectWork([changed,note])[1].workStats,'Σ 1.0s · a.rs +1 −0');
    assert.equal(projectWork([changed,note],true)[1].workStats,undefined);
    assert.ok(revealTool('shell','{"command":"ls"}',true,false));
    assert.ok(!revealTool('shell',{command:'ls',description:'List'},true,false));
    assert.ok(!revealTool('shell',{command:'ls'},false,false));
    assert.ok(revealTool('read',{},false,true));
});

test('Web and Share prefer shell intent and enforce the same UTF-8 limit',()=>{
    for (const label of [web,share]) {
        assert.equal(label('shell','fallback','{"description":" Check   result ","command":"echo value"}'),'shell · Check result');
        assert.equal(label('shell','fallback','{'),'shell · fallback');
        assert.equal(label('read','',{path:'note.txt'}),'read · note.txt');
        assert.equal(label('shell','',{description:'文'.repeat(50)}),'shell · '+'文'.repeat(36)+'...');
    }
});
