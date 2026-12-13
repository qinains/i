import { connect } from "./wire.mjs";
import {validInvite, link, project, projectMenu, saveProjects, storedKey} from "./projects.mjs";
import {node, renderer} from "./render.mjs";
import {transcript} from "./history.mjs";
import {composer,terminalPanel} from "./input.mjs";
import {words,goalLabel,contextLabel,inspection} from "./labels.mjs";
const main = document.querySelector("main"),
  label = document.querySelector("small");
const $ = (s) => document.querySelector(s),
  input = $("#message"),
  button = $("#send"),
  stop = $("#stop"),
  gate = $("#gate"),
  older = $("#older"),
  image = $("#image"),
  attach = $("#attach");
const lang = $("#lang"),
  theme = $("#theme"),
  systemDark = matchMedia("(prefers-color-scheme: dark)"),
  hero = $("#hero"),
  invite = $("#invite");
function pref(key, fallback) {
  try {
    return localStorage.getItem("share." + key) || fallback;
  } catch {
    return fallback;
  }
}
lang.value = pref("lang", navigator.language.startsWith("zh") ? "zh" : "en");
theme.value = pref("theme", "auto");
const tr = (k) =>
  Object.hasOwn(words, k) ? words[k][lang.value === "en" ? 1 : 0] : k;
let phase = new URL(link).hash ? "connecting" : "home",
  pairCode = "",
  transport = "",
  permission = "view",
  dimensions = "";
function notice(s) {
  const m = /^#(\d+) (running|finished|stopped|interrupted)$/.exec(s);
  if (m) return "#" + m[1] + " " + tr(m[2]);
  if (/^Queued #\d+$/.test(s)) return tr("Queued") + s.slice(6);
  if (s.startsWith("Tool: ")) return tr("Tool") + s.slice(4);
  return tr(s);
}
function displayPhase(next = phase) {
  phase = next;
  const online = phase === "ready",
    home = phase === "home" || phase === "closed" || phase === "versionMismatch",
    empty = phase === "pairing" || !main.childNodes.length;
  label.classList.toggle("online", online);
  label.hidden = empty && !online;
  label.textContent = online
    ? transport + " · " + tr(permission)
    : empty
      ? ""
      : tr(phase);
  hero.hidden = !empty;
  main.hidden = empty;
  $("#hero .join").hidden = !home;
  $("footer").hidden = home && empty;
  $("h1").textContent = empty ? tr(phase) : "";
  $("#subtitle").textContent = phase === "pairing" ? "/share trust " + pairCode : tr(
    home
      ? phase === "home"
        ? "intro"
        : phase === "versionMismatch" ? "updateShare" : "reopen"
      : online && permission !== "view"
        ? "start"
        : "watch",
  );
  input.placeholder = tr(online && permission === "view" ? "view" : "message");
  $("#hint").hidden = !online || permission === "view";
}
function appearance() {
  document.documentElement.dataset.tone =
    theme.value === "auto"
      ? systemDark.matches
        ? "dark"
        : "light"
      : theme.value;
}
const {projectList, switchProject}=projectMenu({$, node, tr,
  hasDraft:()=>input.value || png || draft || outbox.size, draftKey:url=>draftKey(url)});
const model = $("#model"),
  catalog = $("#catalog");
let catalogTimeout,
  available,
  loading = false;
function modelWarning() {
  const id = model.value || available?.current;
  const selected = available?.caps?.[id];
  if (selected?.incompatible) return "incompatible";
  if (png && selected?.supports_vision === false) return "noVision";
  if (!selected?.context_window) return "unknownWindow";
  if (
    selected.context_window <
    available?.caps?.[available.current]?.context_window
  )
    return "smaller";
  return "";
}
function renderModels() {
  const note = $("#models span");
  model.setAttribute("aria-label", tr("models"));
  catalog.disabled = loading;
  catalog.textContent = tr(
    loading ? "loading" : available ? "refresh" : "models",
  );
  note.textContent =
    available === null
      ? tr("unavailable")
      : available?.models.length === 0
        ? tr("oneModel")
        : "";
  model.disabled = loading;
  model.hidden = !available && !project?.model;
  if (!available && !project?.model) {
    model.replaceChildren();
    return;
  }
  model.replaceChildren(
    new Option(
      tr("defaultModel") +
        (available?.current ? " · " + available.current : ""),
      "",
    ),
  );
  for (const id of available?.models ?? [])
    if (id !== available.current) {
      const info = available.caps?.[id];
      const label = [
        id,
        info?.context_window?.toLocaleString(lang.value),
        Number.isSafeInteger(info?.prior_input_percent) ? tr("priorInput") + " " + info.prior_input_percent + "%" : null,
        info?.incompatible ? tr("incompatible") : null,
      ]
        .filter(Boolean)
        .join(" · ");
      const option = new Option(label, id);
      option.disabled = !!info?.incompatible;
      model.add(option);
    }
  model.value = project?.model || "";
  if (model.selectedIndex < 0) {
    model.add(
      new Option(
        project.model + " · " + tr("unavailable"),
        project.model,
        true,
        true,
      ),
    );
    model.lastElementChild.disabled = true;
  }
  if (available && model.value) note.textContent = tr(modelWarning());
}
function fetchModels() {
  if (!loading && !input.disabled) {
    loading = true;
    renderModels();
    clearTimeout(catalogTimeout);
    catalogTimeout = setTimeout(() => {
      loading = false;
      available = null;
      renderModels();
    }, 32000);
    session.broadcast({ models: true });
  }
}
catalog.onclick = fetchModels;
model.onchange = () => {
  if (project) {
    project.model = model.value;
    saveProjects();
    renderModels();
  }
};
function translate() {
  projectList();
  document.documentElement.lang = lang.value === "en" ? "en" : "zh-CN";
  for (const el of document.querySelectorAll("[data-t]"))
    el.textContent = tr(el.dataset.t);
  for (const el of [lang, theme])
    el.previousElementSibling.textContent =
      el.selectedOptions[0]?.textContent || "";
  for (const el of [input, button, attach, theme, invite])
    el.setAttribute("aria-label", tr(el.id));
  invite.placeholder = tr("invite");
  invite.setCustomValidity("");
  if (dimensions)
    image.textContent = tr("image") + " " + dimensions + " × " + tr("remove");
  const detail = $("section input");
  if (detail) {
    detail.placeholder = tr("detail");
    detail.setCustomValidity("");
  }
  for (const el of main.querySelectorAll(".notice"))
    el.textContent = "· " + notice(el.dataset.notice);
  displayPhase();
  appearance();
  renderModels();
}
for (const el of [lang, theme])
  el.onchange = () => {
    try {
      localStorage.setItem("share." + el.id, el.value);
    } catch {}
    translate();
  };
systemDark.addEventListener("change", appearance);
for (const field of [invite, $("#another")]) {
  const join = field.nextElementSibling;
  field.oninput = () => field.setCustomValidity("");
  join.onclick = () => {
    const url = field.value.trim();
    if (!validInvite(url)) {
      field.setCustomValidity(tr("invalid"));
      field.reportValidity();
      return;
    }
    field.value = "";
    switchProject(url);
  };
  field.onkeydown = (e) => {
    if (e.key === "Enter" && !e.isComposing) join.click();
  };
}
function viewport() {
  const v = window.visualViewport;
  if (!v || v.scale !== 1) return;
  const tail = main.scrollHeight - main.clientHeight - main.scrollTop < 30;
  document.body.style.height = v.height + "px";
  document.body.style.transform = "translateY(" + v.offsetTop + "px)";
  if (tail) main.scrollTop = main.scrollHeight;
}
window.visualViewport?.addEventListener("resize", viewport);
window.visualViewport?.addEventListener("scroll", viewport);
input.oninput = () => {
  input.style.height = "auto";
  input.style.height = input.scrollHeight + "px";
};
viewport();
let control = false,
  turn,
  gateId,
  png;
let heartbeatTimer;
function scheduleHeartbeat() {
  clearTimeout(heartbeatTimer);
  if (!control) return;
  // Only a controller maintains the host's eight-second approval lease.
  const delay = permission === "control" || turn ? 3500 : 60000;
  heartbeatTimer = setTimeout(refreshControl, delay);
}
function refreshControl() {
  if (!control) return;
  scheduleHeartbeat();
  session.broadcast({ control: true });
}
function reset() {
  terminal.reset();
  clearTimeout(heartbeatTimer);
  for (const resolve of imageReads.values()) resolve(null);
  timeline.reset();
  $("#models").hidden = true;
  loading = false;
  control = false;
  turn = gateId = null;
  delete main.dataset.phase;
  delete main.dataset.queued;
  stop.hidden = gate.hidden = older.hidden = attach.hidden = true;
}
const originalTitle = document.title;
function signal(key) {
  if (document.hidden) document.title = tr(key) + " · " + originalTitle;
}
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) {
    document.title = originalTitle;
    refreshControl();
  }
  else if (gateId) signal("gate");
  else if (pendingId) signal("needsReply");
});
function state(data) {
  if (!control) return;
  if (!data) {
    reset();
    input.disabled = button.disabled = true;
    displayPhase("unsupported");
    return;
  }
  const wasRunning = Boolean(turn);
  turn = data.turn;
  if (permission === "write" && wasRunning !== Boolean(turn)) scheduleHeartbeat();
  main.dataset.phase = data.phase ?? (turn ? "running" : "idle");
  if (data.queued != null) main.dataset.queued = String(data.queued);
  stop.hidden = !turn;
  const g = permission === "control" ? data.gate : null;
  if (gateId !== g?.id) {
    gateId = g?.id;
    if (gateId) signal("gate");
    gate.hidden = !g;
    gate.querySelector("pre").textContent = g?.description ?? "";
    for (const b of gate.querySelectorAll("button")) b.disabled = false;
  }
}
stop.onclick = () => {
  if (control && turn && confirm(tr("confirm")))
    session.broadcast({ stopTurn: turn });
};
for (const b of gate.querySelectorAll("button"))
  b.onclick = () => {
    if (permission !== "control" || !control || !gateId) return;
    for (const x of gate.querySelectorAll("button")) x.disabled = true;
    session.broadcast({ gate: gateId, allow: b.id === "allow" });
  };
const canControl=()=>control, send=msg=>session.broadcast(msg);
const terminal = terminalPanel({$,send,tr});
const {render, imageReads}=renderer({tr, notice, canControl,send});
const timeline=transcript({main,older,tr,render,displayPhase,send,canControl,activeTurn:()=>turn});
const {restorePreview}=composer({$,input,button,image,attach,renderModels,tr,state:{
  get control(){return control;},
  get png(){return png;},set png(value){png=value;},
  get dimensions(){return dimensions;},set dimensions(value){dimensions=value;},
}});
const panel = document.querySelector("section");
let pendingId,
  draft = "";
function hideQuestion() {
  panel.hidden = true;
  panel.replaceChildren();
}
function showQuestion(q) {
  hideQuestion();
  if (pendingId !== q?.id) draft = "";
  pendingId = q?.id;
  if (control && turn) main.dataset.phase = pendingId ? "question" : "running";
  if (pendingId) signal("needsReply");
  if (!q) return;
  panel.hidden = false;
  const prompt = document.createElement("strong");
  prompt.textContent = "? " + q.spec.question;
  panel.append(prompt);
  const detail = document.createElement("input");
  detail.placeholder = tr("detail");
  detail.value = draft;
  detail.oninput = () => {
    draft = detail.value;
    detail.setCustomValidity("");
  };
  function answer(key) {
    if (input.disabled || pendingId !== q.id) return;
    const text = key
      ? key + (draft.trim() ? "：" + draft.trim() : "")
      : draft.trim();
    if (!text || new TextEncoder().encode(text).length > 2048) {
      detail.setCustomValidity(tr("size"));
      detail.reportValidity();
      return;
    }
    session.broadcast({
      questionId: q.id,
      text: key ? text : "/answer " + text,
    });
  }
  for (const [index, label] of (q.spec.options ?? []).entries()) {
    const option = document.createElement("button"),
      key = String.fromCharCode(65 + index);
    option.textContent = key + ". " + label;
    option.disabled = input.disabled;
    option.onclick = () => answer(key);
    panel.append(option);
  }
  if (input.disabled) return;
  const submit = document.createElement("button");
  submit.dataset.t = "answer";
  submit.textContent = tr("answer");
  submit.onclick = () => answer();
  detail.onkeydown = (e) => {
    if (e.key === "Enter" && !e.isComposing) answer();
  };
  panel.append(detail, submit);
}
let session, restored;
const outbox = new Map();
const draftKey = url => "share.outbox." + new URL(url).hash.split(".")[0];
function saveOutbox() {
  try {
    const key = draftKey(link);
    if (!outbox.size) sessionStorage.removeItem(key);
    else sessionStorage.setItem(key, JSON.stringify(Array.from(outbox.values(),
      ({payload, dimensions}) => ({payload, dimensions}))));
  } catch {
    // Storage can be full or disabled. Keep the live in-memory drafts.
    try { sessionStorage.removeItem(draftKey(link)); } catch {}
  }
}
if (validInvite(link)) {
  try {
    for (const {payload, dimensions} of JSON.parse(sessionStorage.getItem(draftKey(link)) || "[]").slice(0,8)) {
      if (typeof payload?.text !== "string" || !/^[a-f0-9-]{36}$/.test(payload.submissionId)) continue;
      outbox.set(payload.submissionId, {payload, dimensions});
    }
  } catch {}
}
function offerDraft(id, rejected = false) {
  const item = outbox.get(id);
  if (!item || item.button) return;
  clearTimeout(item.timer);
  const el = node("button", tr(rejected ? "rejectedDraft" : "unconfirmed") + " · " + item.payload.text.slice(0, 28));
  el.type = "button";
  item.button = el;
  el.onclick = () => {
    if ((input.value || png) && !confirm(tr("discard"))) return;
    restored = item.payload;
    input.value = restored.text;
    png = restored.png;
    restorePreview(png);
    dimensions = item.dimensions;
    image.hidden = !png;
    if (png) image.textContent = tr("image") + " " + dimensions + " × " + tr("remove");
    input.oninput();
    renderModels();
    input.focus();
    outbox.delete(id);
    saveOutbox();
    el.remove();
  };
  let drafts = $("#drafts");
  if (!drafts) {
    drafts = document.createElement("div");
    drafts.id = "drafts";
    $("#models").before(drafts);
  }
  drafts.append(el);
}
function disconnected() {
  for (const id of outbox.keys()) offerDraft(id);
}
translate();
function closed(reason = "closed") {
  disconnected();
  reset();
  hideQuestion();
  displayPhase(reason);
  input.disabled = button.disabled = true;
}
let pageKey;
function deviceKey(room) {
  const generate = () => crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
  return pageKey ??= storedKey(room, generate).catch(generate);
}
if (new URL(link).hash)
  try {
    session = await connect({
      link,
      deviceKey,
      pairing(code) {
        pairCode = code;
        displayPhase("pairing");
      },
      keepAlive: true,
      rtc: (iceServers) => new RTCPeerConnection({ iceServers }),
      closed,
      incompatible() {
        closed("versionMismatch");
      },
      offline() {
        disconnected();
        reset();
        hideQuestion();
        displayPhase("offline");
        input.disabled = button.disabled = true;
      },
      quality(ms) {
        transport = ms == null ? "P2P" : "P2P " + ms + " ms";
        displayPhase();
      },
      status(path, mode) {
        if (permission !== mode || !control) terminal.reset(mode === "control");
        control = mode === "control" || mode === "write";
        transport = path;
        permission = mode;
        displayPhase("ready");
        input.disabled = button.disabled = !control;
        if (!input.disabled) for (const id of outbox.keys()) {
          offerDraft(id);
          session.broadcast({ lookup: id });
        }
        attach.hidden = !control;
        $("#models").hidden = input.disabled;
        if (project?.model && !input.disabled) fetchModels();
        if (control) {
          refreshControl();
          timeline.ready();
        }
      },
      receive(msg) {
        if ("goalStatus" in msg || "contextStatus" in msg) {
          if (permission==="control") timeline.receive({notice:"goalStatus" in msg
            ? goalLabel(msg.goalStatus,tr) : contextLabel(msg.contextStatus,tr)});
          return;
        }
        if ("terminalId" in msg) return terminal.receive(msg);
        if (typeof msg.lifecycle === "string") {
          main.dataset.lifecycle = msg.lifecycle;
          return;
        }
        if (msg.refreshControl && control) return session.broadcast({ control: true });
        if (msg.submissionId) {
          const item = outbox.get(msg.submissionId);
          if (msg.accepted) {
            clearTimeout(item?.timer);
            item?.button?.remove();
            outbox.delete(msg.submissionId);
            saveOutbox();
          } else offerDraft(msg.submissionId, true);
        }
        if ("catalog" in msg) {
          loading = false;
          clearTimeout(catalogTimeout);
          available = msg.catalog;
          renderModels();
          return;
        }
        if ("control" in msg) {
          state(msg.control);
          timeline.resume();
          return;
        }
        if ("turn" in msg) state({ turn: msg.turn });
        if (Number.isInteger(msg.finished)) signal(msg.finished === 0 ? "Finished" : "Task stopped");
        if ("imageId" in msg) return imageReads.get(msg.imageId)?.(msg.chunk);
        if ("history" in msg) return timeline.historyPage(msg);
        if ("question" in msg) return showQuestion(msg.question);
        timeline.receive(msg);
      },
    });
    document.querySelector("form").onsubmit = (e) => {
      e.preventDefault();
      if (loading) return;
      const query=inspection(input.value);
      if (query!==null) {
        if (permission==="control" && !png && query) {
          session.broadcast(query);
          input.value="";
          input.oninput();
        } else timeline.receive({notice:tr("hostCommand")});
        return;
      }
      const warning = modelWarning();
      if (["incompatible", "noVision"].includes(warning)) {
        alert(tr(warning));
        return;
      }
      if (model.value && !available?.models.includes(model.value)) {
        alert(tr("unavailable"));
        return;
      }
      if (!input.disabled && !button.disabled && (input.value.trim() || png)) {
        if (outbox.size >= 8) return alert(tr("pendingLimit"));
        const payload = {
          text: input.value.trim() ? input.value : tr("caption"),
          ...(png && control ? { png } : {}),
          ...(model.value ? { model: model.value } : {}),
        };
        const id = restored && restored.text === payload.text &&
          restored.png === payload.png && restored.model === payload.model
          ? restored.submissionId : crypto.randomUUID();
        payload.submissionId = id;
        outbox.set(id, { payload, dimensions, timer: setTimeout(() => offerDraft(id), 15000) });
        saveOutbox();
        restored = null;
        session.broadcast(payload);
        image.onclick();
        input.value = "";
        input.oninput();
        input.focus();
      }
    };
  } catch {
    closed();
  }
