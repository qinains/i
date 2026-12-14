// Offline PTY fixture. Use the same restricted Unix socket as a paired guest.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createConnection } from "node:net";
import { randomUUID } from "node:crypto";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const [, , , dir, mode, flag] = process.argv;
const root = process.env.UI_TEST_ROOT;
if (!root || flag !== "--link" || !["view", "control"].includes(mode)) throw Error("fixture only");
const { nonce, socket } = JSON.parse(readFileSync(join(dir, "endpoint.json")));
process.stdin.resume();
console.log("http://127.0.0.1/offline");
console.log("join:Ada");
while (!existsSync(join(root, "local.txt"))) await sleep(50);
const request = {
  method: "submit",
  input: { id: randomUUID(), text: "remote task", intent: "follow_up" },
};
const bytes = Buffer.from(JSON.stringify({ nonce, restrict_to: mode, request }));
const header = Buffer.alloc(4);
header.writeUInt32BE(bytes.length);
const client = createConnection(socket);
client.write(Buffer.concat([header, bytes]));
let body = Buffer.alloc(0);
client.on("data", chunk => {
  body = Buffer.concat([body,chunk]);
  if (body.length < 4 || body.length !== body.readUInt32BE()+4) return;
  if (mode === "view" && JSON.parse(body.subarray(4)).type === "rejected")
    writeFileSync(join(root,"denied"),"ok");
  client.destroy();
});
