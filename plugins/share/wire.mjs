import {incoming, outgoing} from "./replay.mjs";
import {rtcChannel} from "./signals.mjs";
import {signals, roomGateway} from "./connect-rooms.mjs";
import {negotiate as negotiatePeer} from "./connect-peer.mjs";
import {frame, parseFrame, pack, unpack, supportsGzip} from "./transport.mjs";
import {trustedTurn} from "./ice-config.mjs";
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
  const stats = {up:0, down:0, relay:0, saved:0, reconnects:0, attempts:0, candidates:0, failures:0};
  let retries = 0, current, incompatible = false;
  let textFallback = false;
  async function dial() {
    current = await openSocket({
      ...options,
      binaryEnabled: options.binaryEnabled !== false && !textFallback,
      binaryFailed() { textFallback = true; },
      stats,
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
      closed(reason) {
        current = null;
        if (reason === "turnQuota") return closed(reason);
        if (incompatible) return (options.incompatible ?? closed)();
        retries++;
        stats.reconnects++;
        if (options.reconnect === false || (!options.keepAlive && retries > 8))
          return closed();
        options.offline?.(retries);
        const delay = Math.min(options.keepAlive ? 30000 : 8000, 500 * 2 ** (retries - 1));
        const resume = () => {
          clearTimeout(timer);
          globalThis.removeEventListener?.("online", resume);
          dial().catch(closed);
        };
        const timer = setTimeout(resume, delay * (0.8 + Math.random() * 0.2));
        if (!hosting) globalThis.addEventListener?.("online", resume, {once:true});
      },
    });
  }
  await dial();
  return {
    stats: () => ({...stats}),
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
  stats,
  binaryEnabled = true,
  binaryFailed,
  hosting = false,
  mode,
  rtc,
  receive,
  status,
  quality,
  probingDirect,
  discovery,
  profileId,
  incompatible,
  presence,
  authorizeDevice,
  deviceKey,
  pairing,
  relayAfter = 12000,
  quotaNotice,
  closed,
  replay,
  resume,
}) {
  const url = new URL(link);
  const match = /^#([a-f0-9-]{36})\.([\w-]{43})$/.exec(url.hash);
  if (
    !match || url.username || url.password || url.search ||
    !["/", "/s/"].includes(url.pathname) ||
    !(
      url.protocol === "https:" ||
      (url.protocol === "http:" &&
        ["localhost", "127.0.0.1"].includes(url.hostname))
    )
  )
    throw Error("Invalid share URL");
  const [, room, secret] = match;
  // The hosted gateway uses WebSocket for bootstrap/signaling, never app data.
  const production = url.origin === "https://i.lninl.com";
  const turnOnlyFallback = production || url.origin === "https://i.test.lninl.com";
  const salt = decode(secret.replaceAll("-", "+").replaceAll("_", "/"));
  const key = await crypto.subtle.importKey(
    "raw",
    salt,
    "AES-GCM",
    false,
    ["encrypt", "decrypt"],
  );
  const socket = new WebSocket(
    roomGateway(url.origin) +
      room +
      (hosting ? "/host" : "/guest"),
  );
  const peers = new Map();
  let bus;
  socket.binaryType = "arraybuffer";
  let binaryRelay = false;
  let peerClose = false, closeReason;
  const deadline = setTimeout(() => socket.close(), 8000);
  socket.onclose = () => {
    bus?.close();
    clearTimeout(deadline);
    for (const p of peers.values()) p.close();
    closed(closeReason);
  };
  function peer(id) {
    let signaling;
    function startRtc() {
      signaling=rtcChannel(bus,id,hosting,channelKey,value=>handle({...value,challenge},0,true),stats);
    }
    function sendRtc(value) {
      const legacy=()=>send({...value,challenge},0);
      if(signaling) signaling.send(value,legacy);
      else legacy();
    }
    let pc,
      channel,
      timer,
      direct = false,
      active = false,
      dead = false,
      pending = 0;
    let version, monitor, probing = 0, lastProbe = 0, fallbackIce;
    let retry, attempt = 0, generation = 0, relayProbe = false, negotiating = false;
    let upgrading = false;
    let usingTurn = false, requestedTurn = false, signalAllowed = false, turnGrant, turnTimer;
    const pathLabel = p2p => p2p ? (usingTurn ? "TURN" : "P2P") : "Relay";
    function fallback() {
      if (!turnOnlyFallback) return choose(false);
      if (dead || active || hosting || requestedTurn) return;
      requestedTurn = true;
      clearTimeout(timer);
      // Invalidate pending direct negotiation before requesting the allocation.
      generation++;
      const old=pc; pc=null; channel=null; old?.close();
      if (signalAllowed) bus?.control({signal:"turn"});
      turnTimer=setTimeout(close,10000);
    }
    function allowSignals() {
      if (signalAllowed) return;
      signalAllowed=true;
      if (!dead && !active && requestedTurn) bus?.control({signal:"turn"});
    }
    function receiveTurn(packet) {
      if (dead || active || !turnOnlyFallback) return;
      if (packet.signal === "turn-denied" && packet.reason === "turnQuota") {
        if (hosting) { quotaNotice?.(); return; }
        if (requestedTurn) { closeReason="turnQuota"; close(); }
        return;
      }
      turnGrant=packet.ice?.iceServers?.map(v=>trustedTurn(v,false,production)).find(Boolean);
      if (hosting || !requestedTurn) return;
      if (!turnGrant) return close();
      clearTimeout(turnTimer);
      negotiate(null,[turnGrant],undefined,true).catch(close);
    }
    let binary = false, gzip = false, trickle = false;
    let confirmed = false;
    let remoteRound, remoteReady, candidates, receivedCandidates, networkTimer, started;
    const early = [], held = [];
    let handshake = setTimeout(close, hosting ? 120000 : (turnOnlyFallback ? 45000 : 25000));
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
      signaling?.close();
      if (!hosting && binary && active && !direct && !confirmed) binaryFailed();
      lifetime.abort();
      clearTimeout(handshake);
      clearTimeout(turnTimer);
      clearTimeout(timer);
      clearTimeout(retry);
      clearTimeout(networkTimer);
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
      const image = typeof value.png === "string" || typeof value.chunk?.data === "string";
      const bulk = hosting && (typeof value.output === "string" || value.history)
        && !value.control && !value.question && !value.gate;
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
              path, bulk && (!value.challenge || i + 8500 < raw.length - 64), image,
            );
          return;
        }
      }
      sendFrame(value, path, bulk, image);
    }
    function sendFrame(value, path, compress, image) {
      if (dead || ++queued > 256) return close();
      const frameKey = channelKey;
      const useBinary = active && !path && binary;
      outgoing = outgoing
        .then(async () => {
          if (dead) return;
          const n = ++sent[path],
            iv = crypto.getRandomValues(new Uint8Array(12));
          const raw = utf.encode(JSON.stringify(value));
          const plain = useBinary ? await pack(raw, gzip && compress, value.challenge, image) : raw;
          const body = await crypto.subtle.encrypt(
            params(iv, hosting, path, n),
            frameKey,
            plain,
          );
          const data = useBinary ? frame(id,n,iv,body) :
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
          ) {
            const payload = useBinary ? data : JSON.stringify({ peer: id, data });
            stats.relay += payload.length;
            stats.up += payload.length;
            socket.send(payload);
          } else return close();
          if (path) stats.up += data.length;
          stats.saved += raw.length - plain.length;
          queued--;
        })
        .catch(close);
    }
    function scheduleRetry() {
      clearTimeout(retry);
      if (direct || dead || hosting) return;
      const seconds = [5, 15, 30, 60, 120, 240][attempt++] ?? 300;
      retry = setTimeout(retryDirect, seconds * 1000);
    }
    function retryDirect() {
      if (dead || direct || upgrading || !active) return;
      // Do not tear down an ICE gather still waiting for its answer.
      if (negotiating || (attempt === 1 && pc &&
          (!pc.remoteDescription || pc.iceConnectionState === "checking")))
        return scheduleRetry();
      channel = null;
      pc?.close();
      pc = null;
      negotiate(null, fallbackIce).catch(() => {});
      scheduleRetry();
    }
    function checkPath() {
      if (dead || !active) return;
      const now = performance.now();
      if (globalThis.document?.hidden && !probing && !upgrading && now - lastProbe < 45000) return;
      if (upgrading) {
        if (now - lastProbe > 20000) close();
      } else if (direct || relayProbe) {
        if (probing && now - lastProbe > 35000) return close();
        if (!probing) {
          lastProbe = now;
          probing = now + 1;
          send({ challenge, probe: probing });
        }
      }
    }
    function activate(p2p) {
      clearTimeout(handshake);
      clearTimeout(turnTimer);
      clearTimeout(timer);
      direct = p2p;
      if (p2p) stats.setup = Math.round(performance.now() - started);
      active = true;
      if (hosting) presence?.(1);
      if (!hosting) {
        scheduleRetry();
        function changed() {
          clearTimeout(networkTimer);
          networkTimer = setTimeout(() => {
            if (dead) return;
            attempt = 0;
            checkPath();
            if (!direct) retryDirect();
            else if (probing) {
              const outstanding = probing;
              networkTimer = setTimeout(() => {
                if (!dead && probing === outstanding) close();
              }, 6000);
            }
          }, 600);
        }
        globalThis.addEventListener?.("online", changed, {signal:lifetime.signal});
        globalThis.navigator?.connection?.addEventListener?.("change", changed, {signal:lifetime.signal});
        globalThis.document?.addEventListener("visibilitychange", () => {
          if (!document.hidden) checkPath();
        }, {signal:lifetime.signal});
        monitor = setInterval(checkPath, 15000);
      }
      if (hosting) send({ connected: pathLabel(p2p), mode, profileId });
    }
    function choose(p2p) {
      if (dead || hosting || active || (!p2p && turnOnlyFallback)) return;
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
    async function negotiate(offer, ice, offerRound, relayOnly=false) {
      usingTurn = relayOnly;
      const round = ++generation;
      started = performance.now();
      remoteRound = hosting ? offerRound : round;
      remoteReady = false;
      candidates = [];
      receivedCandidates = 0;
      stats.attempts++;
      stats.stun = ice?.length ?? 0;
      if (!hosting) {
        negotiating = true;
        probingDirect?.(true);
      }
      try {
        // Some RTC implementations only try the first STUN server.
        const index = ice?.length ? (remoteRound - 1) % ice.length : 0;
        const connection = await rtc(index ? [...ice.slice(index), ...ice.slice(0,index)] : ice, trickle, relayOnly);
        if (dead || round !== generation) return connection.close();
        pc = connection;
        stats.iceState = "new";
        stats.reflexive = false;
        connection.onicecandidateerror = () => {
          if (!dead && round === generation) stats.failures++;
        };
        connection.oniceconnectionstatechange = () => {
          if (dead || round !== generation) return;
          stats.iceState = connection.iceConnectionState;
          if (stats.iceState !== "failed") return;
          stats.failures++;
          if (!hosting) { if (direct || usingTurn) close(); else fallback(); }
        };
        await describe(connection, offer, round, offerRound);
      } catch (error) {
        stats.failures++;
        throw error;
      } finally {
        if (!hosting && round === generation && !dead) {
          negotiating = false;
          probingDirect?.(false);
        }
      }
    }
    function add(candidate) {
      if (!remoteReady) return candidates.push(candidate);
      Promise.resolve(pc.addIceCandidate(candidate)).catch(() => stats.failures++);
    }
    async function remote(connection, description, round) {
      await negotiatePeer(connection,"remote",{remote:description,current:()=>!dead && round===generation});
      if (dead || round !== generation) return;
      remoteReady = true;
      for (const candidate of candidates.splice(0)) add(candidate);
    }
    async function describe(pc, offer, round, offerRound) {
      if (hosting) {
        const accept = dc => {
          if (!dead && round === generation) bind(dc);
          else dc.close();
        };
        if (pc.onDataChannel?.subscribe) pc.onDataChannel.subscribe(accept);
        else pc.ondatachannel = (e) => accept(e.channel);
        await remote(pc, { type: "offer", sdp: offer }, round);
      } else bind(pc.createDataChannel("share"));
      if (dead || round !== generation) return;
      let sdp;
      const gathered = [];
      function emit(candidate) {
        if (dead || round !== generation || direct || !candidate?.candidate) return;
        if (candidate.candidate.includes(" typ srflx ")) stats.reflexive = true;
        if (sdp === undefined) {
          if (gathered.length < 64) gathered.push(candidate);
        } else if (!sdp.includes(candidate.candidate)) {
          stats.candidates++;
          sendRtc({round:remoteRound, candidate:candidate.toJSON?.() ?? candidate});
        }
      }
      if (trickle) pc.onicecandidate = event => emit(event.candidate);
      await negotiatePeer(pc, hosting ? "answer" : "offer", {current:()=>!dead && round===generation});
      if (!trickle && pc.iceGatheringState !== "complete" && pc.addEventListener)
        await new Promise((resolve) => {
          const timeout = setTimeout(resolve, 3500);
          pc.addEventListener("icegatheringstatechange", () => {
            if (pc.iceGatheringState === "complete") {
              clearTimeout(timeout);
              resolve();
            }
          });
        });
      if (dead || round !== generation) return;
      sdp = pc.localDescription.sdp;
      if (sdp.includes(" typ srflx ")) stats.reflexive = true;
      sendRtc({[hosting ? "answer" : "offer"]:sdp,round:hosting ? offerRound : round,...(usingTurn?{turn:true}:{})});
      gathered.forEach(emit);
    }
    async function handle(msg, path, signalOnly=false) {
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
        if(bus && msg.mqtt===true) {
          startRtc();
        }
        discovery?.refresh();
        binary = binaryEnabled && binaryRelay && msg.binary === true;
        gzip = binary && supportsGzip && msg.gzip === true;
        trickle = msg.trickle === true;
        send({ hello: challenge, protocol, mode, ice: discovery?.servers ?? iceServers, relayProbe:true, binary,gzip,trickle, mqtt:!!signaling }, 0);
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
        send({ device: encode(raw), protocol, version, binary:binaryEnabled, gzip:supportsGzip, trickle:true, mqtt:!!bus }, 0);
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
        if(bus && msg.mqtt===true) {
          startRtc();
          send({challenge,signalProof:true},0);
        }
        stats.binary = binary = binaryEnabled && msg.binary === true;
        stats.gzip = gzip = binary && supportsGzip && msg.gzip === true;
        stats.trickle = trickle = msg.trickle === true;
        mode = msg.mode;
        relayProbe = msg.relayProbe === true;
        // A late data channel can still upgrade the active relay in place.
        // Legacy WebSocket viewers could select their fallback immediately,
        // then upgrade. TURN replaces that path; give direct ICE time first.
        timer = setTimeout(fallback, turnOnlyFallback ? Math.max(8000, relayAfter) : relayAfter);
        fallbackIce = msg.ice;
        negotiate(null, msg.ice).catch(fallback);
      } else if (hosting && signaling && msg.signalProof===true && msg.challenge===challenge) {
        // Only the paired device could have decrypted the fresh hello.
        bus.control({signal:'allow',peer:id});
      } else if (msg.candidate) {
        if (!trickle || direct || path || msg.challenge !== challenge || msg.round !== remoteRound ||
            !Number.isSafeInteger(remoteRound) || ++receivedCandidates > 64 ||
            typeof msg.candidate.candidate !== "string" || msg.candidate.candidate.length > 2048) return;
        add(msg.candidate);
      } else if (hosting && msg.challenge === challenge && msg.offer && (!pc || (active && !direct) || (turnOnlyFallback && msg.turn===true && !active && !usingTurn))) {
        pc?.close();
        channel = null;
        const relayOnly = turnOnlyFallback && msg.turn === true;
        if (relayOnly && !turnGrant) {
          // The grant is on the bootstrap socket; the offer may arrive via MQTT first.
          for (let n=0; n<40 && !turnGrant && !dead; n++) await new Promise(resolve=>setTimeout(resolve,25));
          if (dead || !turnGrant || active || usingTurn) return;
        }
        negotiate(msg.offer, relayOnly ? [turnGrant] : (discovery?.servers ?? iceServers), Number.isSafeInteger(msg.round) ? msg.round : undefined, relayOnly).catch(() =>
          send({ fallback: true }, 0),
        );
      } else if (!hosting && msg.answer && pc && (msg.round == null || msg.round === generation)) {
        remote(pc, { type: "answer", sdp: msg.answer }, generation).catch(() =>
          usingTurn ? close() : fallback(),
        );
      } else if (!hosting && msg.fallback) { if (usingTurn) close(); else fallback(); }
      else if (
        hosting &&
        msg.select &&
        !active &&
        msg.challenge === challenge &&
        typeof msg.ticket === "string" &&
        msg.ticket.length === 36
      ) {
        if (msg.version !== version || (turnOnlyFallback && !path)) return close();
        activate(Boolean(path));
        replay(msg, send);
      } else if (active && msg.challenge === challenge && hosting && Number.isFinite(msg.probe)) {
        // Never block a heartbeat or a queued command on a UDP timeout.
        if (!path) discovery?.refresh();
        send({ challenge, pong: msg.probe, ice: path ? undefined : discovery?.servers },path);
      } else if (!hosting && probing && msg.pong === probing && Boolean(path) === direct) {
        probing = 0;
        quality?.(Math.round(performance.now() - lastProbe), pathLabel(direct));
        if (!direct && !upgrading && msg.challenge === challenge && Array.isArray(msg.ice)
            && JSON.stringify(msg.ice) !== JSON.stringify(fallbackIce)) {
          fallbackIce = msg.ice;
          attempt = 0;
          retryDirect();
        }
      } else if (active && !direct && !path && msg.challenge === challenge &&
                 ((hosting && msg.upgrade) || (!hosting && upgrading && msg.upgraded))) {
        // A final ordered relay frame in each direction fences the two paths.
        if (channel?.readyState !== "open") return close();
        if (hosting) send({ challenge, upgraded: true }, 0);
        else quality?.(null);
        direct = true;
        stats.setup = Math.round(performance.now() - started);
        clearTimeout(retry);
        probing = 0;
        upgrading = false;
        for (const value of held.splice(0)) send(value);
        for (const data of early.splice(0)) read(data, 1);
      } else if (!hosting && msg.connected) {
        confirmed = true;
        status(msg.connected, mode, msg.profileId);
      }
      else if (!signalOnly && active && (!turnOnlyFallback || path) && (!hosting || msg.challenge === challenge))
        await receive(msg, send, deviceCode, lifetime.signal);
    }
    function read(data, path = 0) {
      if (path && typeof data === "string" && (direct || !active)) stats.down += data.length;
      if (path && active && !direct) {
        if (early.length >= 64 || typeof data !== "string" || data.length > 60000) return close();
        early.push(data);
        return;
      }
      if (
        dead ||
        (typeof data !== "string" && !(data?.body instanceof Uint8Array)) ||
        data.length > 60000 ||
        ++pending > 256
      )
        return close();
      incoming = incoming
        .then(async () => {
          const packed = typeof data !== "string";
          if (packed && (path || !binary || !active)) throw Error();
          const [n, iv, body] = packed ? [data.seq,data.iv,data.body] : data.split(".");
          if (+n !== seen[path] + 1) throw Error();
          const plain = await crypto.subtle.decrypt(
            params(packed ? iv : decode(iv), !hosting, path, +n),
            channelKey,
            packed ? body : decode(body),
          );
          seen[path]++;
          const bytes = packed ? await unpack(new Uint8Array(plain),gzip && !hosting) : plain;
          stats.saved += bytes.byteLength - plain.byteLength;
          let value = JSON.parse(new TextDecoder().decode(bytes));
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
      receiveTurn, allowSignals,

      read,
      rtc:packet=>signaling?.read(packet),
      ack:n=>signaling?.ack(n),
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
    stats.relay += data.byteLength ?? data.length;
    stats.down += data.byteLength ?? data.length;
    let packet;
    try {
      if (data instanceof ArrayBuffer) {
        const parsed = parseFrame(data);
        return peers.get(parsed.peer)?.read(parsed);
      }
      packet = JSON.parse(data);
    } catch { return socket.close(); }
    if (packet.signal === "turn-grant" || packet.signal === "turn-denied")
      return peers.get(packet.peer)?.receiveTurn(packet);
    if (packet.signal === "allowed" && !hosting)
      for (const p of peers.values()) p.allowSignals();
    if(packet.signal) return bus?.packet(packet);
    if (packet.ready) {
      if(packet.mqtt===true && !bus) {
        bus=signals(socket,url.origin,stats,peers);
        if(hosting) {
          bus.request();
        }
      }
      clearTimeout(deadline);
      if (hosting) {
        peerClose = packet.peerClose === true;
        binaryRelay = packet.binary === true;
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
