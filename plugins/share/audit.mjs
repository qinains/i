import { constants, openSync, fstatSync, writeSync, closeSync } from "node:fs";
import { join } from "node:path";

// Only server-defined fields cross this boundary. Never serialize a request.
export function auditLog(dir, mode) {
  const file = join(dir, "share-audit.jsonl");
  const flags = constants.O_APPEND | constants.O_CREAT | constants.O_WRONLY |
    constants.O_NOFOLLOW | constants.O_NONBLOCK;
  return (device, action, result, event = crypto.randomUUID()) => {
    if (!/^[a-f0-9]{20}$/.test(device)) throw Error("Missing Share identity");
    const fd = openSync(file, flags, 0o600);
    try {
      const stat = fstatSync(fd);
      if (!stat.isFile() || stat.nlink !== 1 || stat.uid !== process.getuid() ||
          stat.mode & 0o077 || stat.size >= 16 * 1024 * 1024)
        throw Error("Unsafe or full Share audit log");
      const record = Buffer.from(JSON.stringify({
        time: new Date().toISOString(), event, device, mode, action, result,
      }) + "\n");
      if (writeSync(fd, record) !== record.length) throw Error("Incomplete audit record");
      return event;
    } finally {
      closeSync(fd);
    }
  };
}

export async function audited(audit, device, action, run, signal) {
  // The peer can disappear while a prerequisite such as the model catalog
  // is pending. This fence does not cancel already-dispatched mutations.
  signal?.throwIfAborted();
  const id = audit(device, action, "requested");
  let outcome = "unknown";
  try {
    const response = await run();
    outcome = ["receipt", "accepted", "answer_accepted"].includes(response.type)
      ? "accepted" : "rejected";
    return response;
  } finally {
    audit(device, action, outcome, id);
  }
}
