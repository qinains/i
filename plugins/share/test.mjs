import WS from "ws";
import test from "node:test";
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { createServer } from "node:http";
import { createInterface } from "node:readline";
import { EventEmitter, once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { connect, negotiateVersion } from "./wire.mjs";
import { incoming, outgoing, savedDelta, savedSuffix } from "./replay.mjs";
import { maskEvent } from "./privacy.mjs";
import { auditLog, audited } from "./audit.mjs";
import { deviceRoster, monitorInvite, readPrivate } from "./devices.mjs";
import { linkSync, readFileSync, statSync, symlinkSync, unlinkSync, readdirSync } from "node:fs";

test("idle invitation checks slow down only with a working watcher and no guests", t => {
  const dir = mkdtempSync(tmpdir() + "/i-share-watch-");
  t.after(() => rmSync(dir, {recursive:true,force:true}));
  const file = resolve(dir, "invite-view");
  t.mock.timers.enable({apis:["setInterval"]});
  for (const mode of ["idle","active","new peer","unavailable","error","missed","event"]) {
    writeFileSync(file, "saved", {mode:0o600});
    let revoked = 0;
    const watcher = new EventEmitter();
    watcher.close = () => watcher.removeAllListeners();
    const guard = monitorInvite(file, "saved", () => revoked++, (path, handler) => {
      if (mode === "unavailable") throw Error("unsupported");
      assert.equal(path, dir);
      return watcher.on("change", handler);
    });
    if (mode === "active" || mode === "idle") guard.presence(1);
    if (mode === "idle") guard.presence(-1);
    if (mode === "error") watcher.emit("error", Error("watch failed"));
    unlinkSync(file);
    watcher.emit("change", "rename", "unrelated");
    assert.equal(revoked, 0);
    if (mode === "event") watcher.emit("change", "rename", "invite-view");
    else if (mode === "new peer") guard.presence(1);
    else {
      t.mock.timers.tick(1000);
      if (mode === "idle" || mode === "missed") {
        assert.equal(revoked, 0);
        t.mock.timers.tick(14000);
      }
    }
    assert.equal(revoked, 1, mode);
    assert.equal(guard.check(), false);
    guard.close();
  }
});

test("Share private files reject aliases, broad permissions and oversized data", t => {
  const dir = mkdtempSync(tmpdir() + "/i-share-file-");
  t.after(() => rmSync(dir, {recursive:true,force:true}));
  const file = resolve(dir,"invite");
  writeFileSync(file,"guest", {mode:0o600});
  assert.equal(readPrivate(file),"guest");
  assert.throws(() => readPrivate(file, 4));
  symlinkSync(file, file+".link");
  assert.throws(() => readPrivate(file+".link"));
  linkSync(file, file+".alias");
  assert.throws(() => readPrivate(file));
  unlinkSync(file+".alias");
  chmodSync(file,0o644);
  assert.throws(() => readPrivate(file));
});

test("revoking a device updates only its existing slot and a failed grant is not published", t => {
  const dir = mkdtempSync(tmpdir() + "/i-share-devices-");
  t.after(() => rmSync(dir, {recursive:true,force:true}));
  const file = resolve(dir, "trusted");
  const a = "a".repeat(64), b = "b".repeat(64), c = "c".repeat(64);
  const devices = deviceRoster(file);
  devices.grant(a);
  devices.grant(b);
  const reconnect = deviceRoster(file);
  const before = statSync(file);
  assert.throws(() => devices.revoke("a"), /Invalid/);
  assert.equal(devices.revoke(b.slice(0,20)), true);
  assert.equal(statSync(file).ino, before.ino);
  assert.equal(statSync(file).size, before.size);
  assert.equal(reconnect.has(b), false);
  assert.deepEqual(deviceRoster(file).codes(), [a.slice(0,20)]);
  devices.grant(c);
  assert.equal(readFileSync(file, "utf8"), a + "\n" + c);
  writeFileSync(file, a + "\nbroken");
  assert.throws(() => devices.grant(b), /Invalid/);
  assert.equal(devices.codes().includes(b.slice(0,20)), false);
  assert.throws(() => reconnect.has(a), /Invalid/);
  assert.throws(() => deviceRoster(file), /Invalid/);
  unlinkSync(file);
  symlinkSync(resolve(dir, "missing"), file);
  assert.throws(() => deviceRoster(file));
});

test("revocation while awaiting a catalog prevents dispatch, not an already submitted task", async () => {
  const pending = new AbortController(), submitted = new AbortController();
  const outcomes = [];
  const audit = (_device, _action, result) => outcomes.push(result);
  let calls = 0;
  const dispatch = signal => audited(audit, "a".repeat(20), "submit", async () => {
    calls++;
    return { type: "receipt" };
  }, signal);
  const delayed = Promise.resolve().then(() => dispatch(pending.signal));
  pending.abort();
  await assert.rejects(delayed, {name:"AbortError"});
  assert.equal(calls, 0);
  assert.deepEqual(outcomes, []);
  const sent = dispatch(submitted.signal);
  submitted.abort();
  assert.equal((await sent).type, "receipt");
  assert.deepEqual(outcomes, ["requested","accepted"]);
  assert.equal(calls, 1);
});

test("audit fails closed before dispatch, and ambiguous outcomes stay unknown", async t => {
  const dir = mkdtempSync(tmpdir() + "/i-share-audit-");
  t.after(() => rmSync(dir, {recursive:true,force:true}));
  const log = auditLog(dir, "control"), code = "0123456789abcdef0123";
  const file = resolve(dir, "share-audit.jsonl");
  await assert.rejects(audited(log, code, "submit", () => { throw Error("secret"); }));
  const rows = readFileSync(file, "utf8").trim().split("\n").map(line => JSON.parse(line));
  assert.deepEqual(rows.map(row => row.result), ["requested","unknown"]);
  assert.equal(rows[0].event, rows[1].event);
  assert.equal(statSync(file).mode & 0o777, 0o600);
  assert.doesNotMatch(JSON.stringify(rows), /secret/);
  unlinkSync(file);
  const target = resolve(dir, "target");
  writeFileSync(target, "untouched", {mode:0o600});
  symlinkSync(target, file);
  let ran = false;
  await assert.rejects(audited(log, code, "approve", () => { ran = true; }));
  assert.equal(ran, false);
  assert.equal(readFileSync(target, "utf8"), "untouched");
});

test("Share masks credentials in projected history and tools without editing source", () => {
  const raw = { items: [{ user: "API_KEY='private value'", tool: {
    arguments: '{"password":"private value"}', access_token: "private value",
    result: "Authorization: Bearer private-token-value",
  } }], next: "cursor" };
  const masked = maskEvent(raw);
  assert.doesNotMatch(JSON.stringify(masked), /private/);
  assert.equal(masked.next, "cursor");
  assert.equal(raw.items[0].tool.access_token, "private value");
});

test("wire negotiation rejects malformed and disjoint ranges", () => {
  assert.equal(negotiateVersion(), null);
  assert.equal(negotiateVersion({ min: 1, max: 3 }), 2);
  for (const range of [null, {}, { min: 1, max: 1 }, { min: 3, max: 4 }, { min: 1, max: 0 }, { min: "2", max: 2 }])
    assert.equal(negotiateVersion(range), null);
});

test("no host or guest can silently fall back to bearer mode", async () => {
  for (const hosting of [true, false])
    await assert.rejects(connect({ hosting }), /requires device pairing/);
});

test("reconnect commits only consumed events, bounds replay and isolates new guests",async()=>{
  const source=outgoing(), seen=[];
  let fail=true;
  const sink=incoming(msg=>{
    if(fail) throw Error("consumer closed");
    seen.push(msg.seq);
  });
  const packets=[];
  source.replay(sink.resume(),m=>packets.push(m));
  await sink.deliver(packets.shift());
  const first=source.append({text:"a"});
  await assert.rejects(sink.deliver(first),/consumer closed/);
  assert.equal(sink.resume().cursor,0);
  fail=false;
  assert.equal(source.replay(sink.resume(),m=>packets.push(m)),false);
  for(const p of packets.splice(0))await sink.deliver(p);
  await sink.deliver(first);
  assert.deepEqual(seen,[1]);
  await assert.rejects(sink.deliver({seq:3}),/sequence gap/);
  for(let n=0;n<200;n++)source.append({text:"b"});
  assert.equal(source.replay(sink.resume(),m=>packets.push(m)),true);
  assert.equal(packets.length,129);
  assert.equal(packets[0].baseline,73);
  const fresh=[];
  source.replay({ticket:crypto.randomUUID(),cursor:0},m=>fresh.push(m));
  assert.deepEqual(fresh,[{baseline:201}]);
});
import { chmodSync, copyFileSync, mkdtempSync, rmSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { chromium, firefox, webkit } from "../../clients/web/app/node_modules/playwright/index.mjs";
const engine = {chromium, firefox, webkit}[process.env.I_SHARE_TEST_BROWSER ?? "chromium"];
assert.ok(engine, "Expected I_SHARE_TEST_BROWSER=chromium|firefox|webkit");

test("saved delta only transmits newer rows and retains pending pages in order", () => {
  const original = { items:[{messageId:"old",output:"private"},{messageId:"seen"},{messageId:"new"}], next:"older" };
  const collect = savedSuffix("seen");
  assert.deepEqual(collect({items:[{messageId:"head"}],next:"cursor"}), {cursor:"cursor"});
  const delta = savedDelta(original,"seen");
  assert.ok(!JSON.stringify(delta).includes("private"));
  assert.deepEqual(collect(delta),{pages:[[{messageId:"new"}],[{messageId:"head"}]],merged:true});
  assert.deepEqual(savedSuffix("new")(savedDelta(original,"new")),{pages:[[]],merged:true});
  for (const bad of [null, {}, "gone", "x".repeat(257)]) assert.equal(savedDelta(original,bad),original);
  assert.equal(original.items.length,3);
});

test("saved suffix crosses long gaps, deduplicates overlap and rejects cursor cycles", () => {
  const collect = savedSuffix("anchor");
  const row = n => ({messageId:String(n)});
  for (let n=64; n>0; n--)
    assert.deepEqual(collect({items:[row(n),row(n+1)],next:String(n)}), {cursor:String(n)});
  const result = collect({items:[row("anchor"),row(1)],next:null});
  assert.equal(result.merged,true);
  assert.deepEqual(result.pages.flat(),Array.from({length:65},(_,i)=>row(i+1)));
  const cycle = savedSuffix("gone");
  cycle({items:[],next:"same"});
  assert.throws(()=>cycle({items:[],next:"same"}),/cycle/);
});

test("saved suffix rebuilds a missing anchor from the full snapshot", () => {
  const collect = savedSuffix("gone");
  for (let n = 8; n > 1; n--)
    assert.deepEqual(collect({items:[n],next:n-1}), {cursor:n-1});
  assert.deepEqual(collect({items:[1],next:null}), {
    pages:[[1],[2],[3],[4],[5],[6],[7],[8]], merged:false,
  });
});

test("join recovers a gap across pages without mixing interrupted reads or replaying input", t => {
  const cwd = mkdtempSync(tmpdir() + "/i-share-history-");
  t.after(() => rmSync(cwd, {recursive:true,force:true}));
  for (const name of ["main.mjs", "replay.mjs", "privacy.mjs", "audit.mjs", "devices.mjs", "labels.mjs"])
    copyFileSync(new URL(name,import.meta.url),resolve(cwd,name));
  writeFileSync(resolve(cwd,"wire.mjs"), `
    export const iceServers=[];
    export async function connect({status,receive,offline}) {
      status("relay","write");
      let n=0;
      return {broadcast({historyId,before,after,...extra}) {
        if (after !== [undefined,undefined,"anchor","anchor","anchor","anchor","newest"][n])
          throw Error("unexpected history anchor");
        if (Object.keys(extra).length || before !== [null,"old",null,"partial",null,"fresh",null][n++])
          throw Error("unexpected command or cursor");
        const page=(names,next)=>receive({historyId,history:{
          items:names.map(messageId=>({user:messageId,messageId})), next
        }});
        if(n===1)page(["anchor"],"old");
        if(n===2){page(["older"]);receive({gap:true});}
        if(n===3)page(["obsolete"],"partial");
        if(n===4){offline();status("relay","write");page(["stale"]);}
        if(n===5)page(["newest"],"fresh");
        if(n===6){page(["anchor","middle"]);receive({finished:0});}
        if(n===7)page(["newest","final"]);
      }};
    }`);
  const output=execFileSync(process.execPath,["main.mjs","join"],{
    cwd,env:{...process.env,I_SHARE_INVITE:"fixture"},timeout:5000,encoding:"utf8",
    input:"/history\n/history older\n/leave\n",
  });
  assert.deepEqual(output.split("\n").filter(line=>line.startsWith("> ")),
    ["> anchor","> older","> middle","> newest","> final"]);
});

test(
  `one isolated host, ${engine.name()} + CLI, fallback, read-only and FIFO`,
  { timeout: 75000 },
  async (t) => {
    const cwd = mkdtempSync(tmpdir() + "/i-share-test-");
    let stop, browser;
    t.after(async () => {
      await browser?.close();
      try {
        stop?.();
      } finally {
        rmSync(cwd, { recursive: true, force: true });
      }
    });
    const requests = [];
    const model = createServer(async (req, res) => {
      let body = "";
      for await (const data of req) body += data;
      const content = "answer-" + ++count;
      requests.push(JSON.parse(body));
      res.writeHead(200, { "content-type": "application/json" });
      if (count === 7) return;
      if (count === 5)
        return res.end(
          JSON.stringify({
            choices: [
              {
                finish_reason: "tool_calls",
                message: {
                  role: "assistant",
                  tool_calls: [
                    {
                      id: "create",
                      type: "function",
                      function: {
                        name: "write",
                        arguments: JSON.stringify({
                          path: "demo.txt",
                          content: "remote approval test",
                        }),
                      },
                    },
                  ],
                },
              },
            ],
          }),
        );
      if (count === 3)
        return res.end(
          JSON.stringify({
            choices: [
              {
                finish_reason: "tool_calls",
                message: {
                  role: "assistant",
                  tool_calls: [
                    {
                      id: "decision",
                      type: "function",
                      function: {
                        name: "ask_user",
                        arguments: JSON.stringify({
                          question: "Which route?",
                          options: ["Short", "Scenic"],
                        }),
                      },
                    },
                  ],
                },
              },
            ],
          }),
        );
      res.end(
        JSON.stringify({
          choices: [
            { message: { role: "assistant", content }, finish_reason: "stop" },
          ],
        }),
      );
    });
    let count = 0;
    model.listen(0, "127.0.0.1");
    await once(model, "listening");
    t.after(() => {
      model.closeAllConnections();
      model.close();
    });
    const exe = process.env.I_SHARE_TEST_BINARY
      ? resolve(process.env.I_SHARE_TEST_BINARY)
      : resolve(import.meta.dirname, "../../target/release/i");
    const env = {
      PATH: process.env.PATH,
      HOME: cwd,
      I_CONFIG_DIR: cwd + "/config",
      I_DATA_DIR: cwd + "/data",
      I_CACHE_DIR: cwd + "/cache",
      I_RUNTIME_DIR: cwd + "/runtime",
      I_SHARE_PLUGIN: resolve(import.meta.dirname, "main.mjs"),
      PORT: "0",
      API_BASE_URL: "http://127.0.0.1:" + model.address().port + "/v1",
      API_MODEL: "mock",
      API_KEY: "local",
    };
    const hosts = new Map();
    function trust(url, code) {
      assert.match(code, /^[a-f0-9]{20}$/);
      hosts.get(url).stdin.write("/share trust " + code + "\n");
    }
    async function pair(tab, url) {
      const request = tab.getByText(/^\/share trust [a-f0-9]{20}$/);
      await request.waitFor({timeout:5000});
      trust(url, (await request.textContent()).split(" ").at(-1));
    }
    const testDevice = url => ({
      deviceKey: () => crypto.subtle.generateKey({ name:"ECDH", namedCurve:"P-256" }, false, ["deriveBits"]),
      pairing: code => trust(url, code),
    });
    async function launch(bin, ...args) {
      const child = spawn(bin, args, {
        cwd,
        env,
        stdio: ["pipe", "pipe", args[0] === "join" ? "pipe" : "inherit"],
      });
      t.after(() => child.kill());
      if (args[0] === "join") {
        createInterface({input:child.stderr}).on("line", line => {
          const match = /^Verify on the host: ([a-f0-9]{20})$/.exec(line);
          if (match) trust(args[1], match[1]);
        });
      }
      const lines = createInterface({ input: child.stdout });
      const [line] = await Promise.race([
        once(lines, "line"),
        once(child, "exit").then(() => {
          throw Error("early exit");
        }),
      ]);
      if (args[0] === "share") hosts.set(line, child);
      return { line, child, lines };
    }
    // Exercise the same archive sent by CI, outside the source dependency tree.
    const release = mkdtempSync(tmpdir() + "/i-share-release-");
    t.after(() => rmSync(release, {recursive:true,force:true}));
    const archive = execFileSync("bash", [resolve(import.meta.dirname, "deploy/archive.sh")]);
    execFileSync("tar", ["-xzf", "-", "-C", release], {input:archive});
    env.I_SHARE_URL = (await launch(process.execPath, resolve(release, "relay.mjs"))).line;
    for (const name of ["viewer.json","relay.mjs","health.mjs","main.mjs","node_modules/ws/package.json"]) {
      const response = await fetch(env.I_SHARE_URL + "/share/" + name);
      assert.equal(response.status, 404, name);
    }
    mkdirSync(env.I_CONFIG_DIR, { recursive: true });
    env.I_SHARE_MODELS = "mock-alt";
    writeFileSync(env.I_CONFIG_DIR + "/share-origin", env.I_SHARE_URL + "/share/\n");
    for (const origin of ["null", "https://foreign.invalid"]) {
      const ws = new WS(env.I_SHARE_URL.replace(/^http/, "ws") + "/r/" + crypto.randomUUID() + "/guest", { origin });
      await assert.rejects(once(ws, "open"), /response: 401/);
    }
    await t.test("host-side peer failure reconnects just that guest without replaying commands",
      {timeout:6000},async child=>{
        const key=Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64url");
        const link=env.I_SHARE_URL+"/#"+crypto.randomUUID()+"."+key;
        const config={link,reconnect:false,rtc(){throw Error("relay only");},closed(){}};
        const ready=Promise.withResolvers(),again=Promise.withResolvers(),seen=[];
        const source=await connect({...config,hosting:true,mode:"write",status:ready.resolve,authorizeDevice:()=>true,
          receive(msg){
            seen.push(msg.text);
            if(msg.text==="interrupt")throw Error("fixture: stop peer");
          }});
        await ready.promise;
        const received=[[],[]],connected=[0,0],complete=Promise.withResolvers();
        for(const i of [0,1]){
          const online=Promise.withResolvers();
          const options={...config,reconnect:i===1,deviceKey:testDevice(link).deviceKey,
            status(){if(++connected[i]===1)online.resolve();else again.resolve();},
            receive(msg){
              if(msg.text) received[i].push(msg.text);
              if(received.every(messages=>messages.includes("after")))complete.resolve();
            }};
          child.after(()=>{options.reconnect=false;});
          const guest=await connect(options);
          await online.promise;
          if(i===1)guest.broadcast({text:"interrupt"});
        }
        await again.promise;
        source.broadcast({text:"after"});
        await complete.promise;
        assert.deepEqual(connected,[1,2]);
        assert.deepEqual(received,[["after"],["after"]]);
        assert.deepEqual(seen,["interrupt"]);
      });
    delete env.I_SHARE_URL;
    const host = (...args) =>
      execFileSync(exe, ["host", "demo", ...args], {
        env,
        cwd,
        encoding: "utf8",
      });
    host();
    stop = () => host("stop");
    assert.match(host("status"), /"background":true/);
    assert.equal(host("wait").trim(), "idle");
    const link = (await launch(exe, "share", "demo", "write")).line;
    assert.equal(new URL(link).pathname, "/share/");
    const temporary = await launch(
      exe,
      "share",
      "demo",
      "view",
      "--persistent",
    );
    const exited = once(temporary.child, "exit");
    temporary.child.kill();
    await exited;
    let saved = await launch(exe, "share", "demo", "view", "--persistent");
    assert.equal(saved.line, temporary.line);
    const view = (await launch(exe, "share", "demo", "view")).line;
    browser = await engine.launch();
    // Exercise the encrypted hello with a future guest, not just the range helper.
    const future = await browser.newPage({ locale: "en-US" });
    let dials = 0;
    future.on("websocket", () => dials++);
    await future.route("**/wire.mjs", async route => {
      const response = await route.fetch();
      const original = await response.text();
      const body = original.replace("const protocol = { min: 2, max: 2 };",
        "const protocol = { min: 3, max: 3 };");
      assert.notEqual(body, original);
      await route.fulfill({ response, body });
    });
    await future.goto(link);
    await future.getByText(/Incompatible Share version/).waitFor({ timeout: 5000 });
    await future.selectOption("#lang", "zh");
    assert.equal(await future.locator("h1").innerText(), "Share 版本不兼容");
    assert.match(await future.locator("#subtitle").innerText(), /更新客户端和主机/);
    assert.ok(await future.locator("#message").isDisabled());
    const page = await browser.newPage({ locale: "zh-CN" });
    page.on("pageerror", console.error);
    await page.goto(link);
    await pair(page, link);
    // Headless WebKit may not produce ICE candidates. Let its real negotiation
    // complete and require a working fallback instead of forcing RTC off.
    const transport = engine === webkit ? /^(P2P|Relay) · 可读写/ : /^P2P · 可读写/;
    await page.getByText(transport).waitFor({ timeout: 18000 });
    t.diagnostic(await page.locator("small").innerText());
    assert.equal(page.url(), new URL("/share/", link).href);
    assert.deepEqual(await page.evaluate(() => Object.keys(history.state)), ["projectId"]);
    const reader = await browser.newPage({ locale: "zh-CN" });
    const relayOnly = () => {
      window.RTCPeerConnection = undefined;
      window.WebSocket = class extends WebSocket {
        constructor(...args) {
          super(...args);
          window.socket = this;
        }
      };
    };
    await t.test("persistent links require device approval and remember only the paired browser", async () => {
      async function restartBridge() {
        const stopped = once(saved.child, "exit");
        saved.child.kill();
        await stopped;
        saved = await launch(exe, "share", "demo", "view", "--persistent");
        assert.equal(saved.line, temporary.line);
        await tab.reload();
      }
      const tab = await browser.newPage({locale:"en-US"});
      await tab.addInitScript(relayOnly);
      await tab.goto(saved.line);
      const prompt = tab.getByText(/^\/share trust [a-f0-9]{20}$/);
      await prompt.waitFor({ timeout: 5000 });
      const code = await prompt.textContent();
      saved.child.stdin.write(code.split(" ").at(-1) + "\n");
      saved.child.stdin.write("/share trust 00000000000000000000\n");
      await delay(150);
      assert.equal(await prompt.textContent(), code);
      saved.child.stdin.write(code + "\n");
      await tab.getByText("Relay · Read only").waitFor({ timeout: 5000 });
      await restartBridge();
      await tab.getByText("Relay · Read only").waitFor({ timeout: 5000 });
      const other = await browser.newPage({locale:"en-US"});
      await other.goto(saved.line);
      await other.getByText(/^\/share trust [a-f0-9]{20}$/).waitFor({ timeout: 5000 });
      assert.notEqual(await other.locator("#subtitle").textContent(), code);
      await other.close();
      saved.child.stdin.write(code.replace("trust", "untrust") + "\n");
      await prompt.waitFor({ timeout: 5000 });
      assert.equal(await prompt.textContent(), code);
      await restartBridge();
      await prompt.waitFor({ timeout: 5000 });
      assert.equal(await prompt.textContent(), code);
      await tab.close();
    });
    await t.test("tampered invitations cannot reconnect; unavailable storage never saves plaintext", async () => {
      const tab = await browser.newPage({locale:"en-US"});
      await tab.addInitScript(relayOnly);
      await tab.goto(view);
      await pair(tab, view);
      await tab.getByText("Relay · Read only").waitFor({ timeout: 5000 });
      await tab.evaluate(() => {
        const [p] = JSON.parse(sessionStorage["share.projects"]);
        p.sealed = (p.sealed[0] === "A" ? "B" : "A") + p.sealed.slice(1);
        sessionStorage["share.projects"] = JSON.stringify([p]);
      });
      let dials = 0;
      tab.on("websocket", () => dials++);
      await tab.reload();
      await tab.locator("#invite").waitFor({ timeout: 5000 });
      assert.equal(dials, 0);
      assert.equal(await tab.evaluate(() => sessionStorage["share.projects"]), "[]");
      await tab.goto("about:blank");
      await tab.addInitScript(() => Object.defineProperty(window, "indexedDB", {value:undefined}));
      await tab.goto(view);
      await pair(tab, view);
      await tab.getByText("Relay · Read only").waitFor({ timeout: 5000 });
      assert.equal(await tab.evaluate(() => sessionStorage["share.projects"]), "[]");
      assert.equal(new URL(tab.url()).hash, "");
      await tab.close();
    });
    await reader.addInitScript(relayOnly);
    await reader.goto(view);
    await pair(reader, view);
    await reader.getByText("Relay · 只读").waitFor({ timeout: 4000 });
    assert.ok(await reader.locator("#message").isDisabled());
    if (engine !== webkit) await t.test("relay upgrades to a live direct channel",async()=>{
      const recovery = await browser.newPage({locale:"en-US"});
      await recovery.addInitScript(() => {
        const rtc = window.RTCPeerConnection;
        window.RTCPeerConnection = undefined;
        const interval = window.setInterval;
        window.setInterval = (fn, delay, ...args) => {
          if (delay === 15000) window.monitor = fn;
          return interval(fn, delay, ...args);
        };
        window.recover = () => {
          window.RTCPeerConnection = rtc;
          const now = performance.now.bind(performance);
          performance.now = () => now() + 70000;
          window.monitor();
        };
      });
      await recovery.goto(view);
      await pair(recovery, view);
      await recovery.getByText("Relay · Read only").waitFor({timeout:4000});
      await recovery.evaluate(() => window.recover());
      await recovery.getByText("P2P · Read only").waitFor({timeout:8000});
      await recovery.evaluate(() => window.monitor());
      await recovery.getByText(/P2P \d+ ms/).waitFor({timeout:4000});
      assert.ok(await recovery.locator("#message").isDisabled());
      await recovery.close();
    });
    assert.equal(dials, 1, "an incompatible client must not keep reconnecting");
    await future.close();
    // Bypass the disabled form: permission must be checked by the bridge.
    const denied = Promise.withResolvers();
    const rogue = await connect({
      ...testDevice(view),
      reconnect: false,
      link: view,
      rtc() {
        throw Error();
      },
      closed() {},
      status() {
        rogue.broadcast({ text: "must not run" });
      },
      receive(msg) {
        denied.resolve(msg.notice);
      },
    });
    assert.equal(await denied.promise, "Text submission denied");
    const cli = await launch(exe, "join", view);
    assert.match(cli.line, /P2P view/);
    let transcript = "";
    cli.lines.on("line", (line) => (transcript += line));
    await reader.evaluate(() => window.socket.close());
    await reader.getByText(/正在重连/).waitFor({ timeout: 3000 });
    await page.click("#catalog");
    await page.selectOption("#model", "mock-alt", { timeout: 4000 });
    for (const s of ["/exit", "first", "second"]) {
      if (s === "second") {
        await page.selectOption("#model", "");
        await page.evaluate(() => {
          const original = crypto.randomUUID.bind(crypto);
          crypto.randomUUID = () => {
            crypto.randomUUID = original;
            return window.secondId = original();
          };
        });
      }
      await page.fill("#message", s);
      await page.press("#message", "Enter");
      if (s === "/exit") await page.getByText(/主机拒绝/).first().waitFor({timeout:3000});
    }
    try {
      await reader.waitForFunction(
        () => document.body.innerText.includes("answer-2"),
        null,
        { timeout: 8000 },
      );
      await page.waitForFunction(
        () => document.body.innerText.includes("answer-2"),
        null,
        { timeout: 8000 },
      );
      for (let i = 0; i < 80 && !transcript.includes("answer-2"); i++)
        await delay(100);
    } catch (e) {
      console.log(await page.locator("body").innerText(), count, transcript);
      throw e;
    }
    assert.equal(count, 2);
    assert.deepEqual(
      requests.map((r) => r.model),
      ["mock-alt", "mock"],
    );
    assert.match(
      await page.locator("main").innerText(),
      /first.*answer-1.*second.*answer-2/s,
    );
    assert.match(transcript, /answer-1.*answer-2/s);
    assert.equal(
      (await reader.locator("main").innerText()).match(/answer-1/g)?.length,
      1,
    );
    await reader.getByText(/#2 已完成/).waitFor({ timeout: 3000 });
    const writer = await launch(exe, "join", link);
    let historyText = "";
    writer.lines.on("line", line => { historyText += line; });
    writer.child.stdin.write("/history\n");
    for (let i=0; i<60 && !historyText.includes("answer-2"); i++) await delay(50);
    assert.match(historyText,/Saved messages.*first.*answer-1.*second.*answer-2/s);
    const left = once(writer.child, "exit");
    writer.child.stdin.write("/leave\n");
    await left;
    assert.equal(count,2);
    await page.getByText(/提交被拒绝.*恢复草稿/).click({ timeout: 3000 });
    assert.equal(await page.inputValue("#message"), "/exit");
    const submissionId = await page.evaluate(() => window.secondId);
    assert.ok(submissionId);
    const duplicate = Promise.withResolvers();
    const retry = await connect({
      ...testDevice(link),
      link, reconnect: false, rtc() { throw Error(); }, closed() {},
      status() { retry.broadcast({ submissionId, text: "second" }); },
      receive(msg) { if (msg.submissionId === submissionId) duplicate.resolve(msg); },
    });
    assert.equal((await duplicate.promise).notice, "Queued #2");
    assert.equal(await page.evaluate(secret => JSON.stringify(sessionStorage).includes(secret), new URL(link).hash.slice(38)),
      false, "session storage should not contain a full invitation");
    await page.evaluate(({id, room}) => {
      sessionStorage.setItem("share.outbox." + room, JSON.stringify([
        {payload:{submissionId:id,text:"second"}},
        {payload:{submissionId:crypto.randomUUID(),text:"unsent draft"}}
      ]));
    },{id:submissionId, room:new URL(link).hash.split(".")[0]});
    await page.reload();
    await page.getByText(/#2 已完成/).waitFor({ timeout: 16000 });
    await page.getByText(/恢复草稿.*unsent draft/).click({ timeout: 3000 });
    assert.equal(await page.inputValue("#message"), "unsent draft");
    assert.equal(await page.getByText(/恢复草稿.*second/).count(),0);
    assert.equal(count, 2);
    await page.fill("#message", "ask a question");
    await page.press("#message", "Enter");
    await page
      .getByRole("button",{name:"B. Scenic"})
      .waitFor({ timeout: 5000 })
      .catch(async (e) => {
        console.log(
          await page.locator("body").innerText(),
          count,
          requests[2]?.tools?.map((t) => t.function.name),
          requests[3]?.messages?.at(-1),
        );
        throw e;
      });
    assert.ok(requests[2].tools.some((t) => t.function.name === "ask_user"));
    await reader.getByRole("button",{name:"B. Scenic"}).waitFor({ timeout: 4000 });
    assert.ok(await reader.getByRole("button",{name:"B. Scenic"}).isDisabled());
    const completion = launch(exe, "host", "demo", "wait");
    const late = await browser.newPage({ locale: "zh-CN" });
    await late.addInitScript(relayOnly);
    await late.goto(link);
    await pair(late, link);
    await late.getByRole("button",{name:"B. Scenic"}).waitFor({ timeout: 5000 });
    await late.locator("section input").fill("quiet");
    await late.evaluate(() => window.socket.close());
    await late.getByText(/正在重连/).waitFor({ timeout: 3000 });
    await late.getByRole("button",{name:"B. Scenic"}).waitFor({ timeout: 5000 });
    assert.equal(await late.locator("section input").inputValue(), "quiet");
    await late.getByRole("button",{name:"B. Scenic"}).click();
    await page.getByText(/answer-4/).waitFor({ timeout: 5000 });
    assert.equal(await page.locator("section").isVisible(), false);
    assert.deepEqual(JSON.parse(requests[3].messages.at(-1).content), {
      choice: 2,
      answer: "Scenic",
      supplement: "quiet",
    });
    assert.equal(count, 4);
    assert.match((await completion).line, /^turn \d+ finished: 0$/);
    const control = (await launch(exe, "share", "demo", "control")).line;
    await t.test("idle write slows down without delaying wake or the control lease",async()=>{
      const tab = await browser.newPage();
      try {
        await tab.clock.install({time:new Date("2026-01-01T00:00:00Z")});
        await tab.clock.pauseAt(new Date("2026-01-01T00:01:00Z"));
        await tab.route("**/wire.mjs",route=>route.fulfill({
          contentType:"text/javascript",
          body:`export async function connect({status,receive,offline}) {
            window.driver={status,receive,offline,checks:0};
            return {broadcast(msg) {
              if (msg.control) window.driver.checks++;
              if (msg.historyId) receive({historyId:msg.historyId,history:{items:[]}});
            }};
          }`,
        }));
        await tab.goto(link);
        await tab.waitForFunction(() => !!window.driver, null, {polling: 20, timeout: 5000});
        const checks=()=>tab.evaluate(()=>window.driver.checks);
        await tab.evaluate(()=>window.driver.status("relay","write"));
        await tab.clock.runFor(59999);
        assert.equal(await checks(),1);
        await tab.clock.runFor(1);
        assert.equal(await checks(),2);
        await tab.evaluate(()=>window.driver.receive({turn:11}));
        await tab.clock.runFor(7000);
        assert.equal(await checks(),4);
        await tab.evaluate(()=>window.driver.receive({turn:null}));
        await tab.clock.runFor(7000);
        assert.equal(await checks(),4);
        await tab.evaluate(()=>document.dispatchEvent(new Event("visibilitychange")));
        assert.equal(await checks(),5);
        await tab.evaluate(()=>window.driver.offline());
        await tab.clock.runFor(61000);
        assert.equal(await checks(),5);
        await tab.evaluate(()=>window.driver.status("relay","control"));
        await tab.clock.runFor(7000);
        assert.equal(await checks(),8);
        await tab.evaluate(()=>{window.driver.offline();window.driver.status("relay","view");});
        await tab.clock.runFor(61000);
        assert.equal(await checks(),8);
      } finally {
        await tab.close();
      }
    });
    const historyView = await browser.newPage({ viewport: {width: 480, height: 640} });
    await historyView.route("**/wire.mjs", route => route.fulfill({
      contentType: "text/javascript",
      body: `export async function connect({status,receive,offline}) {
        window.inject = receive;
        window.reconnect = () => {offline();status("relay","control");};
        window.sent = [];
        setTimeout(() => status("relay","control"),0);
        return {broadcast(msg) {
          window.sent.push(msg);
          if (!msg.historyId) return;
          if (window.holdHistory) return;
          if (!window.initial) {
            window.initial = true;
            receive({user:"early-live"});
          }
          const n = msg.before ?? 0;
          const items = Array.from({length: 32}, (_,i) => ({user:"page-"+n+"-"+i,messageId:n+":"+i}));
          if (window.newTail && n===0) items.push({user:"new-tail",messageId:"new"});
          if (window.committed && n===0) items.push({user:"live-79",messageId:"stable-79"});
          receive({historyId:msg.historyId, history:{items,next:n+1}});
        }};
      }`
    }));
    historyView.setDefaultTimeout(5000);
    await historyView.goto(control);
    await historyView.getByText("› page-0-31", {exact:true}).waitFor();
    await historyView.click("#terminal-toggle");
    await historyView.evaluate(()=>{
      const {terminalId}=window.sent.findLast(m=>m.terminal==="tail");
      window.inject({terminalId,terminal:{job:7,text:"<b>output</b>",revision:"current",ticket:"once"}});
    });
    assert.equal(await historyView.locator("#terminal pre").textContent(),"#7\n<b>output</b>");
    await historyView.fill("#terminal input","hello");
    await historyView.waitForFunction(()=>window.sent.some(m=>m.terminal==="tail" && m.job===7 && m.revision==="current"));
    await historyView.evaluate(()=>{
      const {terminalId}=window.sent.findLast(m=>m.terminal==="tail");
      window.inject({terminalId,terminal:{job:7,unchanged:true,revision:"current",ticket:"once"}});
    });
    assert.equal(await historyView.locator("#terminal pre").textContent(),"#7\n<b>output</b>");
    await historyView.click("#terminal-send");
    assert.deepEqual(await historyView.evaluate(()=>window.sent.filter(m=>m.terminal==="input").map(m=>[m.ticket,m.line])),[["once","hello"]]);
    assert.ok(await historyView.locator("#terminal input").isHidden());
    await historyView.click("#terminal-toggle");
    assert.match(await historyView.locator("main").textContent(), /page-0-31.*early-live/s);
    await historyView.evaluate(() => window.inject({gap:true}));
    assert.equal(await historyView.getByText("› early-live", {exact:true}).count(),0);
    for (let i=0;i<4;i++) await historyView.click("#older");
    await historyView.waitForFunction(() => document.querySelectorAll(".history-page:empty").length>0);
    await historyView.locator("main").evaluate(el => {el.scrollTop=0;});
    await historyView.getByText("› page-4-0", {exact:true}).waitFor();
    await historyView.evaluate(() => {
      window.newTail = true;
      window.inject({turn:7});
      const count = window.sent.length;
      window.inject({gap:true});
      if (window.sent.length !== count) throw Error("history requested while busy");
      window.inject({control:{turn:null}});
      if (window.sent.length === count) throw Error("missing gap recovery after idle heartbeat");
      window.inject({gap:true,notice:"Stream gap: earlier updates unavailable"});
      window.inject({historyId:1,history:{items:[{user:"stale"}]}});
    });
    assert.equal(await historyView.locator(".history-page").count(),6);
    await historyView.getByText("› page-4-0", {exact:true}).waitFor();
    await historyView.locator("main").evaluate(el => {el.scrollTop=el.scrollHeight;});
    await historyView.getByText("› new-tail", {exact:true}).waitFor();
    await historyView.getByText("› page-0-31", {exact:true}).waitFor();
    assert.equal(await historyView.getByText("› stale").count(),0);
    assert.equal(await historyView.evaluate(() => window.sent.some(m=>m.submissionId)),false);
    await historyView.evaluate(() => {
      for (const bps of [0,null]) window.inject({meter:{
        elapsed_seconds:4,requests:2,estimated_usd:0.01,priced_responses:1,
        slots:[{label:"cache",bps,paired:1,responses:2}]
      }});
    });
    assert.match(await historyView.locator(".meter").first().innerText(),/0\.0% \(1\/2\)/);
    assert.match(await historyView.locator(".meter").last().innerText(),/—/);
    await historyView.evaluate(() => {
      for (let i=0;i<80;i++) window.inject({user:"live-"+i});
    });
    assert.equal(await historyView.locator(".history-page").count(),9);
    await historyView.getByText("› live-79", {exact:true}).waitFor();
    await historyView.evaluate(() => {
      window.committed = true;
      window.inject({turn:null,finished:0,notice:"Finished"});
      window.inject({gap:true});
    });
    await historyView.getByText("› live-79", {exact:true}).waitFor();
    assert.equal(await historyView.getByText("› live-79", {exact:true}).count(),1);
    assert.equal(await historyView.getByText("› live-78", {exact:true}).count(),0);
    // The previous tail may still be virtualized until IntersectionObserver runs.
    await historyView.getByText("› new-tail", {exact:true}).waitFor();
    assert.equal(await historyView.getByText("› new-tail", {exact:true}).count(),1);
    await historyView.evaluate(() => {
      window.holdHistory = true;
      window.inject({gap:true});
      const last = () => window.sent.findLast(m => m.historyId);
      window.inject({historyId:last().historyId,history:{items:[{user:"old-suffix"}],next:"old-token"}});
      const interrupted = last();
      if (interrupted.before !== "old-token") throw Error("not paging");
      window.reconnect();
      if (last().before !== null) throw Error("resumed an outdated snapshot");
      window.inject({historyId:interrupted.historyId,history:{items:[{user:"stale-page"}]}});
      window.inject({historyId:last().historyId,history:{items:[{user:"latest",messageId:"latest"}],next:"fresh-token"}});
      window.inject({historyId:last().historyId,history:{items:[
        {user:"live-79",messageId:"stable-79"}, {user:"middle",messageId:"middle"}
      ]}});
    });
    const restored = await historyView.locator("main").textContent();
    assert.match(restored, /live-79.*middle.*latest/s);
    assert.doesNotMatch(restored, /old-suffix|stale-page/);
    await historyView.close();
    const owner = await browser.newPage({ locale: "zh-CN" });
    owner.on("pageerror", console.error);
    await owner.addInitScript(relayOnly);
    await owner.goto(control);
    await pair(owner, control);
    owner.setDefaultTimeout(7500);
    try {
      await owner.getByText("Relay · 可控制").waitFor();
      await owner.fill("#message", "/goal status");
      await owner.press("#message", "Enter");
      await owner.getByText(/未保存目标/).waitFor();
      await owner.fill("#message", "/context show");
      await owner.press("#message", "Enter");
      await owner.getByText(/已保存消息 \d+/).waitFor();
      await owner.fill("#message", "/goal resume");
      await owner.press("#message", "Enter");
      await owner.getByText(/未发送给模型/).waitFor();
      await owner.fill("#message", "");
      assert.ok(await page.locator("#terminal-toggle").isHidden());
      await owner.click("#terminal-toggle");
      await owner.getByText(/终端未共享/).waitFor();
      assert.match(host("bg","pty","read -r line && echo received:$line && sleep 30"),/#1/);
      assert.match(host("bg","list"),/#1/);
      host("bg","share","1","input");
      await owner.click("#terminal-refresh");
      await owner.fill("#terminal input","from-browser");
      await owner.click("#terminal-send");
      await owner.locator("#terminal pre").filter({hasText:"received:from-browser"}).waitFor();
      assert.match(host("bg","tail","1"),/received:from-browser/);
      host("bg","share","off");
      await owner.getByText(/终端未共享/).waitFor();
      assert.ok(await owner.locator("#terminal input").isHidden());
      host("bg","stop","1");
      await owner.click("#terminal-toggle");
      await owner.getByText(/answer-1/).waitFor();
      const chooser = page.waitForEvent("filechooser");
      await page.click("#attach");
      await (
        await chooser
      ).setFiles({
        name: "test.png",
        mimeType: "image/png",
        buffer: await page.screenshot(),
      });
      await page.waitForSelector("#image");
      await page.waitForSelector("#preview");
      assert.ok(await page.locator("#preview").evaluate(c => Math.max(c.width,c.height) <= 96));
      await page.fill("#message", "create a file");
      await page.press("#message", "Enter");
      await owner.waitForSelector("#gate");
      assert.ok(!(await page.locator("#preview").isVisible()));
      assert.ok(!(await page.locator("#gate").isVisible()));
      assert.match(await owner.locator("#gate pre").innerText(), /demo.txt/);
      await owner.click("#allow");
      await owner.getByText(/answer-6/).waitFor();
      assert.match(JSON.stringify(requests[4]), /image_url/);
      const restored = await browser.newPage({locale:"en-US"});
      await restored.addInitScript(relayOnly);
      restored.setDefaultTimeout(7500);
      await restored.goto(link);
      await pair(restored, link);
      await restored.getByText("Preview image #1").first().click();
      await restored.getByText("View original #1").first().click();
      await restored.getByText("Hide image #1").first().waitFor();
      assert.ok(await restored.locator("main canvas").first().evaluate(c=>c.width>160));
      await restored.close();
      await page.locator("details summary").last().click();
      assert.match(
        await page.locator("details").last().innerText(),
        /remote approval test/,
      );
      await owner.fill("#message", "wait");
      await owner.press("#message", "Enter");
      await owner.getByText(/#5 运行中/).waitFor();
      await owner.getByText("› wait", { exact: true }).waitFor();
      page.once("dialog", (d) => d.accept());
      await page.click("#stop");
      await owner.getByText(/#5 已停止/).waitFor();
      const mobile = await browser.newPage({
        locale: "en-US",
        isMobile: engine !== firefox,
        hasTouch: true,
        viewport: { width: 360, height: 720 },
        colorScheme: "dark",
      });
      mobile.setDefaultTimeout(5000);
      await mobile.addInitScript(relayOnly);
      await mobile.goto(new URL("/share/", view).href);
      await mobile.getByText("Join a shared session").waitFor();
      const initialTone = await mobile.evaluate(() =>
        matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light");
      assert.equal(await mobile.locator("html").getAttribute("data-tone"), initialTone);
      await mobile.emulateMedia({colorScheme:"light"});
      await mobile.locator('html[data-tone="light"]').waitFor();
      await mobile.emulateMedia({colorScheme:"dark"});
      await mobile.locator('html[data-tone="dark"]').waitFor();
      await mobile.fill("#invite", view);
      await mobile.press("#invite", "Enter");
      await pair(mobile, view);
      await mobile.getByText("Relay · Read only").waitFor();
      await mobile.selectOption("#theme", "light");
      await mobile.selectOption("#lang", "zh");
      await mobile.click("#projects");
      await mobile.fill("#another", link);
      await mobile.press("#another", "Enter");
      await pair(mobile, link);
      await mobile.getByText("Relay · 可读写").waitFor();
      await mobile.reload();
      await mobile.getByText("Relay · 可读写").waitFor();
      assert.equal(
        await mobile.locator("html").getAttribute("data-tone"),
        "light",
      );
      await mobile.setViewportSize({ width: 320, height: 395 });
      await mobile.fill("#message", "很长的输入".repeat(90));
      await mobile.waitForFunction(() => document.body.offsetHeight === 395);
      const bounds = await mobile.evaluate(() => ({
        width:document.body.scrollWidth,
        bottom:document.querySelector("#send").getBoundingClientRect().bottom,
      }));
      assert.ok(bounds.width <= 320 && bounds.bottom <= 395, JSON.stringify(bounds));
      await mobile.fill("#message", "");
      await mobile.click("#projects");
      const closeBox = await mobile.locator("#dismiss").evaluate(el=>[el.offsetWidth,el.offsetHeight]);
      assert.deepEqual(closeBox, [44,44]);
      await mobile.locator(".pin").last().click();
      assert.equal(await mobile.locator(".pin").first().innerText(), "★");
      await mobile.fill("#filter", new URL(view).hash.slice(1, 7));
      assert.equal(await mobile.locator("#list .row").count(), 1);
      await mobile.locator("#list .row button:first-child").first().click();
      await mobile.getByText("Relay · 只读").waitFor();
      assert.ok(await mobile.locator("#message").isDisabled());
      const revoked = once(saved.child, "exit", {signal: AbortSignal.timeout(5000)});
      execFileSync(exe, ["share", "demo", "view", "--revoke"], { env, cwd });
      assert.deepEqual(await revoked, [0, null]);
      const log = readdirSync(cwd, {recursive:true}).find(p => p.endsWith("share-audit.jsonl"));
      assert.ok(log);
      const raw = readFileSync(resolve(cwd, log), "utf8");
      assert.doesNotMatch(raw, /demo\.txt|create a file|Scenic|answer-1|https?:|base64/);
      const records = raw.trim().split("\n").map(line => JSON.parse(line));
      for (const action of ["trust","untrust","submit","approve","answer","interrupt"])
        assert.ok(records.some(row => row.action === action &&
          ["accepted","revoked"].includes(row.result) && /^[a-f0-9]{20}$/.test(row.device)), action);
    } catch (error) {
      console.log(count, (await owner.locator("body").innerText()).slice(-900));
      throw error;
    }
  },
);
