import {node} from "./render.mjs";
import {savedSuffix} from "./replay.mjs";
export function transcript({ main, older, tr, render, displayPhase, send, canControl, activeTurn }) {
  let before = null,
    historyId = 0,
    historyTimer,
    refreshNeeded = false,
    liveVersion = 0,
    requestedVersion = 0,
    loaded = false,
    busy = false;
  // Keep scroll geometry, not an entire offscreen DOM tree of tool details.
  const blocks = new WeakMap();
  const visiblePages = new IntersectionObserver((changes) => {
    for (const { target, isIntersecting } of changes) {
      if (!target.isConnected) continue;
      const block = blocks.get(target);
      if (!block) continue;
      if (!isIntersecting && target.childNodes.length) {
        if (target.contains(document.activeElement) ||
            document.getSelection()?.containsNode(target, true)) continue;
        block.expanded = Array.from(target.querySelectorAll("details"), d => d.open);
        target.style.height = target.getBoundingClientRect().height + "px";
        target.replaceChildren();
      } else if (isIntersecting && !target.childNodes.length) {
        const old = target.getBoundingClientRect();
        target.style.height = "";
        for (const item of block.items) render(target, item);
        target.querySelectorAll("details").forEach((d, i) => { d.open = !!block.expanded[i]; });
        if (old.bottom <= main.getBoundingClientRect().top)
          main.scrollTop += target.getBoundingClientRect().height - old.height;
      }
    }
  }, { root: main, rootMargin: "1200px 0px" });
  function observePage(page, items) {
    blocks.set(page, { items, expanded: [] });
    visiblePages.observe(page);
  }
  let livePage, liveItems, liveSize = 0;
  function sealLive() {
    observePage(livePage, liveItems);
    livePage = liveItems = null;
    liveSize = 0;
  }
  function appendLive(msg) {
    if (!canControl()) {
      render(main, msg);
      while (main.childNodes.length > 1000) main.firstChild.remove();
      return;
    }
    if(Number.isInteger(msg.finished)&&livePage){
      render(livePage,{finished:msg.finished});
      completedExtras.push(msg);
      sealLive();
      return;
    }
    if (!(msg.user || msg.output || msg.tool || msg.notice || msg.meter)) return;
    if (livePage && (liveItems.length >= 32 || liveSize >= 128 * 1024) &&
        !livePage.querySelector("details:not([data-done])")) sealLive();
    if (!livePage) {
      livePage = node("div", "", "history-page");
      livePage.dataset.live="1";
      liveItems = [];
      main.append(livePage);
    }
    liveSize += msg.output?.length ?? JSON.stringify(msg).length;
    render(livePage, msg);
    if (msg.output && liveItems.at(-1)?.output) liveItems.at(-1).output += msg.output;
    else liveItems.push(msg);
    if (msg.meter) completedExtras = [msg];
  }
  let recovery, completedExtras = [];
  function invalidateRequest() {
    clearTimeout(historyTimer);
    historyId++;
    busy = false;
    older.disabled = false;
    // A continuation token is pinned to the old head. Keep the rendered
    // anchor, not partially fetched pages, across disconnects or new turns.
    if (recovery) {
      recovery.cursor = null;
      recovery.collect = savedSuffix(recovery.id);
    }
  }
  function loadHistory() {
    if (!canControl() || busy) return;
    busy = true;
    older.disabled = true;
    requestedVersion = liveVersion;
    const id = ++historyId;
    historyTimer = setTimeout(() => historyPage({ historyId: id }), 32000);
    send({ historyId: id, before: refreshNeeded ? recovery?.cursor ?? null : before,
      ...(refreshNeeded && recovery ? {after: recovery.id} : {}) });
  }
  older.onclick = loadHistory;
  function recoverHistory(expired = false) {
    recovery = null;
    if (!expired) {
      for (let page = main.lastElementChild; page; page = page.previousElementSibling) {
        const id = blocks.get(page)?.items.at(-1)?.messageId;
        if (id) {
          recovery = { page, id, collect: savedSuffix(id), cursor: null };
          break;
        }
      }
    }
    refreshNeeded = true;
    clearTimeout(historyTimer);
    busy = false;
    older.disabled = false;
    older.dataset.t = "older";
    if (!canControl() || activeTurn()) return;
    loadHistory();
  }
  function historyPage(msg) {
    if (!busy || msg.historyId !== historyId) return;
    clearTimeout(historyTimer);
    busy = false;
    older.disabled = false;
    if (msg.expired) return recoverHistory(true);
    if (refreshNeeded && (activeTurn() || requestedVersion !== liveVersion)) {
      invalidateRequest();
      older.dataset.t = "older";
      older.hidden = false;
      return;
    }
    if (!msg.history) {
      older.hidden = false;
      older.dataset.t = "retry";
      older.textContent = tr("retry");
      return;
    }
    const height = main.scrollHeight;
    const follow = height - main.clientHeight - main.scrollTop < 30;
    let pages = [msg.history.items], merged = false;
    if (recovery) {
      const { page, collect } = recovery;
      const result = collect(msg.history);
      if (result.cursor) {
        recovery.cursor = result.cursor;
        return loadHistory();
      }
      ({pages, merged} = result);
      if (merged) {
        // Only replace the unsaved live suffix, preserving expanded older tools.
        while (page.nextSibling) {
          if (page.nextSibling.nodeType === Node.ELEMENT_NODE)
            visiblePages.unobserve(page.nextSibling);
          page.nextSibling.remove();
        }
      }
      recovery = null;
    }
    if (!merged) before = msg.history.next;
    older.hidden = !before;
    older.dataset.t = "older";
    older.textContent = tr("older");
    if (refreshNeeded) {
      livePage = liveItems = null;
      liveSize = 0;
      if (!merged) {
        visiblePages.disconnect();
        main.replaceChildren();
        loaded = false;
      }
    }
    if (refreshNeeded && completedExtras.length) {
      pages.push(completedExtras);
      completedExtras = [];
    }
    // History may arrive after live events even on the first connection.
    const prepend = !refreshNeeded;
    refreshNeeded = false;
    for (const items of pages) {
      const page = node("div", "", "history-page");
      for (const item of items) render(page, item);
      if (!page.hasChildNodes()) continue;
      if (prepend) main.prepend(page);
      else main.append(page);
      observePage(page, items);
    }
    displayPhase();
    if (!loaded || (merged && follow)) main.scrollTop = main.scrollHeight;
    else if (!merged) main.scrollTop += main.scrollHeight - height;
    loaded = true;
  }

  return {
    reset: invalidateRequest,
    ready() { if (!loaded || refreshNeeded) loadHistory(); else older.hidden = !before; },
    resume() { if (refreshNeeded && !activeTurn() && !busy && older.dataset.t !== "retry") loadHistory(); },
    historyPage,
    receive(msg) {
    const tail =
      main.scrollHeight - main.clientHeight - main.scrollTop < 30;
    appendLive(msg);
    if (msg.user || msg.output || msg.tool) liveVersion++;
    if (canControl() && (msg.gap || msg.finished === 0 || (refreshNeeded && Number.isInteger(msg.finished))))
      recoverHistory();
    if (main.hidden) displayPhase();
    if (tail) main.scrollTop = main.scrollHeight;
    },
  };
}
