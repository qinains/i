// SDP and non-trickle negotiation only. The product owns peer lifetime,
// device verification and data-channel authorization.
export function description(value,type){
  if(value?.type!==type || typeof value.sdp!=='string' || value.sdp.length>60000 || !value.sdp.startsWith('v=0'))return null;
  return {type,sdp:value.sdp};
}
export function parseDescription(text,type,allowRelay=false){
  if(!text||text.length>65536)throw Error('连接码格式无效。');
  let value;
  try {value=description(JSON.parse(text),type);}catch{throw Error('连接码格式无效。');}
  if(!value)throw Error('连接码方向或格式无效。');
  if(!allowRelay&&/^a=candidate:[^\r\n]*[ \t]typ[ \t]+relay(?:[ \t\r]|$)/mi.test(value.sdp))throw Error('不接受中继候选；只允许 P2P 直连。');
  return value;
}
export async function negotiate(conn,kind,{remote,restart=false,gather,current=()=>true}={}){
  const active=()=>{if(!current()||conn.signalingState==='closed')throw Error('Connection superseded');};
  active();
  if(remote){await conn.setRemoteDescription(remote);active();}
  if(kind==='remote')return;
  if(kind!=='offer'&&kind!=='answer')throw Error('Invalid negotiation');
  const local=kind==='offer'?await conn.createOffer(restart?{iceRestart:true}:undefined):await conn.createAnswer();
  active();await conn.setLocalDescription(local);active();
  if(gather){await gather(conn);active();}
  // werift and lightweight native adapters may expose a plain description.
  const {type,sdp}=conn.localDescription;
  return {type,sdp};
}
