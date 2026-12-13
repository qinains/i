import { readFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import { WebSocket } from "ws";
import { setTimeout as sleep } from "node:timers/promises";

const base = new URL(process.argv[2]);
async function check() {
  const signal = AbortSignal.timeout(6000);
  await Promise.all(["index.html", "guest.mjs", "history.mjs", "input.mjs", "labels.mjs", "projects.mjs", "render.mjs", "wire.mjs", "replay.mjs"].map(async name => {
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
        socket.on("message", data => {
          try { receive(JSON.parse(data), socket); } catch (error) { reject(error); }
        });
      }
      let peer, closing = false;
      open("host", (message, host) => {
        if (message.ready) {
          if (message.peerClose !== true) throw Error("Relay lacks peer close support");
          open("guest", (reply, guest) => {
            if (reply.ready) {
              peer = reply.ready;
              guest.send(JSON.stringify({data: probe}));
            }
            if (reply.data === probe) {
              closing = true;
              host.send(JSON.stringify({close: peer}));
            }
          });
        }
        if (closing && message.close === peer) resolve();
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
