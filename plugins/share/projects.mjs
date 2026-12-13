export function validInvite(value) {
  try {
    const u = new URL(value);
    return (
      u.origin === location.origin &&
      (u.protocol === "https:" || (u.protocol === "http:" && ["localhost", "127.0.0.1"].includes(u.hostname))) &&
      !u.username &&
      !u.password &&
      !u.search &&
      ["/", "/share/"].includes(u.pathname) &&
      u.pathname === location.pathname &&
      /^#[a-f0-9-]{36}\.[\w-]{43}$/.test(u.hash)
    );
  } catch {
    return false;
  }
}
// Read and insert in one transaction so concurrent tabs cannot rotate each other's key.
export async function storedKey(id, generate) {
  const candidate = await generate();
  return new Promise((resolve, reject) => {
    const request = indexedDB.open("i-share-devices", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("keys");
    request.onerror = () => reject(request.error);
    request.onsuccess = () => {
      const db = request.result;
      const tx = db.transaction("keys", "readwrite");
      const keys = tx.objectStore("keys"), get = keys.get(id);
      get.onsuccess = () => { if (!get.result) keys.add(candidate, id); };
      tx.oncomplete = () => resolve(get.result || candidate);
      tx.onabort = () => reject(tx.error);
      db.close();
    };
  });
}
const path = location.pathname, incoming = location.hash ? location.href : null;
const selected = history.state?.projectId;
if (incoming) history.replaceState(null, "", path);
window.addEventListener("hashchange", () => {
  if (validInvite(location.href)) location.reload();
  else history.replaceState(history.state, "", path);
});
const vault = await storedKey("invite-v1", () => crypto.subtle.generateKey(
  { name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"],
)).catch(() => null);
const utf = new TextEncoder();
function params(id, iv) {
  return { name: "AES-GCM", iv, additionalData: utf.encode(path + ":" + id) };
}
async function seal(id, url) {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const bytes = await crypto.subtle.encrypt(params(id, iv), vault, utf.encode(url));
  return btoa(String.fromCharCode(...iv, ...new Uint8Array(bytes)));
}
let projects = [];
try {
  const saved = JSON.parse(sessionStorage.getItem("share.projects") || "[]");
  if (Array.isArray(saved)) for (const p of saved) {
    try {
      if (!/^[a-f0-9-]{36}$/.test(p?.id) || typeof p.name !== "string") continue;
      let url;
      if (typeof p.sealed === "string" && p.sealed.length < 4096) {
        const bytes = Uint8Array.from(atob(p.sealed), c => c.charCodeAt(0));
        url = new TextDecoder().decode(await crypto.subtle.decrypt(
          params(p.id, bytes.slice(0, 12)), vault, bytes.slice(12),
        ));
      } else if (vault && validInvite(p.url)) {
        url = p.url;
        p.sealed = await seal(p.id, url);
      }
      if (validInvite(url)) projects.push({ ...p, url });
    } catch { /* Discard an unreadable entry without losing the other projects. */ }
  }
} catch {}
export function saveProjects() {
  try {
    sessionStorage.setItem("share.projects", JSON.stringify(projects
      .filter(p => p.sealed)
      .map(({ id, sealed, name, model, pin }) => ({ id, sealed, name, model, pin }))));
    return true;
  } catch { return false; }
}
// History may be restored across browser restarts. Store only a tab-local handle there.
async function select(url) {
  let project = projects.find(p => p.url === url);
  if (url && !project) {
    const id = crypto.randomUUID();
    project = { url, name: "", id, sealed: await seal(id, url).catch(() => null) };
    projects.push(project);
  }
  const saved = saveProjects() && (!project || !!project.sealed);
  history.replaceState(project && saved ? { projectId: project.id } : null, "", location.pathname);
  return saved;
}
const restored = selected && projects.find(p => p.id === selected);
const candidate = incoming || restored?.url;
export const link = validInvite(candidate) ? candidate : location.origin + location.pathname;
await select(validInvite(link) ? link : null);
export const project = projects.find(p => p.url === link);
export function projectMenu({ $, node, tr, hasDraft, draftKey }) {
  async function switchProject(url) {
    if (hasDraft() && !confirm(tr("discard"))) return false;
    if (!await select(url)) {
      if (url) alert(tr("storageUnavailable"));
      return false;
    }
    location.reload();
    return true;
  }
  function projectList() {
    const list = $("#list");
    list.replaceChildren();
    $("#projects span").textContent = tr("projects");
    $("#dismiss").setAttribute("aria-label", tr("close"));
    $("#another").placeholder = tr("invite");
    $("#another").setAttribute("aria-label", tr("invite"));
    $("#filter").placeholder = tr("search");
    $("#filter").setAttribute("aria-label", tr("search"));
    const filter = $("#filter").value.trim().toLowerCase();
    for (const p of [...projects].sort(
      (a, b) => Number(!!b.pin) - Number(!!a.pin),
    )) {
      const row = node("div", "", "row"),
        name = p.name || tr("project") + " " + new URL(p.url).hash.slice(1, 7);
      const open = node("button", name),
        rename = node("button", tr("rename")),
        forget = node("button", tr("forget"));
      if (p.url === link) {
        open.setAttribute("aria-current", "true");
        $("#projects span").textContent = name;
      }
      open.onclick = () =>
        p.url === link ? $("dialog").close() : switchProject(p.url);
      rename.onclick = () => {
        const v = prompt(tr("rename"), name);
        if (v === null) return;
        p.name = v.trim().slice(0, 48);
        saveProjects();
        projectList();
      };
      forget.onclick = async () => {
        if (p.url === link && hasDraft() && !confirm(tr("discard"))) return;
        try { sessionStorage.removeItem(draftKey(p.url)); } catch {}
        projects = projects.filter((item) => item !== p);
        saveProjects();
        if (p.url === link) {
          await select(null);
          location.reload();
          return;
        }
        projectList();
      };
      if (!name.toLowerCase().includes(filter)) continue;
      const pin = node("button", p.pin ? "★" : "☆", "pin");
      pin.title = tr(p.pin ? "unpin" : "pin");
      pin.setAttribute("aria-label", pin.title);
      pin.onclick = () => {
        p.pin = !p.pin;
        saveProjects();
        projectList();
      };
      row.append(open, pin, rename, forget);
      list.append(row);
    }
    if (!list.childNodes.length && filter) list.append(node("p", tr("none")));
  }
  $("#filter").oninput = projectList;
  $("#projects").onclick = () => {
    $("#filter").value = "";
    projectList();
    $("dialog").showModal();
  };
  $("#dismiss").onclick = () => $("dialog").close();
  return { projectList, switchProject };
}
