// One cache per bridge, driven by activity rather than a background interval.
export function discoverStun(probe, now = () => performance.now(), endpoint = {host:"ice.test.lninl.com",port:3479}) {
  let next = 0, pending, failures = 0, servers = [];
  function refresh() {
    if (pending) return pending;
    if (now() < next) return;
    pending = Promise.resolve().then(() => probe(endpoint.host, endpoint.port))
      .catch(() => false).then(ok => {
        if (ok) {
          servers = [{urls:`stun:${endpoint.host}:${endpoint.port}`}];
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

