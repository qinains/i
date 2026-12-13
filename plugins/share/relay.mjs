import http from "node:http";
import { readFileSync } from "node:fs";
import { WebSocketServer } from "ws";

const assets = new Map(
  ["index.html", "wire.mjs", "replay.mjs", "guest.mjs", "projects.mjs", "labels.mjs", "render.mjs", "input.mjs", "history.mjs"].map((name) => [
    name === "index.html" ? "/" : "/" + name,
    readFileSync(new URL(name, import.meta.url)),
  ]),
);
const server = http.createServer((req, res) => {
  const asset = req.url.startsWith("/share/") ? req.url.slice("/share".length) : req.url;
  if (!assets.has(asset)) return res.writeHead(404).end();
  res
    .writeHead(200, {
      "Content-Type":
        asset === "/" ? "text/html; charset=utf-8" : "text/javascript",
      "Cache-Control": "no-store",
      "Referrer-Policy": "no-referrer",
      "X-Content-Type-Options": "nosniff",
      "Cross-Origin-Opener-Policy": "same-origin",
      "Cross-Origin-Resource-Policy": "same-origin",
      "Content-Security-Policy":
        "default-src 'none'; script-src 'self'; connect-src 'self' wss: ws:; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
    })
    .end(assets.get(asset));
});
const rooms = new Map();
const sockets = new WebSocketServer({
  server,
  maxPayload: 65536,
  perMessageDeflate: false,
  verifyClient({ req }) {
    const origin = req.headers.origin;
    if (origin === undefined) return true; // Native clients do not send Origin.
    const host = req.headers.host;
    return origin === "https://" + host ||
      (/^(localhost|127\.0\.0\.1)(:\d+)?$/.test(host) && origin === "http://" + host);
  },
});
function send(socket, value) {
  if (!socket || socket.readyState !== 1) return;
  if (socket.bufferedAmount > 1024 * 1024) return socket.terminate();
  socket.send(JSON.stringify(value));
}
sockets.on("connection", (ws, req) => {
  ws.on("error", () => ws.terminate());
  const match = /^\/r\/([a-f0-9-]{36})\/(host|guest)$/.exec(req.url);
  if (!match || sockets.clients.size > 512) return ws.close();
  const [, id, role] = match;
  const hosting = role === "host";
  if (hosting && (rooms.has(id) || rooms.size >= 256)) return ws.close();
  if (hosting) rooms.set(id, { host: ws, guests: new Map() });
  const room = rooms.get(id);
  if (!room || room.guests.size >= 8) return ws.close();
  const peer = crypto.randomUUID();
  let windowStart = Date.now(),
    bytes = 0,
    frames = 0;
  if (!hosting) room.guests.set(peer, ws);
  send(ws, hosting ? { ready: peer, peerClose: true } : { ready: peer });
  if (!hosting) send(room.host, { open: peer });
  ws.on("message", (raw) => {
    const now = Date.now();
    if (now - windowStart >= 10000) {
      windowStart = now;
      bytes = frames = 0;
    }
    bytes += raw.length;
    if (++frames > 4096 || bytes > 16 * 1024 * 1024) return ws.terminate();
    try {
      const { peer: to, data, close } = JSON.parse(raw);
      if (hosting && typeof close === "string") return room.guests.get(close)?.close();
      if (typeof data !== "string") return ws.close();
      if (hosting) send(room.guests.get(to), { peer: to, data });
      else send(room.host, { peer, data });
    } catch {
      ws.close();
    }
  });
  ws.on("close", () => {
    if (hosting) {
      rooms.delete(id);
      for (const guest of room.guests.values()) guest.close();
    } else {
      room.guests.delete(peer);
      send(room.host, { close: peer });
    }
  });
});
setInterval(() => {
  for (const ws of sockets.clients) {
    if (ws.waiting) ws.terminate();
    else {
      ws.waiting = true;
      ws.once("pong", () => {
        ws.waiting = false;
      });
      ws.ping();
    }
  }
}, 25000).unref();
server.listen(Number(process.env.PORT ?? 7466), "127.0.0.1", () =>
  console.log("http://127.0.0.1:" + server.address().port),
);
