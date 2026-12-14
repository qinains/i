import { createSocket } from "node:dgram";
import { randomBytes } from "node:crypto";

// One cache per bridge, driven by activity rather than a background interval.
export function stunDiscovery(probe = bindingAvailable, now = () => performance.now()) {
  let next = 0, pending, failures = 0, servers = [];
  function refresh() {
    if (pending) return pending;
    if (now() < next) return;
    pending = Promise.resolve().then(() => probe("i.lninl.com", 3478))
      .catch(() => false).then(ok => {
        if (ok) {
          servers = [{urls:"stun:i.lninl.com:3478"}];
          failures = 0;
          next = now() + 300000;
        } else {
          // A single lost datagram should not undo a working configuration.
          if (++failures >= 2) servers = [];
          next = now() + Math.min(120000, 15000 * 2 ** (failures - 1));
        }
        pending = undefined;
      });
    return pending;
  }
  return { refresh, get servers() { return servers; } };
}

// Check reachability before asking every peer to wait on a blocked UDP port.
// Never reuse a mapping: each ICE transport owns its own socket.
export function bindingAvailable(host, port, timeout = 1200) {
  return new Promise(resolve => {
    const socket = createSocket("udp4");
    const request = Buffer.concat([Buffer.from("000100002112a442", "hex"), randomBytes(12)]);
    let done = false;
    function finish(ok) {
      if (done) return;
      done = true;
      clearTimeout(timer);
      socket.close();
      resolve(ok);
    }
    const timer = setTimeout(() => finish(false), timeout);
    socket.on("error", () => finish(false));
    socket.on("message", data => {
      if (data.length < 20 || data.readUInt16BE() !== 0x101 ||
          data.readUInt16BE(2) !== data.length - 20 ||
          !data.subarray(4,20).equals(request.subarray(4))) return;
      for (let i = 20; i + 4 <= data.length;) {
        const size = data.readUInt16BE(i + 2);
        if (i + 4 + size > data.length) return;
        if (data.readUInt16BE(i) === 0x20 && size === 8 && data[i+5] === 1)
          return finish(true);
        i += 4 + ((size + 3) & ~3);
      }
    });
    socket.connect(port, host, () => {
      if (!done) socket.send(request);
    });
  });
}
