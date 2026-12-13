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
let projects = [];
try {
  const saved = JSON.parse(sessionStorage.getItem("share.projects") || "[]");
  projects = saved.filter(
    (p) => validInvite(p?.url) && typeof p.name === "string" && typeof p.url === "string",
  );
} catch {}
export function saveProjects() {
  try {
    sessionStorage.setItem("share.projects", JSON.stringify(projects));
    return true;
  } catch { return false; }
}
// History may be restored across browser restarts. Store only a tab-local handle there.
function select(url) {
  let project = projects.find(p => p.url === url);
  if (url && !project) {
    project = { url, name: "" };
    projects.push(project);
  }
  if (project && !/^[a-f0-9-]{36}$/.test(project.id)) project.id = crypto.randomUUID();
  const saved = !project || saveProjects();
  history.replaceState(project && saved ? { projectId: project.id } : null, "", location.pathname);
  return saved;
}
const restored = history.state?.projectId && projects.find(p => p.id === history.state.projectId);
const candidate = location.hash ? location.href : restored?.url;
export const link = validInvite(candidate) ? candidate : location.origin + location.pathname;
select(validInvite(link) ? link : null);
export const project = projects.find(p => p.url === link);
export function projectMenu({ $, node, tr, hasDraft, draftKey }) {
  function switchProject(url) {
    if (hasDraft() && !confirm(tr("discard"))) return false;
    if (!select(url)) return false;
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
      forget.onclick = () => {
        if (p.url === link && !switchProject(null)) return;
        try { sessionStorage.removeItem(draftKey(p.url)); } catch {}
        projects = projects.filter((item) => item !== p);
        saveProjects();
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
