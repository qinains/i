// MQTT 3.1.1 over secure WebSocket. One clean session, one exact QoS 0 inbox.
// Shared by NSH and the packaged Web controller; intentionally no offline queue.
export function openMqtt(url, credentials, handlers, Socket = WebSocket, app = 'relay') {
  if (!/^[a-z][a-z0-9-]{0,31}$/.test(app)) throw Error('Invalid application');
  const {clientId,ticket,scope}=credentials;
  const room=app==='i-share';
  if (room && (typeof scope!=='string' || !/^[\w-]{22}$/.test(scope))) throw Error('Invalid MQTT scope');
  if (!room && scope!==undefined) throw Error('Unexpected room scope');
  if (!/^[\w-]{22}$/.test(clientId) || !/^[\w-]{43}$/.test(ticket)) throw Error('Invalid MQTT grant');
  const socket=new Socket(url,'mqtt');
  socket.binaryType='arraybuffer';
  const encoder=new TextEncoder(), decoder=new TextDecoder();
  const topic=`${app}/v1/${room ? scope+'/' : ''}${clientId}`, inbox=topic+'/down';
  const field=value=>{const bytes=encoder.encode(value);return [bytes.length>>8,bytes.length&255,...bytes];};
  let stage=0, closed=false, pending=new Uint8Array(0);
  function write(header,body=[]) {
    if (closed || socket.readyState!==1 || socket.bufferedAmount>131072 || body.length>65536) return false;
    const frame=[header];let n=body.length;
    do {const b=n&127;n>>>=7;frame.push(b|(n?128:0));} while(n);
    try { socket.send(new Uint8Array([...frame,...body]).buffer);return true; } catch {return false;}
  }
  function close(code=1000) {
    if (closed) return;
    if (stage===2 && code===1000) write(0xe0);
    closed=true;
    try {socket.close();} catch {}
    handlers.close(code);
  }
  function packet(header,body) {
    if (stage===0 && header===0x20 && body.length===2 && !body[0] && !body[1]) {
      stage=1;
      if (!write(0x82,[0,1,...field(inbox),0])) close(1006);
    } else if (stage===1 && header===0x90 && body.length===3 && !body[0] && body[1]===1 && !body[2]) {
      stage=2;handlers.message({op:'ready'});
    } else if (stage===2 && header===0xd0 && !body.length) handlers.message({op:'pong'});
    else if (stage===2 && header===0x30 && body.length>=2) {
      const start=2+body[0]*256+body[1];
      if (start>body.length || decoder.decode(body.subarray(2,start))!==inbox) return close(1002);
      let message;try {message=JSON.parse(decoder.decode(body.subarray(start)));} catch {return close(1002);}
      if (typeof message?.op==='string') handlers.message(message);
    } else close(1002);
  }
  socket.onopen=()=>{
    // Clean session, username, one-time password, Keep Alive 40 s (60 s timeout).
    if (!write(0x10,[...field('MQTT'),4,194,0,40,...field(clientId),...field(app),...field(ticket)])) close(1006);
  };
  socket.onmessage=event=>{
    if (closed || !(event.data instanceof ArrayBuffer) || event.data.byteLength>131072) return close(1002);
    const bytes=new Uint8Array(pending.length+event.data.byteLength);
    bytes.set(pending);bytes.set(new Uint8Array(event.data),pending.length);
    let i=0;
    while (i<bytes.length && !closed) {
      const start=i, header=bytes[i++];let length=0, shift=0;
      for (;;) {
        if (i===bytes.length) {pending=bytes.slice(start);return;}
        const b=bytes[i++];length|=(b&127)<<shift;
        if (length>65536 || (shift>=14 && (b&128))) return close(1002);
        if (!(b&128)) break;
        shift+=7;
      }
      if (bytes.length-i<length) {pending=bytes.slice(start);return;}
      packet(header,bytes.subarray(i,i+length));i+=length;
    }
    pending=new Uint8Array(0);
  };
  socket.onclose=e=>close(e.code);
  socket.onerror=()=>close(1006);
  return {close,ping:()=>stage===2 && write(0xc0),send:message=>stage===2 && write(0x30,[...field(topic+'/up'),...encoder.encode(JSON.stringify(message))])};
}
