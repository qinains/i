// A fresh synthetic, read-only invitation. No CLI, files or real user session attached.
import {chromium} from '../../../clients/web/app/node_modules/playwright/index.mjs';
import {RTCPeerConnection} from 'werift';
import assert from 'node:assert/strict';
import {connect} from '../wire.mjs';
import {stunDiscovery} from '../stun.mjs';
import {randomBytes,randomUUID} from 'node:crypto';
import {until,connectTestRooms} from './mqtt-fixture.mjs';
const prod=process.argv.includes('--production');
const zone=prod?'lninl.com':'test.lninl.com';
const endpoint={host:`ice.${zone}`,port:prod?3478:3479};
const rooms=connectTestRooms(prod);
try {
  const a=await rooms.pair(),b=await rooms.pair();
  assert.deepEqual(a.h.peers,[a.guest.peer]);
  assert.deepEqual(b.h.peers,[b.guest.peer]);
  assert.notEqual(a.hc.scope,b.hc.scope);
  a.guest.send({signal:'turn'});
  b.guest.send({signal:'turn'});
  const grant=m=>m.inbox.find(x=>x.signal==='turn-grant')?.ice.iceServers[1].username;
  await until(()=>grant(a.host)&&grant(a.guest)&&grant(b.host));
  assert.equal(grant(a.host).split(':')[1],grant(b.host).split(':')[1]);
  assert.equal(grant(a.host),grant(a.guest));
  a.guest.ws.close();
  await until(()=>a.g.closed && !a.h.peers.length);
  assert.deepEqual(b.h.peers,[b.guest.peer]);
  console.log('Connect test: room isolation, shared anonymous quota and removal on disconnect OK');
} finally {rooms.close();}
const simulateQuota=process.env.I_SHARE_TEST_QUOTA_NOTICE==='1';
const forceTurn=simulateQuota || process.env.I_SHARE_TEST_FORCE_TURN==='1';
const discovery=stunDiscovery(undefined,undefined,endpoint);
const link=`https://i.${zone}/s/#${randomUUID()}.${randomBytes(32).toString('base64url')}`;
const ready=Promise.withResolvers();
const browser=await chromium.launch();
const tab=await browser.newPage({locale:'en-US'});
let host,approved=0;
try {
  await discovery.refresh();
  assert.equal(discovery.servers[0]?.urls,`stun:${endpoint.host}:${endpoint.port}`);
  host=await connect({link,hosting:true,mode:'view',discovery,reconnect:false,receive(){},closed(){ready.reject(Error('offline'));},
    authorizeDevice(){return ++approved===1;},status:ready.resolve,
    rtc:(iceServers,_trickle,relayOnly)=>new RTCPeerConnection({iceServers,iceTransportPolicy:relayOnly?'relay':'all',iceGatheringCompletion:'standard',iceUseDefaultStunServer:false,iceUseIpv6:true})});
  await ready.promise;
  await tab.addInitScript(force=>{
    const RTC=window.RTCPeerConnection;
    window.rtcAttempts=[];
    window.RTCPeerConnection=class extends RTC {
      constructor(config) {
        const relay=config.iceTransportPolicy==='relay';
        window.rtcAttempts.push(relay?'relay':'all');
        if(force && !relay) throw Error('Direct unavailable in this test');
        super(config);
        if(relay) window.turnPeer=this;
      }
    };
    window.WebSocket=class extends WebSocket {
      constructor(...args){super(...args);if(this.url.endsWith('/mqtt'))window.signalSocket=this;else window.dataSocket=this;}
    };
  },forceTurn);
  if (simulateQuota) {
    // Replace only this isolated browser's grant, never edit the live ledger.
    await tab.routeWebSocket('**/r/*/guest',client=>{
      const server=client.connectToServer();
      server.onMessage(frame=>{
        if(typeof frame==='string' && frame.startsWith('{')){
          const packet=JSON.parse(frame);
          if(packet.signal==='turn-grant') return client.send(JSON.stringify({signal:'turn-denied',reason:'turnQuota',peer:packet.peer}));
        }
        client.send(frame);
      });
    });
  }
  await tab.goto(link);
  if(simulateQuota){
    await tab.getByText(/Host TURN quota exhausted/).first().waitFor({timeout:20000});
    await tab.waitForTimeout(1500);
    assert.equal(approved,1);
    assert.deepEqual(await tab.evaluate(()=>window.rtcAttempts),['all']);
    console.log('Simulated exhausted quota: browser shows next step without repeated joins');
    await browser.close();process.exit(0);
  }
  const path=tab.getByText(forceTurn?/^TURN(?: \d+ ms)? · Read only$/:/^(P2P|TURN)(?: \d+ ms)? · Read only$/);
  await path.waitFor({timeout:32000});
  const selected=(await path.innerText()).split(' ')[0];
  assert.equal(await tab.evaluate(()=>window.rtcAttempts[0]),'all');
  if(selected==='TURN') {
    assert.ok(await tab.evaluate(async()=>{
      const stats=await window.turnPeer.getStats();
      const id=[...stats.values()].find(s=>s.type==='transport')?.selectedCandidatePairId;
      const pair=stats.get(id);
      return stats.get(pair?.localCandidateId)?.candidateType==='relay';
    }));
    await host.broadcast({output:'TURN data channel verified'});
    await tab.getByText('TURN data channel verified',{exact:false}).first().waitFor({timeout:5000});
  }
  await until(()=>host.stats().signalPeers===1);
  await tab.locator('small').click();
  await tab.waitForFunction(()=>document.querySelector('#netRows').textContent.includes('MQTT · 1'),null,{timeout:5000});
  assert.match(await tab.locator('#netRows').innerText(),/MQTT · 1 · RTC [1-9]/);
  assert.ok(host.stats().mqttRtc>0);
  await tab.evaluate(()=>{window.original=window.dataSocket;window.oldSignal=window.signalSocket;window.oldSignal.close();});
  await tab.waitForFunction(()=>window.signalSocket!==window.oldSignal && window.signalSocket.readyState===1 && document.querySelector('#netRows').textContent.includes('MQTT · 1'),null,{timeout:9000});
  await until(()=>host.stats().signalPeers===1);
  assert.ok(await tab.evaluate(()=>window.dataSocket===window.original && window.original.readyState===1 && window.signalSocket.url===`wss://${location.host.replace(/^i\./,"connect.")}/v1/i-share/r/mqtt`));
  assert.equal(approved,1);
  console.log(`Connect test: authorized peer, MQTT signaling + reconnect with original socket, ICE ${selected} read-only OK`);
  process.exitCode=0;
} catch(e){console.error(e.message.replaceAll(link,'[share]'),host?.stats(),await tab.locator('small').textContent({timeout:1000}).catch(()=>''));process.exitCode=1;}
finally{await browser.close();process.exit(process.exitCode);}
