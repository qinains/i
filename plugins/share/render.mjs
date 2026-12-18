import { markdown, replyView, visibleReply } from "./markdown.mjs";

import {node,toolEntry,toolGroup,toolGroupTitle,renderDiff,toolArguments,toolResult} from './chat-ui.mjs';
export {node};
export function renderer({ tr, notice, canControl, send }) {
  const replies = new WeakMap();
  function appendTool(target,box) {
    const last=target.lastElementChild;
    if(last?.dataset.step!==box.dataset.step){target.append(box);return;}
    if(last?.matches('details.tool-group') && last.lastElementChild.childElementCount<32){
      last.lastElementChild.append(box);
    }else if(last?.matches('details[data-id]')){
      const {group,contents}=toolGroup();
      // Only child disclosures own pending result IDs and block page sealing.
      group.dataset.done='1';
      if(box.dataset.step)group.dataset.step=box.dataset.step;
      group.open=last.open || last.contains(document.activeElement);
      target.append(group);
      contents.append(last,box);
    }else target.append(box);
  }
  function tool(target, t) {
    const id = String(t.id);
    let box;
    if (t.type === "tool_result") {
      box = Array.from(target.querySelectorAll("details")).findLast(
        (el) => el.dataset.id === id && !el.dataset.done,
      );
    }
    if (!box) {
      box = toolEntry(t.name || tr("result"));
      box.dataset.id = id;
      if(Number.isSafeInteger(t.step))box.dataset.step=String(t.step);
      if (!t.name) box.firstChild.dataset.t = "result";
      appendTool(target,box);
    }
    if (t.type === "tool") {
      let args = t.arguments;
      if (typeof args === "string")
        try {
          args = JSON.parse(args);
        } catch {}
      const description=t.name==="shell" && typeof args?.description==="string"
        ? args.description.trim().replace(/\s+/gu," ").slice(0,120) : "";
      box.firstChild.textContent = [t.name, description || args?.command || args?.path]
        .filter(Boolean)
        .join(" · ");
      toolArguments(box,t.name,args);
    } else {
      box.dataset.done = "1";
      const d = t.display?.diff;
      if (d) box.append(renderDiff(d,tr));
      const output=String(t.display?.output ?? t.text ?? "");
      const failed=Boolean(t.display?.failed||t.failed||output.startsWith("ERROR:"));
      toolResult(box,output,{...t.display,failed},tr);
      if (t.display?.truncated) box.append("…");
      if (failed) box.dataset.failed='1';
    }
    const group=box.closest('details.tool-group');
    if(group){
      const entries=group.lastElementChild;
      const failed=entries.querySelectorAll('details[data-failed]').length;
      const suffix=failed?' · ⚠ '+failed:'';
      group.firstElementChild.textContent=toolGroupTitle(entries.childElementCount,entries.lastElementChild.firstElementChild.textContent.slice(0,160))+suffix;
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
      const previous = !msg.messageId && replies.get(target.lastChild);
      if (previous) {
        previous.text += msg.output;
        if (target.lastChild.hidden && visibleReply(previous.text)) target.lastChild.hidden = false;
        if (!previous.pending) {
          previous.pending = requestAnimationFrame(() => {
            previous.pending = 0;
            previous.body.replaceChildren(markdown(previous.text));
          });
        }
        return;
      }
      const box = node("div", "", "reply");
      box.hidden = !visibleReply(msg.output);
      const reply = replyView(String(msg.output), {
        buttonClass: "copy-raw",
        label(button, state) {
          button.dataset.t = {copy:"copyRaw",done:"copiedRaw",error:"copyFailed"}[state];
          button.textContent = tr(button.dataset.t);
        },
      });
      if (!msg.messageId) replies.set(box, reply);
      box.append(reply.body, reply.copy);
      target.append(box);
    }
  }
  return { render, imageReads, clearImages };
}
