import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { deviceRoster, monitorInvite, quickInvite, readPrivate } from "./devices.mjs";
import { homedir } from "node:os";
import { createHash } from "node:crypto";
import { basename, dirname, join as pathJoin } from "node:path";
import { createConnection } from "node:net";
import { createInterface } from "node:readline/promises";
import { connect, iceServers } from "./wire.mjs";
import { savedDelta, savedSuffix } from "./replay.mjs";
import { maskEvent, maskText } from "./privacy.mjs";
import { contextLabel, goalLabel, inspection, words, displayName } from "./labels.mjs";
import { auditLog, audited } from "./audit.mjs";
import { stunDiscovery } from "./stun.mjs";

const [, , action, dir, mode] = process.argv;
let startupPhase = "host";
function startupFailure() {
  if (startupPhase && process.env.I_SHARE_PIPE === "1")
    console.log("startup-error:" + startupPhase);
}
function discoveryOrigin() {
  let origin = process.env.I_SHARE_URL;
  if (!origin) {
    const config =
      process.env.I_CONFIG_DIR || pathJoin(homedir(), ".i", "config");
    try {
      origin = readFileSync(pathJoin(config, "share-origin"), "utf8").trim();
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
      origin = "http://127.0.0.1:7466";
    }
  }
  const url = new URL(origin);
  if (
    url.username ||
    url.password ||
    !["/", "/s", "/s/"].includes(url.pathname) ||
    url.search ||
    url.hash
  )
    throw Error("Expected a Share origin or /s/ URL without credentials, query or fragment");
  return url.origin + "/s";
}
if (process.env.I_SHARE_STUN && process.env.I_SHARE_STUN !== "off") {
  const entries = [...new Set(process.env.I_SHARE_STUN.split(",").map(s => s.trim()))];
  if (entries.length > 4) throw Error("Expected at most four STUN servers");
  for (const urls of entries) {
    const port = /^stun:[\w.-]+:(\d{1,5})$/.exec(urls)?.[1];
    if (!port || +port < 1 || +port > 65535) throw Error("Expected stun:host:port");
    iceServers.push({ urls });
  }
}
async function rtc(servers, trickle, relayOnly=false) {
  const { RTCPeerConnection } = await import("werift");
  return new RTCPeerConnection({
    iceServers: servers,
    iceTransportPolicy: relayOnly ? "relay" : "all",
    iceGatheringCompletion: trickle ? "standard" : "blocking",
    iceUseDefaultStunServer: false,
    iceUseIpv6: true,
  });
}
function local({ nonce, socket }, request) {
  return new Promise((resolve, reject) => {
    const client = createConnection(socket);
    const body = Buffer.from(JSON.stringify({ nonce, restrict_to: mode, request }));
    const length = Buffer.alloc(4);
    length.writeUInt32BE(body.length);
    client.setTimeout(
      request.method === "wait"
        ? 20000
        : request.method === "models" || request.method === "history" || request.method === "image"
          ? 30000
          : 4000,
      () => client.destroy(Error("IPC timeout")),
    );
    client.on("error", reject);
    client.write(Buffer.concat([length, body]));
    let buf = Buffer.alloc(0);
    client.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      if (buf.length > 1048580) return client.destroy(Error("IPC oversized"));
      if (buf.length >= 4 && buf.length === 4 + buf.readUInt32BE()) {
        client.destroy();
        try {
          resolve(JSON.parse(buf.subarray(4)));
        } catch (e) {
          reject(e);
        }
      }
    });
    client.on("close", () => reject(Error("IPC disconnected")));
  });
}
function closed(reason) {
  startupFailure();
  console.error(reason === "turnQuota" ? words.turnQuota[1] : "Share disconnected.");
  process.exit(1);
}
function receiptNotice({ sequence, delivery }) {
  if (delivery === "queued") return "Queued #" + sequence;
  const state = delivery.completed
    ? (delivery.completed.status === 0 ? "finished" : "stopped")
    : delivery.applied || delivery === "claimed" ? "running" : "interrupted";
  return "#" + sequence + " " + state;
}

// Keep the socket contract at this boundary. Browser and CLI guests consume
// the same messages. Never pass an unfiltered local event to a peer.
const workspaceAccess = mode === "control" || mode === "write";
function projectEvent(p, decoder, send) {
  if (p.kind === "meter" && mode === "control") return send({ meter: p.meter });
  if (p.kind === "approval_changed" && mode === "control")
    return send({ refreshControl: true });
  if (p.kind === "question") return send({ question: p.question });
  if (p.kind === "output") {
    const output = maskText(decoder.decode(Buffer.from(p.stdout, "base64"), { stream: true }));
    for (let i = 0; i < output.length;) {
      let end = Math.min(i + 4096, output.length);
      if (end < output.length && /[\uD800-\uDBFF]/.test(output[end - 1])) end--;
      send({ output: output.slice(i, end) });
      i = end;
    }
  } else if (p.kind === "started" || p.kind === "user") {
    send({
      user: Array.from(p.text ?? p.user).slice(0, 4096).join(""),
      ...(workspaceAccess && p.start ? { turn: p.start } : {}),
    });
  } else if (p.kind === "output_end") send({ output: decoder.decode() + "\n" });
  else if (p.kind === "finished") send({
    ...(workspaceAccess ? { turn: null } : {}),
    finished: p.finished,
    notice: p.finished === 0 ? "Finished" : "Task stopped",
  });
  else if (p.kind === "receipt") send({ receipt: p.receipt, notice: receiptNotice(p.receipt) });
  else if (p.kind === "notice") send({ notice: p.notice });
  else if (p.kind === "tool" && p.tool?.type === "lifecycle" && mode === "control")
    send({ lifecycle: p.tool.phase });
  else if (p.kind === "tool" && ["tool", "tool_result"].includes(p.tool?.type) && workspaceAccess)
    send({ tool: p.tool });
  else if (p.kind === "tool" && p.tool?.type === "tool")
    send({ notice: "Tool: " + String(p.tool.name ?? "running").slice(0, 100) });
}
const curve = { name: "ECDH", namedCurve: "P-256" };
async function deviceKey(room) {
  const config = process.env.I_CONFIG_DIR || pathJoin(homedir(), ".i", "config");
  const folder = pathJoin(config, "share-keys");
  mkdirSync(folder, { recursive: true, mode: 0o700 });
  const file = pathJoin(folder, room);
  const pair = await crypto.subtle.generateKey(curve, true, ["deriveBits"]);
  const jwk = await crypto.subtle.exportKey("jwk", pair.privateKey);
  try {
    writeFileSync(file, JSON.stringify(jwk), { flag: "wx", mode: 0o600 });
    return pair;
  } catch (e) {
    if (e.code !== "EEXIST") throw e;
  }
  const saved = JSON.parse(readPrivate(file, 2048));
  const { kty, crv, x, y } = saved;
  return {
    privateKey: await crypto.subtle.importKey("jwk", saved, curve, false, ["deriveBits"]),
    publicKey: await crypto.subtle.importKey("jwk", { kty, crv, x, y }, curve, true, []),
  };
}
function approvals(link, persistent, audit) {
  const room = new URL(link).hash.slice(1, 37);
  const file = pathJoin(dir, "trusted-" + mode + "-" + room);
  const trusted = deviceRoster(persistent ? file : null);
  // Only /share device NAME uses a temporary bridge on the console pipe.
  const singleDevice = !persistent && process.env.I_SHARE_PIPE === "1";
  let bound = false;
  const pending = new Map(), connections = new Map();
  function report(list = false) {
    if (process.env.I_SHARE_PIPE === "1" && process.env.I_SHARE_PRESENCE === "1")
      console.log("trusted:" + trusted.codes().join(","));
    else if (list) console.error("Trusted devices: " + (trusted.codes().join(", ") || "none"));
    else console.error("Trusted devices: " + trusted.size);
  }
  const lines = createInterface({ input: process.stdin });
  lines.on("line", line => {
    if (line === "/share devices") return report(true);
    const revoke = /^\/share untrust ([a-f0-9]{20})$/.exec(line.trim());
    if (revoke) {
      const code = revoke[1];
      pending.get(code)?.finish(false);
      for (const [disconnect, device] of connections) if (device.startsWith(code)) disconnect();
      try {
        if (!trusted.revoke(code)) return;
      } catch {
        console.error("Revocation not confirmed. Revoke the invitation before restarting Share.");
        process.exit(74);
      }
      report();
      try { audit(code, "untrust", "revoked"); }
      catch { console.error("Device revoked but audit log unavailable."); }
      return;
    }
    const grant = /^\/share trust ([a-f0-9]{20})$/.exec(line.trim());
    if (!grant) return;
    const item = pending.get(grant[1]);
    if (!item || bound || trusted.size >= 32) return;
    let added = false;
    try {
      const event = audit(grant[1], "trust", "requested");
      trusted.grant(item.id);
      added = true;
      audit(grant[1], "trust", "accepted", event);
    } catch {
      item.finish(false);
      try { if (added) trusted.revoke(grant[1]); }
      catch {
        console.error("Trust rollback failed. Revoke the invitation before restarting Share.");
        process.exit(74);
      }
      console.error("Device not paired. Check trust and audit storage.");
      return;
    }
    if (singleDevice) {
      // Keep the link sealed even after untrust: replacement needs a new URL.
      bound = true;
      for (const other of pending.values()) if (other !== item) other.finish(false);
    }
    report();
    item.finish(true);
  });
  return (id, signal, disconnect) => {
    if (signal.aborted) return false;
    connections.set(disconnect, id);
    signal.addEventListener("abort", () => connections.delete(disconnect), { once: true });
    if (trusted.has(id)) return true;
    if (bound) return false;
    const code = id.slice(0, 20);
    if (pending.has(code) || pending.size >= 8 || trusted.size >= 32) return false;
    return new Promise(resolve => {
      function finish(accepted) {
        signal.removeEventListener("abort", cancel);
        clearTimeout(timer);
        pending.delete(code);
        resolve(accepted);
      }
      const cancel = () => finish(false);
      const timer = setTimeout(cancel, 90000);
      signal.addEventListener("abort", cancel, { once: true });
      pending.set(code, { id, finish });
    });
  };
}
async function serve() {
  const quick = action === "serve-quick";
  const direct = process.argv[5] === "--link";
  if (direct && (process.env.I_SHARE_PIPE !== "1" || !["control","view"].includes(mode)))
    throw Error("Session links require the owning console");
  if (quick && (mode !== "write" || process.argv[5])) throw Error("Quick links are write only");
  const startup = setTimeout(closed, 15000);
  const endpoint = JSON.parse(readFileSync(dir + "/endpoint.json"));
  if (endpoint.version !== 3) throw Error("Unsupported Share host protocol");
  const ask = (request) => local(endpoint, request);
  const info = await ask({ method: "host_info" });
  if (
    info.type !== "host_info" ||
    info.stopping ||
    !(
      mode === "view" ||
      (["write", "control"].includes(mode) && (info.background || process.env.I_SHARE_PIPE === "1"))
    )
  )
    throw Error("Unavailable host or mode");
  let { cursor, question } = await ask({ method: "status" });
  startupPhase = "origin";
  const origin = discoveryOrigin();
  startupPhase = "invite";
  const site = new URL(origin).origin;
  const discovery = process.env.I_SHARE_STUN ? null
    : site === "https://i.test.lninl.com" ? stunDiscovery()
    : site === "https://i.lninl.com" ? stunDiscovery(undefined, undefined, {host:"ice.lninl.com",port:3478})
    : null;
  discovery?.refresh();
  let link =
    origin +
    "/#" +
    crypto.randomUUID() +
    "." +
    Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString(
      "base64url",
    );
  const persistent = quick || process.argv[5] === "--persistent";
  let invitation, expires;
  if (direct) {
    const lifetime = 7 * 86400000;
    expires = Date.now() + lifetime;
    setTimeout(() => process.exit(0), lifetime);
  }
  if (persistent) {
    const file = pathJoin(dir, quick ? "invite-quick" : "invite-" + mode);
    let contents;
    if (quick) {
      ({link, contents, expires} = quickInvite(file, link));
      setTimeout(() => process.exit(0), Math.max(0,expires-Date.now()));
    } else {
      try {
        writeFileSync(file, link, { flag: "wx", mode: 0o600 });
      } catch (e) {
        if (e.code !== "EEXIST") throw e;
      }
      contents = link = readPrivate(file);
    }
    if (
      !link.startsWith(origin + "/#") ||
      !/^#[a-f0-9-]{36}\.[\w-]{43}$/.test(link.slice(origin.length + 1))
    )
      throw Error("Unexpected invitation");
    invitation = monitorInvite(file, contents, () => process.exit(0));
  }
  let catalog,
    catalogTime = 0;
  let announced = false;
  const offered = new WeakMap();
  const lastControl = new WeakMap();
  const profiles = new WeakMap(), recent = new Map();
  const announcedQueue = new Set();
  const workspace = basename(dirname(dir));
  // Keep the workspace path and the invitation secret off the profile wire.
  const profileId = createHash("sha256").update("share-profile:" +
    (/^[a-f0-9-]{36}$/.test(workspace) ? workspace : new URL(link).hash.slice(1,37))
  ).digest("hex").slice(0,32);
  const terminalTickets = new WeakMap();
  const goalTickets = new WeakMap();
  const audit = auditLog(dir, mode);
  let reading = 0;
  function readPage(request) {
    if (reading >= 16) return Promise.reject(Error("Too many pending reads"));
    reading++;
    return local(endpoint, request).finally(() => reading--);
  }
  const authorize = quick || direct ? (id, signal) => {
    if (signal.aborted || Date.now() >= expires) return false;
    audit(id.slice(0,20), direct ? "link_join" : "quick_join", "accepted");
    return true;
  } : approvals(link, persistent, audit);
  startupPhase = "gateway";
  const session = await connect({
    link,
    hosting: true,
    profileId,
    discovery,
    authorizeDevice(...args) {
      if (invitation && !invitation.check()) return false;
      return authorize(...args);
    },
    keepAlive: persistent || direct,
    quotaNotice() { console.error(words.turnQuota[1]); },
    presence(delta) {
      invitation?.presence(delta);
      if (process.env.I_SHARE_PIPE === "1" && process.env.I_SHARE_PRESENCE === "1")
        console.log(delta === 1 ? "+" : "-");
    },
    snapshot: () => question ? { question: maskEvent(question) } : null,
    mode,
    rtc,
    closed,
    status() {
      clearTimeout(startup);
      if (!announced) {
        startupPhase = null;
        console.log(link);
        if (!quick && process.env.I_SHARE_PIPE !== "1")
          console.error("Verify the fingerprint on the guest, then enter /share trust CODE here.");
      }
      announced = true;
    },
    async receive(msg, send, device, signal) {
      if ((expires && Date.now() >= expires) || (quick && !invitation.check())) return process.exit(0);
      if ("profileName" in msg) {
        const name = maskText(displayName(msg.profileName));
        if (!name || signal.aborted || profiles.get(send) === name) return;
        const previous = recent.get(device);
        const now = Date.now();
        profiles.set(send, name);
        if (previous && now - previous.at < (name === previous.name ? 60000 : 1000)) return;
        if (recent.size >= 64) recent.delete(recent.keys().next().value);
        recent.set(device,{name,at:now});
        const event = previous && previous.name !== name ? "rename" : "join";
        if (process.env.I_SHARE_PIPE === "1") console.log(event + ":" + name);
        else console.error("[Share] " + name + (event === "join" ? " joined" : " renamed"));
        return;
      }
      const change = (request, action = request.method) => audited(audit, device,
        action,
        () => ask(request), signal);
      if (msg.contextStatus === true) {
        const result = mode === "control" ? await readPage({method:"context_status"}).catch(()=>null) : null;
        return send({contextStatus:result?.type === "context_status" ? result.stats : false});
      }
      if (msg.goalStatus === true) {
        const result = mode === "control" ? await readPage({method:"goal_status"}).catch(()=>null) : null;
        const goal = result?.type === "goal_status" ? result.goal : false;
        goalTickets.delete(send);
        if (goal?.ticket) goalTickets.set(send,goal.ticket);
        return send({goalStatus:goal});
      }
      if ("goalAction" in msg) {
        const ticket=goalTickets.get(send), action=msg.goalAction;
        goalTickets.delete(send);
        const edit=action?.edit;
        if (mode!=="control" || !ticket || ticket!==msg.ticket ||
            !(action==="pause" || action==="resume" || (typeof edit==="string" && Buffer.byteLength(edit)<=1024)))
          return send({goalResult:"goalRejected"});
        const result = await change({method:"goal_action",ticket,action:typeof edit==="string"?{edit}:action},
          action==="pause"?"goal_pause":action==="resume"?"goal_resume":"goal_edit").catch(()=>null);
        return send({goalResult:!result?"goalUnknown":result.type!=="accepted"?"goalRejected":
          action==="pause"?"goalPausing":"goalPending"});
      }
      if (Number.isSafeInteger(msg.terminalId)) {
        const reply = terminal => send({terminalId:msg.terminalId,terminal});
        if (mode !== "control") return reply(null);
        if (msg.terminal === "tail") {
          const result = await readPage({method:"terminal_tail"});
          terminalTickets.delete(send);
          if (result.type !== "terminal") return reply(null);
          if (result.ticket) terminalTickets.set(send, result.ticket);
          const text = maskText(result.text);
          const revision = createHash("sha256").update(text).digest("hex");
          const body = msg.job === result.job && msg.revision === revision ? {unchanged:true} : {text};
          return reply({job:result.job,...body,revision,ticket:result.ticket});
        }
        const ticket = terminalTickets.get(send);
        terminalTickets.delete(send);
        if (msg.terminal !== "input" || !ticket || ticket !== msg.ticket ||
            typeof msg.line !== "string" || Buffer.byteLength(msg.line)>4096) return reply(null);
        const result = await change({method:"terminal_input",ticket,line:msg.line});
        return reply({accepted:result.type === "accepted"});
      }
      if (typeof msg.lookup === "string" && mode !== "view" &&
          /^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/.test(msg.lookup)) {
        const result = await ask({ method: "lookup", id: msg.lookup });
        const receipt = result.receipt;
        if (!receipt) return send({ missing: msg.lookup });
        return send({ submissionId: msg.lookup, accepted: true, receipt,
          notice: receiptNotice(receipt) });
      }
      if (msg.models === true && mode !== "view") {
        if (!catalog || Date.now() - catalogTime > 60000) {
          catalogTime = Date.now();
          catalog = ask({ method: "models" }).catch(() => null);
        }
        // Do not block approval heartbeats while the provider fetches its catalog.
        catalog.then((data) =>
          send({ catalog: data?.type === "models" ? data : null }),
        );
        return;
      }
      if (workspaceAccess) {
        if (msg.control === true) {
          const state = await ask({ method: "control" });
          offered.delete(send);
          // A remote operator must never approve an action they cannot see in full.
          if (state.gate && maskText(state.gate.description) !== state.gate.description) {
            state.gate = null;
            state.localOnly = true;
            send({ notice: "Sensitive command: review on host only" });
          }
          if (state.gate) {
            state.gate.taskEligible = state.gate.description.startsWith("TOOL ") &&
              Number.isSafeInteger(state.turn) && state.turn > 0;
            offered.set(send, { id: state.gate.id, turn: state.gate.taskEligible ? state.turn : null });
          }
          const value = state.type === "control" ? state : null;
          if (msg.delta && value && !state.gate && !state.localOnly) {
            const json = JSON.stringify(value);
            const last = lastControl.get(send);
            if (last?.json === json && last.id === msg.delta) return send({unchanged:last.id});
            const id = crypto.randomUUID();
            lastControl.set(send,{json,id});
            return send({control:value, revision:id});
          }
          lastControl.delete(send);
          return send({control:value});
        }
        if (Number.isSafeInteger(msg.imageId) && typeof msg.hash === "string" &&
            /^[a-f0-9]{64}$/.test(msg.hash) && Number.isSafeInteger(msg.offset) && msg.offset >= 0) {
          const imageId = msg.imageId;
          readPage({ method: "image", hash: msg.hash, original: msg.original === true, offset: msg.offset })
            .then(r => send({ imageId, chunk: r.type === "image" ? r : null }))
            .catch(() => send({ imageId, chunk: null }));
          return;
        }
        if (Number.isSafeInteger(msg.historyId) && (msg.before === null ||
            (typeof msg.before === "string" && /^[a-f0-9-]{36}$/.test(msg.before)))) {
          // Checkpoint I/O must not delay approval heartbeats from this peer.
          const historyId = msg.historyId;
          readPage({ method: "history", before: msg.before })
            .then((data) => send({ historyId, history: data.type === "history" ? savedDelta(maskEvent(data), msg.after) : null,
              expired: data.type === "history_expired" }))
            .catch(() => send({ historyId, history: null }));
          return;
        }
        if (Number.isSafeInteger(msg.stopTurn) && msg.stopTurn > 0) {
          const r = await change({ method: "interrupt", turn: msg.stopTurn });
          return send({
            notice: r.type === "accepted" ? "已请求停止当前任务" : "任务已结束",
          });
        }
        if (
          mode === "control" && typeof msg.gate === "string" &&
          /^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/.test(msg.gate) &&
          typeof msg.allow === "boolean"
        ) {
          const offer = offered.get(send);
          const scoped = "allowTurn" in msg;
          if (offer?.id !== msg.gate || (scoped && (!msg.allow || !offer.turn || msg.allowTurn !== offer.turn)))
            return send({ decisionId: msg.gate, grantedTurn: null, notice: "Approval unavailable" });
          offered.delete(send);
          const r = await change({
            method: "decide",
            id: msg.gate,
            allow: msg.allow,
          }, scoped ? "approve_task_tool" : msg.allow ? "approve" : "deny");
          return send({
            decisionId: msg.gate,
            grantedTurn: scoped && r.type === "accepted" ? offer.turn : null,
            notice: r.type === "accepted" ? "审批已提交" : "审批已失效",
          });
        }
      }
      const submissionId = msg.submissionId;
      if (!("questionId" in msg) && (typeof submissionId !== "string" ||
          !/^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/.test(submissionId)))
        return send({ notice: "Text submission denied" });
      if (
        !["write", "control"].includes(mode) ||
        ("model" in msg &&
          (typeof msg.model !== "string" ||
            !catalog ||
            !(await catalog)?.models?.includes(msg.model))) ||
        ("png" in msg &&
          (!workspaceAccess ||
            typeof msg.png !== "string" ||
            msg.png.length > 360000)) ||
        typeof msg.text !== "string" ||
        Buffer.byteLength(msg.text) > 8192
      )
        return send({ notice: "Text submission denied", submissionId, accepted: false });
      if ("questionId" in msg) {
        if (!question || msg.questionId !== question.id)
          return send({ notice: "Question expired" });
        const result = await change({
          method: "answer",
          id: question.id,
          text: msg.text,
        });
        return send({
          notice:
            result.type === "answer_accepted"
              ? "Answer accepted"
              : "Invalid or stale answer",
        });
      }
      const result = await change({
        method: "submit",
        input: {
          text: msg.text,
          id: submissionId,
          intent: "follow_up",
          png: msg.png,
          model: msg.model,
        },
      });
      if (result.type !== "receipt")
        return send({submissionId, accepted:false, notice:"Rejected by host"});
      const {receipt} = result;
      const notice = receiptNotice(receipt);
      if (receipt.delivery === "queued" && !announcedQueue.has(receipt.sequence)) {
        announcedQueue.add(receipt.sequence);
        if (announcedQueue.size > 128) announcedQueue.delete(announcedQueue.values().next().value);
        const name = profiles.get(send) || displayName(msg.nickname);
        if (name) session.broadcast({notice, nickname: maskText(name)});
      }
      send({submissionId, accepted:true, receipt, notice});
    },
  });
  if (!persistent && !direct) setTimeout(() => process.exit(0), 3600000);
  if (process.env.I_SHARE_PIPE === "1")
    process.stdin.resume().on("end", () => process.exit(0));
  const decoder = new TextDecoder();
  let batch = "", flushTimer;
  function flush() {
    clearTimeout(flushTimer);
    if (batch) session.broadcast(maskEvent({output:batch}));
    batch = "";
  }
  function publish(msg) {
    if (typeof msg.output !== "string") {
      flush();
      return session.broadcast(maskEvent(msg));
    }
    if (batch.length + msg.output.length > 4096) flush();
    if (!batch) flushTimer = setTimeout(flush, 50);
    batch += msg.output;
  }
  async function poll(attempt = 0) {
    const { page, type, reason } = await ask({ method: "wait", cursor });
    // Disconnected bridges can hold a wait slot until their long poll ends.
    if (type === "rejected" && reason === "too many concurrent waits" && attempt < 6) {
      await new Promise(resolve => setTimeout(resolve, 100 * 2 ** attempt));
      return poll(attempt + 1);
    }
    if (!page) throw Error("Host refused event wait");
    if (page.latest) {
      flush();
      ({ cursor, question } = await ask({ method: "status" }));
      session.broadcast({ question: maskEvent(question) });
      decoder.decode();
      session.broadcast({
        gap: true,
        notice: "Live stream gap; some events unavailable",
      });
    } else {
      cursor = page.cursor;
      for (const { payload: p } of page.events) {
        if (p.kind === "question") question = p.question;
        projectEvent(p, decoder, publish);
        if (p.kind === "output_end") flush();
      }
    }
    setImmediate(() => poll().catch(closed));
  }
  await poll();
}
async function join() {
  const lines = createInterface({
    input: process.stdin,
    output: process.stdout,
  });
  const link =
    process.env.I_SHARE_INVITE || (await lines.question("Invite URL: "));
  let writable = false;
  let goalTicket;
  let pending = null;
  let gap = false, historyId = 0, before = null, loading = false;
  let anchor, collect, readingOlder = false, recovering = false;
  function requestHistory(cursor) {
    loading = true;
    session.broadcast({ historyId: ++historyId, before: cursor, ...(collect ? {after:anchor} : {}) });
  }
  function recover(older = false, catchUp = false) {
    if (!writable) return console.error("History requires write or control");
    if (older && !before) return console.error("No older page; use /history for the latest");
    readingOlder = older;
    recovering = catchUp;
    collect = catchUp && anchor ? savedSuffix(anchor) : null;
    requestHistory(older ? before : null);
  }
  const session = await connect({
    link,
    deviceKey,
    pairing: code => console.error("Verify on the host: " + code),
    rtc,
    closed,
    incompatible() {
      console.error("Incompatible Share version; update the guest and host.");
      closed();
    },
    status(path, permission) {
      writable = ["control", "write"].includes(permission);
      console.log(path, permission);
      if (writable && loading) recover(false, recovering);
    },
    offline() {
      goalTicket = null;
      pending = null;
      collect = null;
      historyId++;
      writable = false;
      console.error("Reconnecting…");
    },
    receive(msg) {
      if ("goalResult" in msg) return console.log(words[msg.goalResult]?.[1]??words.goalUnknown[1]);
      if ("goalStatus" in msg || "contextStatus" in msg) {
        if ("goalStatus" in msg) goalTicket = msg.goalStatus?.ticket;
        const tr=key=>words[key][1];
        const text="goalStatus" in msg ? goalLabel(msg.goalStatus,tr) : contextLabel(msg.contextStatus,tr);
        return console.log(text.replace(/[\x00-\x1f\x7f-\x9f]/g,""));
      }
      if (writable && msg.gap) {
        gap = true;
        recover(false, true);
      }
      if (gap && Number.isInteger(msg.finished)) {
        gap = false;
        recover(false, true);
      }
      if ("historyId" in msg) {
        if (msg.historyId !== historyId || !writable || !loading) return;
        loading = false;
        if (msg.expired) {
          before = null;
          if (collect) return recover();
          return console.error("History expired; use /history to refresh");
        }
        if (!msg.history) {
          collect = null;
          return console.error("History unavailable; retry /history");
        }
        const result = collect ? collect(msg.history) : { pages: [msg.history.items] };
        if (result.cursor) return requestHistory(result.cursor);
        collect = null;
        if (!result.merged) before = msg.history.next;
        const items = result.pages.flat();
        if (!readingOlder && (!result.merged || items.length)) anchor = items.at(-1)?.messageId;
        if (result.merged && !items.length) return;
        console.log("[Saved messages; may overlap live output]");
        for (const item of items) {
          const text = item.user != null ? "> " + item.user :
            item.tool?.type === "tool" ? "[Tool: " + item.tool.name + "]" : item.output;
          if (typeof text === "string")
            console.log(text.replace(/[\x00-\x09\x0b-\x1f\x7f-\x9f]/g, ""));
        }
        if (before) console.log("[/history older for earlier messages]");
        return;
      }
      if ("question" in msg) {
        pending = msg.question;
        if (!pending) return console.log("[Question closed]");
        const { question, options = [] } = pending.spec;
        const choices = options.map(
          (item, i) => String.fromCharCode(65 + i) + ". " + item,
        );
        console.log(
          [
            "? " + question,
            ...choices,
            writable ? "/answer B: details · /answer TEXT" : "Read only",
          ]
            .join("\n")
            .replace(/[\x00-\x09\x0b-\x1f\x7f-\x9f]/g, ""),
        );
        return;
      }
      const text =
        msg.output ??
        (msg.user
          ? "\n> " + msg.user + "\n"
          : msg.notice
            ? "\n[" + msg.notice + "]\n"
            : "");
      process.stdout.write(
        String(text).replace(/[\x00-\x08\x0b-\x1f\x7f-\x9f]/g, ""),
      );
    },
  });
  lines.on("line", (text) => {
    const query=inspection(text);
    if (text === "/leave") process.exit(0);
    else if (query?.goalAction && writable) {
      if (!goalTicket) return console.error(words.goalRefresh[1]);
      session.broadcast({...query,ticket:goalTicket});
      goalTicket = null;
    }
    else if (query && writable) session.broadcast(query);
    else if (query!==null) console.error(words.hostCommand[1]);
    else if (text === "/history" || text === "/history older")
      recover(text === "/history older");
    else if (text.startsWith("/answer ")) {
      if (writable && pending)
        session.broadcast({ questionId: pending.id, text: text.slice(8) });
      else console.error("No writable question");
    } else if (writable) session.broadcast({ text, submissionId: crypto.randomUUID() });
    else console.error("Not writable");
  });
}
try {
  if (action === "serve-paired" || action === "serve-quick") await serve();
  else if (action === "join") await join();
  else throw Error("Expected serve-paired or join");
} catch {
  startupFailure();
  console.error("Share startup failed. Check invite, host and relay.");
  process.exit(1);
}
