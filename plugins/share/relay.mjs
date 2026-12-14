import http from "node:http";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { WebSocketServer } from "ws";
import viewer from "./viewer.json" with { type: "json" };

const assets = new Map(
  viewer.map((name) => [
    name === "index.html" ? "/" : "/" + name,
    readFileSync(new URL(name, import.meta.url)),
  ]),
);
const tags = new Map(Array.from(assets, ([name, data]) =>
  [name, '"' + createHash("sha256").update(data).digest("hex") + '"']));
const server = http.createServer((req, res) => {
  const asset = req.url.startsWith("/share/") ? req.url.slice("/share".length) : req.url;
  if (!assets.has(asset)) return res.writeHead(404).end();
  res.setHeader("Cache-Control", "private, no-cache");
  res.setHeader("ETag", tags.get(asset));
  if (req.headers["if-none-match"] === tags.get(asset)) return res.writeHead(304).end();
  res
    .writeHead(200, {
      "Content-Type":
        asset === "/" ? "text/html; charset=utf-8" : "text/javascript",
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
  socket.send(Buffer.isBuffer(value) ? value : JSON.stringify(value));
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
  send(ws, hosting ? { ready: peer, peerClose: true, binary:true } : { ready: peer });
  if (!hosting) send(room.host, { open: peer });
  ws.on("message", (raw, binary) => {
    const now = Date.now();
    if (now - windowStart >= 10000) {
      windowStart = now;
      bytes = frames = 0;
    }
    bytes += raw.length;
    if (++frames > 4096 || bytes > 16 * 1024 * 1024) return ws.terminate();
    if (binary) {
      if (raw.length < 69 || raw.length > 60000) return ws.close();
      const to = raw.toString("latin1", 0, 36);
      if (!hosting && to !== peer) return ws.close();
      return send(hosting ? room.guests.get(to) : room.host, raw);
    }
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
