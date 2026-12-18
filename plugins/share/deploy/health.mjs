import { readFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import { WebSocket } from "ws";
import { openMqtt } from "./mqtt.mjs";
import { setTimeout as sleep } from "node:timers/promises";

const base = new URL(process.argv[2]);
const viewer = JSON.parse(await readFile(new URL("viewer.json", import.meta.url), "utf8"));
async function check() {
  const signal = AbortSignal.timeout(6000);
  await Promise.all(viewer.map(async name => {
    const res = await fetch(new URL(name === "index.html" ? "." : name, base), { signal, redirect: "error" });
    if (!res.ok || !Buffer.from(await res.arrayBuffer()).equals(await readFile(new URL(name, import.meta.url))))
      throw Error("Unexpected deployed asset: " + name);
  }));
  const url = base.origin.replace(/^http/, "ws") + "/r/" + randomUUID() + "/";
  const sockets = [];
  try {
    await new Promise((resolve, reject) => {
      const probe = randomUUID();
      const timer = AbortSignal.timeout(5000);
      timer.onabort = () => reject(Error("WebSocket timeout"));
      function open(role, receive) {
        const socket = new WebSocket(url + role, { origin: base.origin });
        sockets.push(socket);
        socket.on("error", reject);
        socket.on("message", (data, binary) => {
          try { receive(binary ? data : JSON.parse(data), socket); } catch (error) { reject(error); }
        });
      }
      let peer, packet, closing = false;
      let mqttReady=false, relayReady=false;
      function done() { if(mqttReady && relayReady) resolve(); }
      open("host", (message, host) => {
        if(message.signal==='grant') {
          class Probe extends WebSocket {
            constructor(address,protocol) {
              super(address,protocol,{origin:base.origin});
              sockets.push(this);
            }
          }
          const mq=openMqtt(base.origin.replace(/^http/,"ws")+"/r/mqtt",message,{
            message(value) {
              if(value.op==='ready') mq.ping();
              if(value.op==='pong') {mqttReady=true;done();}
            },
            close(){if(!mqttReady) reject(Error("MQTT handshake failed"));}
          },Probe);
        }
        if (message.ready) {
          if(message.mqtt) host.send(JSON.stringify({signal:'ticket'}));
          else mqttReady=true;
          if (message.peerClose !== true) throw Error("Relay lacks peer close support");
          if (message.binary !== true) throw Error("Relay lacks binary support");
          open("guest", (reply, guest) => {
            if (reply.ready) {
              peer = reply.ready;
              guest.send(JSON.stringify({data: probe}));
            }
            if (reply.data === probe) {
              packet = Buffer.from(peer + probe);
              guest.send(packet);
            }
            if (Buffer.isBuffer(reply) && reply.equals(packet)) {
              closing = true;
              host.send(JSON.stringify({close: peer}));
            }
          });
        }
        if (closing && message.close === peer) {relayReady=true;done();}
        if (Buffer.isBuffer(message) && message.equals(packet)) host.send(message);
        if (message.data === probe) host.send(JSON.stringify({peer: message.peer, data: probe}));
      });
    });
  } finally {
    for (const socket of sockets) socket.terminate();
  }
}
for (let attempt = 0; ; attempt++) {
  try { await check(); break; } catch (error) {
    if (attempt === 3) throw error;
    await sleep(500 * 2 ** attempt);
  }
}
