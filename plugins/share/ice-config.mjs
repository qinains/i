// Only the selected environment’s pinned ICE endpoint receives credentials.
export function trustedTurn(config,legacyRelay=false,production=false){
 const endpoint=production?'ice.lninl.com:3478':'ice.test.lninl.com:3479';
 const urls=['udp','tcp'].map(t=>`turn:${endpoint}?transport=${t}`);
 const allowed=[urls];
 if(legacyRelay)allowed.push(urls.map(url=>url.replace('ice.test.','relay.test.')));
 if(Array.isArray(config?.urls)&&config.urls.length===2&&allowed.some(list=>list.every((v,i)=>config.urls[i]===v))
   &&/^\d{10}:[A-Za-z0-9_-]{22}$/.test(config.username)&&/^[A-Za-z0-9+/]{27}=$/.test(config.credential)){
   return {urls,username:config.username,credential:config.credential};
 }
}
// Retry only a read, never a claim, answer, credential denial or message.
export async function readTurn(request,deadlineMs=0){
 let timer,cancelled=false;
 async function read(){
   for(let retry=0;retry<2;retry++){
     try{
       const result=await request('/ice-servers');
       return result.iceServers?.map(v=>trustedTurn(v)).find(Boolean)??null;
     }catch(e){if(cancelled||retry||e.status&&e.status<500)throw e;}
   }
 }
 if(!deadlineMs)return read();
 try{return await Promise.race([read(),new Promise(resolve=>{timer=setTimeout(()=>{cancelled=true;resolve(null);},deadlineMs);})]);}
 finally{clearTimeout(timer);}
}
export function createPeer({stun=true,turn,relayOnly=false}={}){
 const servers=stun?[{urls:'stun:ice.test.lninl.com:3479'}]:[];
 const relay=trustedTurn(turn);
 if(relay)servers.push(relay);
 if(relayOnly&&!relay)throw Error('TURN authorization required');
 return new RTCPeerConnection({iceServers:servers,iceTransportPolicy:relayOnly?'relay':'all'});
}
export async function selectedPath(conn){
  let localType, remoteType, rtt;
  try {
    const selected = conn.sctp?.transport?.iceTransport?.getSelectedCandidatePair?.();
    if (selected) {
      localType = selected.local?.type; remoteType = selected.remote?.type;
    }
    if (conn.getStats) {
      const stats = await conn.getStats();
      const transports = Array.from(stats.values()).filter(s => s.type === 'transport' && s.selectedCandidatePairId);
      if (transports.length === 1) {
        const pair = stats.get(transports[0].selectedCandidatePairId);
        localType ??= stats.get(pair?.localCandidateId)?.candidateType;
        remoteType ??= stats.get(pair?.remoteCandidateId)?.candidateType;
        if (typeof pair?.currentRoundTripTime === 'number' && Number.isFinite(pair.currentRoundTripTime) && pair.currentRoundTripTime >= 0) {
          rtt = Math.round(pair.currentRoundTripTime * 1000);
        }
      }
    }
  } catch { /* Older browsers do not necessarily expose selected-pair data. */ }
  return {localType,remoteType,rtt};
}
export function gatherIce(conn,turnServer) {
  return new Promise((resolve, reject) => {
    // Non-trickle signaling: never cut off TURN discovery just because a LAN
    // address arrived. Once all three paths exist, a stalled extra STUN/TCP
    // lookup need not hold up the whole offer/answer for twelve seconds.
    let quiet;
    const done = () => {
      clearTimeout(timeout); clearTimeout(quiet);
      conn.removeEventListener('icegatheringstatechange', check);
      conn.removeEventListener('icecandidate', check);
      resolve();
    };
    const check = () => {
      if (conn.iceGatheringState === 'complete') return done();
      if (!turnServer) return;
      clearTimeout(quiet);
      const kinds = new Set(Array.from((conn.localDescription?.sdp || '').matchAll(/^a=candidate:[^\r\n]*?\styp[ \t]+(host|srflx|relay)\b/gm), m => m[1]));
      if (kinds.size === 3) quiet = setTimeout(done,750);
    };
    const timeout = setTimeout(() => {
      if (!/^a=candidate:/m.test(conn.localDescription?.sdp || '')) reject(Error('未能收集直连地址；请检查本地网络权限。'));
      done();
    }, 12000);
    conn.addEventListener('icegatheringstatechange', check);
    conn.addEventListener('icecandidate', check);
    check();
  });
}
