import {
  closeSync, constants, fstatSync, fsyncSync, openSync, readSync,
  renameSync, unlinkSync, watch, writeFileSync, writeSync,
} from "node:fs";
import { basename, dirname } from "node:path";

// Inspect the opened file, not a path that could change before the read.
function privateContents(fd, limit) {
  const stat = fstatSync(fd);
  if (!stat.isFile() || stat.nlink !== 1 || stat.mode & 0o077 ||
      stat.uid !== process.getuid() || stat.size > limit)
    throw Error("Unsafe Share file");
  const data = Buffer.alloc(stat.size + 1);
  if (readSync(fd, data, 0, data.length, 0) !== stat.size)
    throw Error("Share file changed during read");
  return data.toString("utf8", 0, stat.size);
}

export function readPrivate(file, limit = 4096) {
  const fd = openSync(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    return privateContents(fd, limit).trim();
  } finally {
    closeSync(fd);
  }
}

const week = 7 * 24 * 60 * 60 * 1000;

// Keep the expiry with the secret: reopening a room must not renew it.
export function quickInvite(file, candidate, now = Date.now()) {
  const contents = JSON.stringify({link:candidate, created:now});
  try {
    writeFileSync(file, contents, {flag:"wx",mode:0o600});
  } catch (error) {
    if (error.code !== "EEXIST") throw error;
  }
  const saved = readPrivate(file);
  const {link,created} = JSON.parse(saved);
  if (!Number.isSafeInteger(created) || created < 0 || created > now || typeof link !== "string")
    throw Error("Invalid quick invitation");
  if (created + week <= now) {
    const temp = file + "." + crypto.randomUUID();
    writeFileSync(temp, contents, {flag:"wx",mode:0o600});
    try { renameSync(temp,file); }
    catch (error) { unlinkSync(temp); throw error; }
    return {link:candidate, contents, expires:now+week};
  }
  return {link, contents:saved, expires:created+week};
}

export function monitorInvite(file, link, revoked, observe = watch) {
  let watcher, timer, stopped = false, peers = 0;
  function close() {
    stopped = true;
    clearInterval(timer);
    watcher?.close();
  }
  function check() {
    if (stopped) return false;
    try {
      if (readPrivate(file) === link) return true;
    } catch {}
    close();
    revoked();
    return false;
  }
  function schedule() {
    clearInterval(timer);
    // Bound revocation even when the OS drops a directory notification.
    if (!stopped) timer = setInterval(check, watcher && peers === 0 ? 4000 : 1000);
  }
  function fallback() {
    watcher?.close();
    watcher = undefined;
    check();
    schedule();
  }
  // Watch the parent so an atomic replacement doesn't leave us on an old inode.
  try {
    watcher = observe(dirname(file), (_, name) => {
      if (!name || name === basename(file)) check();
    });
    watcher.once("error", fallback);
  } catch {
    watcher?.close();
    watcher = undefined;
  }
  check();
  schedule();
  return {
    check, close,
    presence(delta) {
      peers += delta;
      if (delta > 0) check();
      if (peers === 0 || peers === 1 && delta > 0) schedule();
    },
  };
}

// Each line is a 64-byte hex fingerprint. A revoked slot starts with '-'
// instead of a hex digit and is dropped on the next grant.
function readRoster(file, revoke) {
  let fd;
  try {
    fd = openSync(file, constants.O_NOFOLLOW | constants.O_NONBLOCK |
      (revoke ? constants.O_RDWR : constants.O_RDONLY));
  } catch (error) {
    if (!revoke && error.code === "ENOENT") return new Set();
    throw error;
  }
  try {
    const data = privateContents(fd, 4096);
    const slots = data ? data.split("\n") : [];
    if (slots.length > 32 || slots.some(id => !/^[a-f0-9-][a-f0-9]{63}$/.test(id)) ||
        new Set(slots).size !== slots.length)
      throw Error("Invalid device roster");
    const devices = new Set(slots.filter(id => !id.startsWith("-")));
    if (revoke) {
      if (!devices.delete(revoke)) throw Error("Device roster changed");
      // Avoid creating another file just to remove a grant on a full disk.
      if (writeSync(fd, "-", slots.indexOf(revoke) * 65, "ascii") !== 1)
        throw Error("Incomplete device revocation");
      fsyncSync(fd);
    }
    return devices;
  } finally {
    closeSync(fd);
  }
}

function replaceRoster(file, devices) {
  const temp = file + "." + crypto.randomUUID();
  const fd = openSync(temp, "wx", 0o600);
  try {
    try {
      writeFileSync(fd, [...devices].join("\n"));
      fsyncSync(fd);
    } finally {
      closeSync(fd);
    }
    renameSync(temp, file);
  } catch (error) {
    try { unlinkSync(temp); } catch {}
    throw error;
  }
}

export function deviceRoster(file) {
  let trusted = file ? readRoster(file) : new Set();
  return {
    has(id) {
      // Another bridge may have owned this room during a relay reconnect.
      if (file) trusted = readRoster(file);
      return trusted.has(id);
    },
    get size() { return trusted.size; },
    codes: () => [...trusted].map(id => id.slice(0, 20)),
    grant(id) {
      if (typeof id !== "string" || !/^[a-f0-9]{64}$/.test(id)) throw Error("Invalid fingerprint");
      const next = file ? readRoster(file) : new Set(trusted);
      if (next.size >= 32 || [...next].some(key => key.startsWith(id.slice(0,20))))
        throw Error("Device roster full or ambiguous fingerprint");
      next.add(id);
      if (file) replaceRoster(file, next);
      trusted = next;
    },
    revoke(code) {
      if (typeof code !== "string" || !/^[a-f0-9]{20}$/.test(code)) throw Error("Invalid device code");
      if (file) trusted = readRoster(file);
      const id = [...trusted].find(id => id.startsWith(code));
      if (!id) return false;
      if (file) trusted = readRoster(file, id);
      else trusted.delete(id);
      return true;
    },
  };
}
