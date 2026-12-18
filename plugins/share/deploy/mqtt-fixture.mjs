import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {createInterface} from 'node:readline';
import {setTimeout as wait} from 'node:timers/promises';
import {fileURLToPath} from 'node:url';
import WS from 'ws';
import {openMqtt} from '../mqtt.mjs';

export async function until(fn,ms=5000) {
  const deadline=Date.now()+ms;
  while(!fn()) {
    if(Date.now()>deadline) throw Error('signal fixture timed out');
    await wait(10);
  }
}
export async function fixture(enabled=true) {
  const child=spawn(process.execPath,[fileURLToPath(new URL('../relay.mjs',import.meta.url))],
    {env:{PORT:'0',I_SHARE_SOCKET_LIMIT:'4096',I_SHARE_MQTT:enabled?'1':'0'},stdio:['ignore','pipe','inherit']});
  const [origin]=await Promise.race([once(createInterface({input:child.stdout}),'line'),
    once(child,'exit').then(()=>{throw Error('relay exited');})]);
  return roomFixture(origin,()=>child.kill());
}
export function connectTestRooms(production=false) {
  if(production) return roomFixture('https://connect.lninl.com/v1/i-share',()=>{});
  return roomFixture('https://connect.test.lninl.com/v1/i-share',()=>{});
}
function roomFixture(origin,stop) {
  const sockets=new Set();
  const base=origin.replace(/^http/,'ws');
  class Socket extends WS {
    constructor(...args) {
      super(...args);
      sockets.add(this);
      this.once('close',()=>sockets.delete(this));
      this.on('error',()=>{});
    }
  }
  async function join(room,role) {
    const ws=new Socket(base+'/r/'+room+'/'+role), inbox=[];
    ws.on('message',data=>inbox.push(JSON.parse(data)));
    await until(()=>inbox[0]?.ready);
    return {ws,inbox,ready:inbox[0],peer:inbox[0].ready,send:msg=>ws.send(JSON.stringify(msg))};
  }
  async function grant(member) {
    const offset=member.inbox.length;
    member.send({signal:'ticket'});
    await until(()=>member.inbox.slice(offset).some(x=>x.signal==='grant'));
    return member.inbox.splice(offset).find(x=>x.signal==='grant');
  }
  function dial(creds) {
    const state={events:[],closed:false};
    class Client extends Socket { constructor(...args) {super(...args); state.ws=this;} }
    state.client=openMqtt(base+'/r/mqtt',creds,{
      message(msg) {state.events.push(msg);if(msg.op==='devices') state.peers=msg.peers;},
      close(){state.closed=true;}
    },Client);
    return state;
  }
  async function pair() {
    const room=crypto.randomUUID();
    const host=await join(room,'host'), guest=await join(room,'guest');
    host.send({signal:'allow',peer:guest.peer});
    await until(()=>guest.inbox.some(x=>x.signal==='allowed'));
    const hc=await grant(host),gc=await grant(guest);
    const h=dial(hc),g=dial(gc);
    await until(()=>h.peers?.includes(guest.peer) && g.peers?.includes(guest.peer));
    return {host,guest,h,g,hc,gc};
  }
  return {origin,join,grant,dial,pair,close() {
    for(const socket of sockets) socket.terminate();
    stop();
  }};
}
