import test from 'node:test';
import assert from 'node:assert/strict';
import {modelDeadline} from '../model-deadline.js';

function clock(){
    const pending=new Map();let now=0,id=0;
    return {pending,setTimeout(fn,delay){pending.set(++id,{fn,at:now+delay});return id;},clearTimeout(id){pending.delete(id);},advance(ms){
        const end=now+ms;
        for(;;){const next=[...pending.entries()].sort((a,b)=>a[1].at-b[1].at)[0];if(!next||next[1].at>end)break;
            pending.delete(next[0]);now=next[1].at;next[1].fn();}
        now=end;
    }};
}

test('browser model activity extends the idle limit but not the overall limit',()=>{
    const timers=clock(),parent=new AbortController();
    const deadline=modelDeadline(parent.signal,{idleMs:10,totalMs:25},timers);
    for(let i=0;i<3;i++){timers.advance(8);assert.equal(deadline.signal.aborted,false);deadline.touch();}
    timers.advance(1);
    assert.equal(deadline.signal.reason.name,'TimeoutError');assert.match(deadline.signal.reason.message,/overall/);
    assert.equal(timers.pending.size,0);
});

test('idle, parent cancellation and disposal clear all deadline timers',()=>{
    for(const action of ['idle','abort','dispose']){
        const timers=clock(),parent=new AbortController();
        const deadline=modelDeadline(parent.signal,{idleMs:10,totalMs:25},timers);
        if(action==='idle'){timers.advance(10);assert.match(deadline.signal.reason.message,/inactivity/);}
        if(action==='abort'){parent.abort('user cancelled');assert.equal(deadline.signal.reason,'user cancelled');}
        if(action==='dispose'){deadline.dispose();deadline.touch();assert.equal(deadline.signal.aborted,false);}
        assert.equal(timers.pending.size,0);
    }
});
