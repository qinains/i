// Local synthetic rooms only; no external URLs, accounts or terminal sessions.
import {fixture,until} from './mqtt-fixture.mjs';
import {setTimeout as wait} from 'node:timers/promises';
import assert from 'node:assert/strict';
const count=Number(process.argv[2]??1000);
assert.ok(Number.isInteger(count) && count>=2 && count<=4096 && count%2===0);
const app=await fixture(), pairs=[],begin=performance.now();
const realtime=process.argv.includes('--realtime');
try {
  while(pairs.length<count/2) {
    pairs.push(...await Promise.all(Array.from({length:Math.min(25,count/2-pairs.length)},()=>app.pair())));
  }
  const connectedMs=Math.round(performance.now()-begin);
  const devices=pairs.flatMap(({h,g})=>[h,g]);
  for(let round=1;round<=3;round++) {
    if(realtime) await wait(20000);
    for(const d of devices) assert.ok(d.client.ping());
    await until(()=>devices.every(d=>d.events.filter(e=>e.op==='pong').length===round));
  }
  for(const [i,{g,guest}] of pairs.entries())
    assert.ok(g.client.send({op:'rtc',peer:guest.peer,n:i+1,data:'A'.repeat(64)}));
  await until(()=>pairs.every(({h})=>h.events.some(x=>x.op==='rtc')));
  for(const [i,{h,g,guest}] of pairs.entries()){
    assert.deepEqual(h.events.filter(e=>e.op==='rtc').map(e=>e.n),[i+1]);
    for(const d of [h,g]) {
      assert.deepEqual(d.peers,[guest.peer]);
      assert.ok(!d.closed);
    }
  }
  console.log(JSON.stringify({rooms:pairs.length,mqtt:count,dataSockets:count,connectedMs,
    pongs:count*3,signals:pairs.length,realtime,elapsedMs:Math.round(performance.now()-begin)}));
} finally {app.close();}
