import test from 'node:test';
import assert from 'node:assert/strict';
import {setTimeout as wait} from 'node:timers/promises';
import {fixture,until} from './deploy/mqtt-fixture.mjs';
import {rtcChannel} from './signals.mjs';
import {openMqtt} from './mqtt.mjs';
import WS from 'ws';

test('wildcard subscriptions rejected independently of data socket',async t=>{
  const app=await fixture(); t.after(app.close);
  const host=await app.join(crypto.randomUUID(),'host');
  const events=[];
  const wildcard=class extends WS {
    send(frame) {
      const bytes=Buffer.from(frame);
      if(bytes[0]===0x82) bytes[bytes.length-2]=35;
      super.send(bytes);
    }
  };
  let closed=false;
  openMqtt(app.origin.replace('http:','ws:')+'/r/mqtt',await app.grant(host),{
    message:m=>events.push(m.op),close:()=>{closed=true;}
  },wildcard);
  await until(()=>closed);
  assert.ok(!events.includes('ready'));
  assert.equal(host.ws.readyState,1);
});

test('MQTT grants are single use, unapproved guests cannot subscribe or enumerate',async t=>{
  const app=await fixture(); t.after(app.close);
  const room=crypto.randomUUID();
  const host=await app.join(room,'host'),guest=await app.join(room,'guest');
  guest.send({signal:'ticket'});
  const h=app.dial(await app.grant(host));
  await until(()=>h.peers);
  assert.deepEqual(h.peers,[]);
  assert.ok(!guest.inbox.some(x=>x.signal==='grant'));
  host.send({signal:'allow',peer:guest.peer});
  await until(()=>guest.inbox.some(x=>x.signal==='allowed'));
  const grant=await app.grant(guest),g=app.dial(grant);
  await until(()=>g.peers?.length);
  const replay=app.dial(grant);
  await until(()=>replay.closed);
  assert.equal(replay.events.length,0);
  assert.ok(g.client.ping());
  await until(()=>g.events.some(e=>e.op==='pong'));
  guest.ws.close();
  await until(()=>g.closed && !h.peers.length);
});

test('MQTT room and device isolation, exact topic, no retained publish or offline replay',async t=>{
  const app=await fixture(); t.after(app.close);
  const a=await app.pair(),b=await app.pair();
  const packet={op:'rtc',peer:b.guest.peer,n:1,data:'Z'.repeat(60)};
  a.g.client.send(packet);
  a.h.client.send(packet);
  b.g.client.send({...packet,n:2});
  await until(()=>b.h.events.some(x=>x.n===2));
  for(const endpoint of [a.h,a.g,b.h,b.g]) assert.ok(!endpoint.events.some(e=>e.n===1));
  assert.notEqual(a.gc.scope,b.gc.scope);
  assert.equal(b.gc.scope,b.hc.scope);
  assert.notEqual(b.gc.clientId,b.hc.clientId);
  const wrong='i-share/v1/'+b.gc.scope+'/'+b.gc.clientId+'/up';
  a.g.ws.send(Buffer.concat([Buffer.from([48,wrong.length+4,0,wrong.length]),Buffer.from(wrong+'{}')]));
  await until(()=>a.g.closed);
  a.h.client.send({...packet,peer:a.guest.peer,n:3});
  await wait(550);
  const again=app.dial(await app.grant(a.guest));
  await until(()=>again.peers?.length);
  assert.ok(!again.events.some(e=>e.op==='rtc'));
  const own='i-share/v1/'+b.gc.scope+'/'+b.gc.clientId+'/up';
  b.g.ws.send(Buffer.concat([Buffer.from([49,own.length+4,0,own.length]),Buffer.from(own+'{}')]));
  await until(()=>b.g.closed);
  assert.equal(b.guest.ws.readyState,1);
});

test('encrypted RTC sideband strips unrelated fields, deduplicates fallback and rejects cross-peer ciphertext',async()=>{
  const key=await crypto.subtle.generateKey({name:'AES-GCM',length:256},false,['encrypt','decrypt']);
  const frames=[],received=[],other=[];
  const bus={control(){},discover:async()=>true,publish:f=>{frames.push(f);return true;}};
  const from=rtcChannel(bus,'peer',false,key,()=>{},{});
  const to=rtcChannel(bus,'peer',true,key,x=>received.push(x),{});
  const foreign=rtcChannel(bus,'other',true,key,x=>other.push(x),{});
  try {
    from.send({round:1,offer:'v=0 synthetic',text:'never',token:'never'},assert.fail);
    from.send({round:1,candidate:{candidate:'candidate:1',command:'never'}},assert.fail);
    await until(()=>frames.length===2);
    assert.doesNotMatch(JSON.stringify(frames),/synthetic|never|candidate/);
    foreign.read(frames[0]);
    to.read(frames[1]); to.read(frames[0]); to.read(frames[0]);
    await until(()=>received.length===2);
    assert.deepEqual(other,[]);
    assert.deepEqual(received,[{round:1,offer:'v=0 synthetic'},
      {round:1,candidate:{candidate:'candidate:1',sdpMid:undefined,sdpMLineIndex:undefined,usernameFragment:undefined}}]);
  } finally {from.close();to.close();foreign.close();}
});

test('legacy relay switch keeps old ready and open handshake',async t=>{
  const app=await fixture(false); t.after(app.close);
  const room=crypto.randomUUID();
  const h=await app.join(room,'host'),g=await app.join(room,'guest');
  assert.equal(h.ready.mqtt,undefined);
  assert.equal(g.ready.mqtt,undefined);
  g.send({peer:g.peer,data:'legacy-frame'});
  await until(()=>h.inbox.some(x=>x.data==='legacy-frame'));
});

test('lost MQTT signaling falls back to the same authenticated frame, not a new command',async()=>{
  const key=await crypto.subtle.generateKey({name:'AES-GCM',length:256},false,['encrypt','decrypt']);
  const published=[], delivered=[], fallback=[];
  const bus={discover:async()=>true,publish:msg=>{published.push(msg);return true;},
    control:msg=>{if(msg.signal==='rtc') fallback.push(msg);}};
  const a=rtcChannel(bus,'p',false,key,assert.fail,{});
  const b=rtcChannel(bus,'p',true,key,x=>delivered.push(x),{});
  try {
    a.send({round:1,offer:'v=0 test'},assert.fail);
    await until(()=>fallback.length===1);
    assert.deepEqual(fallback[0],{signal:'rtc',...published[0]});
    b.read(fallback[0]);
    b.read(published[0]);
    await until(()=>delivered.length);
    assert.deepEqual(delivered,[{round:1,offer:'v=0 test'}]);
  } finally {a.close();b.close();}
});
