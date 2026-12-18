const encoder=new TextEncoder();
function rtcOnly(value,fromHost) {
  const round=value.round;
  if(!Number.isSafeInteger(round) || round<1) throw Error('invalid ICE round');
  if(value.candidate && typeof value.candidate.candidate==='string') {
    const {candidate,sdpMid,sdpMLineIndex,usernameFragment}=value.candidate;
    if(candidate.length>2048) throw Error('oversized ICE candidate');
    return {round,candidate:{candidate,sdpMid,sdpMLineIndex,usernameFragment}};
  }
  const field=fromHost?'answer':'offer';
  if(typeof value[field]!=='string' || !value[field].startsWith('v=0')) throw Error('invalid SDP');
  return {round,[field]:value[field],...(value.turn===true?{turn:true}:{})};
}

// Independent authenticated sequence space: no terminal RPC can be dispatched
// through this reader. Fallback retransmits only the identical sealed RTC frame.
export function rtcChannel(bus,id,hosting,key,receive,stats) {
  let sent=0,seen=0,closed=false,legacyRound,writing=Promise.resolve(),reading=Promise.resolve();
  const waiting=new Map(), reorder=new Map();
  const params=(iv,from,n)=>({name:'AES-GCM',iv,
    additionalData:encoder.encode('i-share-rtc-v1:'+id+':'+from+':'+n)});
  function fallback(packet) {
    waiting.delete(packet.n);
    if(!closed) bus.control({signal:'rtc',...packet});
  }
  return {
    send(value,legacy) {
      writing=writing.then(async()=>{
        if(closed) return;
        const bytes=encoder.encode(JSON.stringify(rtcOnly(value,hosting)));
        if(bytes.length>43000) return legacy();
        const iv=crypto.getRandomValues(new Uint8Array(12)),n=sent+1;
        const body=await crypto.subtle.encrypt(params(iv,hosting,n),key,bytes);
        if(closed) return;
        const packet={peer:id,n,data:btoa(String.fromCharCode(...iv,...new Uint8Array(body)))};
        if(legacyRound===value.round) return legacy();
        if(n===1 && !await bus.discover(id)) {
          legacyRound=value.round;
          if(!closed) legacy();
          return;
        }
        if(closed) return;
        sent=n;
        if(waiting.size<80 && bus.publish(packet)) {
          stats.mqttRtc=(stats.mqttRtc??0)+1;
          waiting.set(n,setTimeout(()=>fallback(packet),800));
        } else fallback(packet);
      }).catch(()=>{if(!closed) legacy();});
    },
    ack(n) { clearTimeout(waiting.get(n)); waiting.delete(n); },
    read({n,data}) {
      if(!Number.isSafeInteger(n) || n<=seen || n>seen+80 || typeof data!=='string' || data.length>58000) return;
      reading=reading.then(async()=>{
        if(closed || n<=seen || reorder.has(n)) return;
        const bytes=Uint8Array.from(atob(data),c=>c.charCodeAt(0));
        const raw=await crypto.subtle.decrypt(params(bytes.slice(0,12),!hosting,n),key,bytes.slice(12));
        const value=rtcOnly(JSON.parse(new TextDecoder().decode(raw)),!hosting);
        if(closed) return;
        bus.control({signal:'ack',peer:id,n});
        reorder.set(n,value);
        while(!closed && reorder.has(seen+1)) {
          const next=reorder.get(++seen);
          reorder.delete(seen);
          await receive(next);
        }
      }).catch(()=>{}); // unauthenticated or malformed signaling never closes the data path
    },
    close() {closed=true; for(const timer of waiting.values()) clearTimeout(timer); waiting.clear();reorder.clear();}
  };
}
