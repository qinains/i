// Only trim within a host-authorized, redacted checkpoint page. The anchor
// cannot select a session or authorize a read. Misses retain the normal cursor.
export function savedDelta(page, after) {
  if (typeof after !== "string" || !after.length || after.length > 256) return page;
  const index = page.items.findIndex(item => item.messageId === after);
  if (index < 0) return page;
  return { type: "history", after, items: page.items.slice(index + 1), next: null };
}

// Snapshot cursors run backwards; consumers need the recovered suffix in order.
// Discard this accumulator on disconnect rather than mixing snapshot generations.
export function savedSuffix(id) {
  const pending = [], cursors = new Set(), seen = new Set();
  function finish(merged) {
    // Pages arrive newest first. Keep the newest copy at overlapping boundaries.
    return {pages: pending.reverse(), merged};
  }
  return ({items, next, after}) => {
    const match = items.findLastIndex(item => item.messageId === id);
    pending.push(items.slice(match + 1).filter(({messageId}) => {
      if (!messageId) return true;
      if (seen.has(messageId)) return false;
      seen.add(messageId);
      return true;
    }));
    if (match >= 0 || (after === id && typeof id === "string")) return finish(true);
    if (!next) return finish(false);
    if (cursors.has(next)) throw Error("Share history cursor cycle");
    cursors.add(next);
    return { cursor: next };
  };
}

// A disconnected bridge can hold a slot until the host's 15 s long poll
// expires. Back off for at most 17.1 s, retrying only this read at its cursor.
export async function waitForEvents(ask, cursor, sleep) {
  for (let attempt = 0; ; attempt++) {
    const { type, page, reason } = await ask({ method: "wait", cursor });
    if (type === "events" && page) return page;
    if (type !== "rejected" || reason !== "too many concurrent waits" || attempt >= 12)
      throw Error("Host refused event wait");
    await sleep(Math.min(100 * 2 ** attempt, 2000));
  }
}

// Only host events are replayable. Guest commands are never resubmitted.
export function outgoing() {
  const starts = new Map(), history = [], utf = new TextEncoder();
  let latest = 0, buffered = 0;
  return {
    append(message) {
      const packet = { ...message, seq: ++latest };
      const size = utf.encode(JSON.stringify(packet)).length;
      history.push({packet, size});
      buffered += size;
      while (history.length > 128 || buffered > 524288) buffered -= history.shift().size;
      return packet;
    },
    replay({ticket, cursor}, send) {
      const known = starts.has(ticket);
      const start = starts.get(ticket) ?? latest;
      if (!known) {
        if (starts.size >= 128) starts.delete(starts.keys().next().value);
        starts.set(ticket, start);
      }
      const after = known && Number.isSafeInteger(cursor)
        ? Math.max(start, Math.min(cursor, latest)) : latest;
      const first = history[0]?.packet.seq ?? latest + 1;
      send({baseline: Math.max(after, first - 1)});
      for (const {packet} of history) if (packet.seq > after) send(packet);
      return after < first - 1 || (!known && cursor != null);
    },
  };
}

export function incoming(receive) {
  const ticket = crypto.randomUUID();
  let cursor = null;
  return {
    resume: () => ({ticket, cursor}),
    async deliver(msg, send) {
      if (Number.isSafeInteger(msg.baseline) && msg.baseline >= 0) {
        cursor = msg.baseline;
        return;
      }
      if (!Number.isSafeInteger(msg.seq)) return receive(msg, send);
      if (msg.seq <= cursor) return;
      if (cursor === null || msg.seq !== cursor + 1) throw Error("Share sequence gap");
      await receive(msg, send);
      cursor = msg.seq;
    },
  };
}
