import {openMqtt} from './mqtt.mjs';

// Only the two pinned iShare sites use a separate gateway. Local/offline deployments stay same-origin.
export function roomGateway(origin) {
  if(origin==='https://i.lninl.com') return 'wss://connect.lninl.com/v1/i-share/r/';
  return origin==='https://i.test.lninl.com' ? 'wss://connect.test.lninl.com/v1/i-share/r/' : origin.replace(/^http/,'ws')+'/r/';
}

// One side channel per live /r/ socket. No queue across transport generations.
export function signals(socket, origin, stats, peers) {
  let mq, timer, watchdog, beat, stopped=false, attempt=0, last=0, online=new Set();
  // The host can only approve after the encrypted device proof. The first
  // offer may precede that round trip plus WSS, CONNECT and SUBACK.
  const waiting=new Set();
  function notify(cancel=false) {
    for (const wake of waiting) wake(cancel);
  }
  function control(value) {
    if(!stopped && socket.readyState===1 && socket.bufferedAmount<1048576)
      socket.send(JSON.stringify(value));
  }
  function stopTimers() {
    clearTimeout(timer); clearTimeout(watchdog); clearInterval(beat);
    online.clear(); stats.mqtt=false; stats.signalPeers=0;
  }
  function retry() {
    stopTimers();
    mq=null;
    if(stopped) return;
    stats.signalRetries=(stats.signalRetries??0)+1;
    timer=setTimeout(request,Math.min(30000,1000*2**Math.min(attempt++,5))*(0.6+Math.random()*0.4));
  }
  function request() {
    if(stopped) return;
    control({signal:'ticket'});
    watchdog=setTimeout(retry,8000);
  }
  function message(msg) {
    if(msg.op==='ready') {
      clearTimeout(watchdog);
      stats.mqtt=true; stats.signalPeers=0; last=Date.now();
      mq.send({op:'sync'});
      beat=setInterval(()=>{
        if(Date.now()-last>=60000 || !mq.ping()) mq.close(1006);
      },20000);
    } else if(msg.op==='pong') {
      last=Date.now(); attempt=0;
    } else if(msg.op==='devices' && Array.isArray(msg.peers)) {
      online=new Set(msg.peers.filter(id=>peers.has(id)));
      stats.signalPeers=online.size; notify();
    } else if(msg.op==='rtc') peers.get(msg.peer)?.rtc(msg);
  }
  return {
    request, control,
    packet(msg) {
      if(msg.signal==='allowed' && !mq && !stopped) request();
      if(msg.signal==='grant' && !mq && !stopped) {
        stopTimers();
        try {
          mq=openMqtt(roomGateway(origin)+'mqtt',msg,{message,close:retry});
          watchdog=setTimeout(()=>mq?.close(1006),8000);
        } catch {retry();}
      }
      if(msg.signal==='ack') peers.get(msg.peer)?.ack(msg.n);
      if(msg.signal==='rtc') peers.get(msg.peer)?.rtc(msg);
    },
    publish(packet) {
      return online.has(packet.peer) && mq?.send({op:'rtc',...packet});
    },
    async discover(peer) {
      if(stopped || online.has(peer)) return !stopped;
      return new Promise(resolve=>{
        const wake=cancel=>{
          if(!cancel && !online.has(peer)) return;
          waiting.delete(wake); clearTimeout(timeout);
          resolve(!cancel);
        };
        const timeout=setTimeout(()=>wake(true),1500);
        waiting.add(wake);
      });
    },
    close() {stopped=true; notify(true); stopTimers(); mq?.close(); mq=null;}
  };
}

