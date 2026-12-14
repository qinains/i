export function node(tag, text, cls) {
  const el = document.createElement(tag);
  el.textContent = text;
  if (cls) el.className = cls;
  return el;
}
export function renderer({ tr, notice, canControl, send }) {
  function tool(target, t) {
    const id = String(t.id);
    let box;
    if (t.type === "tool_result") {
      box = Array.from(target.querySelectorAll("details")).findLast(
        (el) => el.dataset.id === id && !el.dataset.done,
      );
    }
    if (!box) {
      box = node("details", "");
      box.dataset.id = id;
      const summary = node("summary", t.name || tr("result"));
      if (!t.name) summary.dataset.t = "result";
      box.append(summary);
      target.append(box);
    }
    if (t.type === "tool") {
      let args = t.arguments;
      if (typeof args === "string")
        try {
          args = JSON.parse(args);
        } catch {}
      box.firstChild.textContent = [t.name, args?.command || args?.path]
        .filter(Boolean)
        .join(" · ");
      box.append(node("pre", JSON.stringify(args, null, 2)));
    } else {
      box.dataset.done = "1";
      const d = t.display?.diff;
      if (d) {
        box.append(node("strong", d.path));
        for (const r of d.rows ?? [])
          box.append(
            node(
              "div",
              r.kind === "gap"
                ? "…"
                : (r.old ?? "") +
                    "\t" +
                    (r.new ?? "") +
                    "\t" +
                    (r.kind === "add"
                      ? "+ "
                      : r.kind === "remove"
                        ? "- "
                        : "  ") +
                    (r.text ?? ""),
              r.kind,
            ),
          );
        if (d.truncated || d.omitted) box.append("…");
      }
      box.append(node("pre", t.display?.output ?? t.text ?? ""));
      if (t.display?.truncated) box.append("…");
    }
  }
  const imageReads = new Map();
  const cache = new Map(), pending = new Map();
  let used = 0, epoch = 0;
  function clearImages() {
    epoch++;
    cache.clear();
    pending.clear();
    used = 0;
  }
  let imageId = 0;
  async function readImage(hash, original, el) {
    const key = hash + ":" + original, current = epoch;
    if (!canControl()) throw Error("Image unavailable");
    if (cache.has(key)) {
      const blob = cache.get(key);
      cache.delete(key);
      cache.set(key, blob);
      return createImageBitmap(blob);
    }
    if (!pending.has(key)) pending.set(key, fetchImage(hash, original, el).then(blob => {
      if (current !== epoch) throw Error("Disconnected");
      if (blob.size <= 8388608) {
        while (used + blob.size > 8388608 || cache.size >= 32) {
          const oldest = cache.keys().next().value;
          used -= cache.get(oldest).size;
          cache.delete(oldest);
        }
        cache.set(key, blob);
        used += blob.size;
      }
      return blob;
    }).finally(() => { if (current === epoch) pending.delete(key); }));
    return createImageBitmap(await pending.get(key));
  }
  async function fetchImage(hash, original, el) {
    const parts = [];
    let offset = 0;
    while (canControl() && el.isConnected && offset < 12 * 1024 * 1024) {
      const id = ++imageId;
      const chunk = await new Promise(resolve => {
        const t = setTimeout(() => { imageReads.delete(id); resolve(null); }, 32000);
        imageReads.set(id, value => { clearTimeout(t); imageReads.delete(id); resolve(value); });
        send({ imageId: id, hash, original, offset });
      });
      if (!chunk?.data) break;
      parts.push(Uint8Array.from(atob(chunk.data), c => c.charCodeAt(0)));
      if (!chunk.more) return new Blob(parts);
      offset += chunk.data.length;
    }
    throw Error("Image unavailable");
  }
  function savedImage(target, hash, index) {
    const canvas = node("canvas"), button = node("button");
    let stage = 0;
    const label = () => tr(["thumb","full","hideImage"][stage]) + " #" + (index + 1);
    button.textContent = label();
    canvas.hidden = true;
    canvas.style.maxWidth = "100%";
    button.onclick = async () => {
      if (stage === 2) {
        canvas.hidden = true;
        canvas.width = 0;
        stage = 0;
        button.textContent = label();
        return;
      }
      button.disabled = true;
      try {
        const bitmap = await readImage(hash, stage === 1, button);
        try {
          if (!canControl() || !button.isConnected) return;
          canvas.width = bitmap.width;
          canvas.height = bitmap.height;
          canvas.getContext("2d").drawImage(bitmap, 0, 0);
          canvas.hidden = false;
          stage++;
          button.textContent = label();
        } finally { bitmap.close(); }
      } catch { button.textContent = tr("retry"); }
      finally { button.disabled = false; }
    };
    target.append(button, canvas);
  }
  function render(target, msg) {
    if (msg.meter) {
      const m = msg.meter;
      const stats = (m.slots ?? []).map(({ label, bps, paired, responses }) => {
        const name = label.toLowerCase() === "cache" ? tr("cache") : label;
        const hit = bps == null ? "—" : (bps / 100).toFixed(1) + "%";
        return name + " " + hit + (paired < responses ? " (" + paired + "/" + responses + ")" : "");
      }).join(" · ") || tr("cache") + " —";
      const price = m.estimated_usd == null ? "—" : "$" + m.estimated_usd.toFixed(4);
      const coverage = m.priced_responses < m.requests ? " (" + m.priced_responses + "/" + m.requests + ")" : "";
      target.append(node("div", m.elapsed_seconds + "s · " + tr("requests") + " " + m.requests +
        " · " + stats + " · " + tr("estimate") + " " + price + coverage, "meter"));
    } else if (msg.tool) tool(target, msg.tool);
    else if (msg.user) {
      target.append(node("div", msg.user, "user"));
      if (canControl()) msg.images?.forEach((hash, i) => savedImage(target, hash, i));
    }
    else if (msg.notice) {
      if (msg.nickname) target.append(node("bdi", msg.nickname, "sender"));
      const el = node("div", "· " + notice(msg.notice), "notice");
      el.dataset.notice = msg.notice;
      target.append(el);
    } else if (msg.output) {
      if (target.lastChild?.nodeType === Node.TEXT_NODE)
        target.lastChild.appendData(String(msg.output));
      else target.append(String(msg.output));
    }
  }
  return { render, imageReads, clearImages };
}
