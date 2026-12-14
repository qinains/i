// Isolated view-only fixture. Pipe the host's stdout to the guest, never a log.
import { createInterface } from "node:readline";
import { randomBytes, randomUUID } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";
import assert from "node:assert/strict";
import WS from "ws";
import { connect, iceServers } from "../wire.mjs";

const [, , role, port, path] = process.argv;
assert.ok(["host","guest"].includes(role) && ["json","binary","ice","slow"].includes(path));
assert.ok(/^\d+$/.test(port));
const hosting = role === "host";
const data = id => id + ": synthetic build output / 参数和状态 / " + "abcdefgh".repeat(512);
setTimeout(() => { console.error("Synthetic test timed out"); process.exit(1); }, 45000);
let ws, count = 0, connections = 0, route;
globalThis.WebSocket = class extends WS {
  constructor(...args) {
    super(...args);
    ws = this;
  }
};
const lines = createInterface({input:process.stdin});
const fragment = hosting ? randomUUID() + "." + randomBytes(32).toString("base64url")
  : (await lines[Symbol.asyncIterator]().next()).value;
lines.close();
if (path === "ice" && process.env.I_SHARE_TEST_STUN) iceServers.push({urls:process.env.I_SHARE_TEST_STUN});
const rtc = async (iceServers,trickle) => {
  if (path !== "ice") throw Error("Synthetic relay only");
  const { RTCPeerConnection } = await import("werift");
  return new RTCPeerConnection({iceServers, iceUseDefaultStunServer:false, iceUseIpv6:true,
    iceGatheringCompletion:trickle ? "standard" : "blocking"});
};
const pair = await crypto.subtle.generateKey({name:"ECDH",namedCurve:"P-256"},false,["deriveBits"]);
const session = await connect({
  link:"http://127.0.0.1:" + port + "/#" + fragment, hosting, mode:"view",
  rtc, relayAfter:0, binaryEnabled:path !== "json",
  authorizeDevice:()=>true, deviceKey:()=>pair,
  closed(){process.exit(1);},
  status(name) {
    if (hosting) return console.log(fragment);
    route = name;
    connections++;
  },
  quality(ms, name="P2P"){ route = name; },
  async receive(msg) {
    if (hosting || !("output" in msg)) return;
    if (path === "slow") await sleep(20 + count % 5 * 10);
    if (msg.output !== data(count)) process.exit(2);
    count++;
    if ((count === 20 && path !== "ice") || (path === "slow" && count === 60)) ws.terminate();
  },
});
if (hosting) {
  while (!session.active) await sleep(20);
  await sleep(path === "ice" ? 16000 : 250);
  if (path === "ice") console.error("Host ICE:",session.stats());
  for (let i = 0; i < 96; i++) {
    session.broadcast({output:data(i)});
    await sleep(15 + i % 11);
  }
  await sleep(8000);
} else {
  while (count < 96) await sleep(50);
  const stats = session.stats();
  assert.equal(stats.binary, path !== "json");
  if (path !== "ice") assert.equal(connections, path === "slow" ? 3 : 2);
  if (path === "binary") assert.ok(stats.saved > 300000);
  console.log(JSON.stringify({path, route, count, connections, ...stats}));
}
process.exit(0);
