import {incoming, outgoing} from "./replay.mjs";
const utf = new TextEncoder();
const encode = (bytes) => btoa(String.fromCharCode(...bytes));
const decode = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
const curve = { name: "ECDH", namedCurve: "P-256" };
async function fingerprint(bytes) {
  const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  return Array.from(hash, b => b.toString(16).padStart(2, "0")).join("");
}
async function deviceChannel(pair, raw, salt, room) {
  if (raw.length !== 65 || raw[0] !== 4) throw Error("Invalid device key");
  const publicKey = await crypto.subtle.importKey("raw", raw, curve, false, []);
  const bits = await crypto.subtle.deriveBits({ name: "ECDH", public: publicKey }, pair.privateKey, 256);
  const material = await crypto.subtle.importKey("raw", bits, "HKDF", false, ["deriveKey"]);
  return crypto.subtle.deriveKey({
    name: "HKDF", hash: "SHA-256", salt, info: utf.encode("i-share-device:" + room),
  }, material, { name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);
}
// v1 bearer rooms cannot negotiate the device-bound channel.
const protocol = { min: 2, max: 2 };
export function negotiateVersion(remote) {
  if (!Number.isSafeInteger(remote?.min) || !Number.isSafeInteger(remote?.max) ||
      remote.min < 1 || remote.min > remote.max) return null;
  const version = Math.min(protocol.max, remote.max);
  return version >= Math.max(protocol.min, remote.min) ? version : null;
}
// Resume only the outgoing live event stream. Never retry a guest submission.
export async function connect(options) {
  const { hosting, status, closed, receive } = options;
  if (typeof (hosting ? options.authorizeDevice : options.deviceKey) !== "function")
    throw Error("Share requires device pairing");
  const source = outgoing(), sink = incoming(receive);
  let retries = 0, current, incompatible = false;
  async function dial() {
    current = await openSocket({
      ...options,
      resume: sink.resume,
      incompatible() { incompatible = true; },
      replay(msg, send) {
        const gap = source.replay(msg,send);
        const snapshot = options.snapshot?.();
        if (snapshot) send(snapshot);
        // Request recovery only after the buffered suffix has been delivered.
        if (gap) send({ gap: true, notice: "Stream gap: earlier updates unavailable" });
      },
      receive: hosting ? receive : sink.deliver,
      status(...args) {
        retries = 0;
        status(...args);
      },
      closed() {
        current = null;
        if (incompatible) return (options.incompatible ?? closed)();
        retries++;
        if (options.reconnect === false || (!options.keepAlive && retries > 8))
          return closed();
        options.offline?.();
        setTimeout(
          () => dial().catch(closed),
          Math.min(options.keepAlive ? 30000 : 8000, 500 * 2 ** (retries - 1)),
        );
      },
    });
  }
  await dial();
  return {
    get active() {
      return !!current?.active;
    },
    broadcast(msg) {
      if (!hosting) return current?.broadcast(msg);
      if ("question" in msg) return current?.broadcast(msg);
      const packet = source.append(msg);
      current?.broadcast(packet);
    },
  };
}
async function openSocket({
  link,
  hosting = false,
  mode,
  rtc,
  receive,
  status,
  quality,
  incompatible,
  presence,
  authorizeDevice,
  deviceKey,
  pairing,
  closed,
  replay,
  resume,
}) {
  const url = new URL(link);
  const match = /^#([a-f0-9-]{36})\.([\w-]{43})$/.exec(url.hash);
  if (
    !match || url.username || url.password || url.search ||
    !["/", "/share/"].includes(url.pathname) ||
    !(
      url.protocol === "https:" ||
      (url.protocol === "http:" &&
        ["localhost", "127.0.0.1"].includes(url.hostname))
    )
  )
    throw Error("Invalid share URL");
  const [, room, secret] = match;
  const salt = decode(secret.replaceAll("-", "+").replaceAll("_", "/"));
  const key = await crypto.subtle.importKey(
    "raw",
    salt,
    "AES-GCM",
    false,
    ["encrypt", "decrypt"],
  );
  const socket = new WebSocket(
    url.origin.replace(/^http/, "ws") +
      "/r/" +
      room +
      (hosting ? "/host" : "/guest"),
  );
  const peers = new Map();
  let peerClose = false;
  const deadline = setTimeout(() => socket.close(), 8000);
  socket.onclose = () => {
    clearTimeout(deadline);
    for (const p of peers.values()) p.close();
    closed();
  };
  function peer(id) {
    let pc,
      channel,
      timer,
      direct = false,
      active = false,
      dead = false,
      pending = 0;
    let version, monitor, probing = 0, lastProbe = 0, fallbackIce, nextTry = 0, retryDelay = 60000;
    let upgrading = false;
    const early = [], held = [];
    let handshake = setTimeout(close, hosting ? 120000 : 25000);
    let channelKey = key, ephemeral, deviceCode;
    const lifetime = new AbortController();
    let outgoing = Promise.resolve(),
      incoming = Promise.resolve(),
      queued = 0;
    const sent = [0, 0],
      seen = [0, 0];
    let challenge = hosting ? crypto.randomUUID() : null;
    function close(notify = true) {
      if (dead) return;
      dead = true;
      lifetime.abort();
      clearTimeout(handshake);
      clearTimeout(timer);
      clearInterval(monitor);
      peers.delete(id);
      if (active && hosting) presence?.(-1);
      // A discarded host-side peer cannot answer a guest still on the relay.
      if (hosting && notify && peerClose && socket.readyState === 1)
        socket.send(JSON.stringify({ close: id }));
      pc?.close();
      if (!hosting) socket.close();
    }
    function params(iv, fromHost, path, n) {
      return {
        name: "AES-GCM",
        iv,
        additionalData: utf.encode([room, id, fromHost, path, n].join(":")),
      };
    }
    const parts = ["", ""];
    function send(value, path = Number(direct)) {
      if (upgrading && arguments.length === 1) {
        if (held.length >= 32) return close();
        held.push(value);
        return;
      }
      if ((mode === "control" || mode === "write")) {
        const raw = JSON.stringify(value);
        if (utf.encode(raw).length > 36000) {
          if (raw.length > 524288) return close();
          for (let i = 0; i < raw.length; i += 8500)
            sendFrame(
              {
                fragment: raw.slice(i, i + 8500),
                last: i + 8500 >= raw.length,
              },
              path,
            );
          return;
        }
      }
      sendFrame(value, path);
    }
    function sendFrame(value, path) {
      if (dead || ++queued > 256) return close();
      const frameKey = channelKey;
      outgoing = outgoing
        .then(async () => {
          if (dead) return;
          const n = ++sent[path],
            iv = crypto.getRandomValues(new Uint8Array(12));
          const body = await crypto.subtle.encrypt(
            params(iv, hosting, path, n),
            frameKey,
            utf.encode(JSON.stringify(value)),
          );
          const data =
            n + "." + encode(iv) + "." + encode(new Uint8Array(body));
          if (data.length > 60000) return close();
          if (
            path &&
            channel?.readyState === "open" &&
            channel.bufferedAmount < 1048576
          )
            channel.send(data);
          else if (
            !path &&
            socket.readyState === 1 &&
            socket.bufferedAmount < 1048576
          )
            socket.send(JSON.stringify({ peer: id, data }));
          else close();
          queued--;
        })
        .catch(close);
    }
    function checkPath() {
      if (dead || !active) return;
      const now = performance.now();
      if (direct) {
        if (probing && now - lastProbe > 35000) return close();
        if (!probing) {
          lastProbe = now;
          probing = now + 1;
          send({ challenge, probe: probing });
        }
      } else if (upgrading) {
        if (now - lastProbe > 20000) close();
      } else if (now >= nextTry) {
        nextTry = now + retryDelay;
        retryDelay = Math.min(300000, retryDelay * 2);
        pc?.close();
        channel = null;
        negotiate(null, fallbackIce).catch(() => {});
      }
    }
    function activate(p2p) {
      clearTimeout(handshake);
      clearTimeout(timer);
      direct = p2p;
      active = true;
      if (hosting) presence?.(1);
      if (!hosting) {
        nextTry = performance.now() + retryDelay;
        monitor = setInterval(checkPath, 15000);
      }
      if (hosting) send({ connected: p2p ? "P2P" : "Relay", mode });
    }
    function choose(p2p) {
      if (dead || hosting || active) return;
      send({ select: true, version, challenge, ...resume() }, Number(p2p));
      activate(p2p);
    }
    function bind(dc) {
      channel = dc;
      const state = () => {
        if (dc !== channel || dead) return;
        if (dc.readyState === "open") {
          if (!active) choose(true);
          else if (!hosting && !direct && !upgrading) {
            upgrading = true;
            lastProbe = performance.now();
            send({ challenge, upgrade: true }, 0);
          }
        }
        if (dc.readyState === "closed" && direct) {
          if (!hosting) socket.close();
        }
      };
      if (dc.onMessage?.subscribe) {
        dc.onMessage.subscribe((raw) => read(String(raw), 1));
        dc.stateChanged.subscribe(state);
      } else {
        dc.onmessage = (e) => read(e.data, 1);
        dc.onopen = dc.onclose = state;
      }
      state();
    }
    async function negotiate(offer, ice) {
      pc = await rtc(ice);
      if (dead) return pc.close();
      if (hosting) {
        if (pc.onDataChannel?.subscribe) pc.onDataChannel.subscribe(bind);
        else pc.ondatachannel = (e) => bind(e.channel);
        await pc.setRemoteDescription({ type: "offer", sdp: offer });
      } else bind(pc.createDataChannel("share"));
      await pc.setLocalDescription(
        hosting ? await pc.createAnswer() : await pc.createOffer(),
      );
      if (pc.iceGatheringState !== "complete" && pc.addEventListener)
        await new Promise((resolve) => {
          const timeout = setTimeout(resolve, 3500);
          pc.addEventListener("icegatheringstatechange", () => {
            if (pc.iceGatheringState === "complete") {
              clearTimeout(timeout);
              resolve();
            }
          });
        });
      send(
        { challenge, [hosting ? "answer" : "offer"]: pc.localDescription.sdp },
        0,
      );
    }
    async function handle(msg, path) {
      // Only the key exchange uses the invitation key. Even a recorded device
      // public key cannot decrypt the fresh challenge or activate a peer.
      if (hosting && channelKey === key) {
        version = negotiateVersion(msg.protocol);
        if (!version || msg.version !== version) return close();
        if (!ephemeral || typeof msg.device !== "string" || msg.device.length !== 88) return close();
        const raw = decode(msg.device);
        const next = await deviceChannel(ephemeral, raw, salt, room);
        ephemeral = null;
        channelKey = next;
        const identity = await fingerprint(raw);
        deviceCode = identity.slice(0, 20);
        const grant = authorizeDevice(identity, lifetime.signal, close);
        if (grant instanceof Promise) send({ pendingPair: true }, 0);
        if (!(await grant) || dead) return close();
        send({ hello: challenge, protocol, mode, ice: iceServers }, 0);
        return;
      }
      if (!hosting && channelKey === key) {
        version = negotiateVersion(msg.protocol);
        if (!version || typeof msg.pair !== "string" || msg.pair.length !== 88) {
          incompatible();
          return close();
        }
        clearTimeout(handshake);
        handshake = setTimeout(close, 120000);
        const pair = await deviceKey(room);
        const raw = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
        const next = await deviceChannel(pair, decode(msg.pair), salt, room);
        deviceCode = (await fingerprint(raw)).slice(0, 20);
        send({ device: encode(raw), protocol, version }, 0);
        channelKey = next;
        return;
      }
      if (!hosting && !challenge && deviceCode && msg.pendingPair) {
        pairing?.(deviceCode);
        return;
      }
      if (!hosting && !challenge && msg.hello) {
        if (version !== negotiateVersion(msg.protocol)) {
          incompatible();
          return close();
        }
        challenge = msg.hello;
        mode = msg.mode;
        timer = setTimeout(() => choose(false), 12000);
        fallbackIce = msg.ice;
        negotiate(null, msg.ice).catch(() => choose(false));
      } else if (hosting && msg.challenge === challenge && msg.offer && (!pc || (active && !direct))) {
        pc?.close();
        channel = null;
        negotiate(msg.offer, iceServers).catch(() =>
          send({ fallback: true }, 0),
        );
      } else if (!hosting && msg.answer && pc) {
        pc.setRemoteDescription({ type: "answer", sdp: msg.answer }).catch(() =>
          choose(false),
        );
      } else if (!hosting && msg.fallback) choose(false);
      else if (
        hosting &&
        msg.select &&
        !active &&
        msg.challenge === challenge &&
        typeof msg.ticket === "string" &&
        msg.ticket.length === 36
      ) {
        if (msg.version !== version) return close();
        activate(Boolean(path));
        replay(msg, send);
      } else if (active && msg.challenge === challenge && path && hosting && msg.probe) {
        send({ challenge, pong: msg.probe });
      } else if (!hosting && path && msg.pong === probing) {
        probing = 0;
        quality?.(Math.round(performance.now() - lastProbe));
      } else if (active && !direct && !path && msg.challenge === challenge &&
                 ((hosting && msg.upgrade) || (!hosting && upgrading && msg.upgraded))) {
        // A final ordered relay frame in each direction fences the two paths.
        if (channel?.readyState !== "open") return close();
        if (hosting) send({ challenge, upgraded: true }, 0);
        else quality?.(null);
        direct = true;
        upgrading = false;
        for (const value of held.splice(0)) send(value);
        for (const data of early.splice(0)) read(data, 1);
      } else if (!hosting && msg.connected) status(msg.connected, mode);
      else if (active && (!hosting || msg.challenge === challenge))
        await receive(msg, send, deviceCode, lifetime.signal);
    }
    function read(data, path = 0) {
      if (path && active && !direct) {
        if (early.length >= 64 || typeof data !== "string" || data.length > 60000) return close();
        early.push(data);
        return;
      }
      if (
        dead ||
        typeof data !== "string" ||
        data.length > 60000 ||
        ++pending > 256
      )
        return close();
      incoming = incoming
        .then(async () => {
          const [n, iv, body] = data.split(".");
          if (+n !== seen[path] + 1) throw Error();
          const plain = await crypto.subtle.decrypt(
            params(decode(iv), !hosting, path, +n),
            channelKey,
            decode(body),
          );
          seen[path]++;
          let value = JSON.parse(new TextDecoder().decode(plain));
          if (
            active &&
            (mode === "control" || mode === "write") &&
            typeof value.fragment === "string"
          ) {
            parts[path] += value.fragment;
            if (parts[path].length > 524288) throw Error();
            if (!value.last) {
              pending--;
              return;
            }
            value = JSON.parse(parts[path]);
            parts[path] = "";
          }
          if (!dead) await handle(value, path);
          pending--;
        })
        .catch(close);
    }
    peers.set(id, {
      read,
      close,
      get active() {
        return active;
      },
      write: (msg) => {
        if (active) send({ ...msg, challenge });
      },
    });
    if (hosting) {
      crypto.subtle.generateKey(curve, false, ["deriveBits"]).then(async pair => {
        ephemeral = pair;
        // Old viewers inspect the range only on hello. Never send the actual
        // challenge until the paired key has replaced the invitation key.
        send({ hello: "pair", protocol, pair: encode(new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey))) }, 0);
      }).catch(() => close());
    }
  }
  socket.onmessage = ({ data }) => {
    const packet = JSON.parse(data);
    if (packet.ready) {
      clearTimeout(deadline);
      if (hosting) {
        peerClose = packet.peerClose === true;
        status("ready", mode);
      }
      else peer(packet.ready);
    } else if (
      hosting &&
      packet.open &&
      peers.size < 8 &&
      !peers.has(packet.open)
    )
      peer(packet.open);
    else if (packet.close) peers.get(packet.close)?.close(false);
    else peers.get(packet.peer)?.read(packet.data);
  };
  return {
    broadcast(msg) {
      for (const p of peers.values()) p.write(msg);
    },
    get active() {
      return Array.from(peers.values()).some((p) => p.active);
    },
  };
}
export const iceServers = [];
