// Snapshot cursors run backwards; consumers need the recovered suffix in order.
// Discard this accumulator on disconnect rather than mixing snapshot generations.
export function savedSuffix(id) {
  const pending = [];
  return ({items, next}) => {
    const match = items.findIndex(item => item.messageId === id);
    if (match >= 0)
      return { pages: [items.slice(match + 1), ...pending], merged: true };
    pending.unshift(items);
    if (next && pending.length < 8) return { cursor: next };
    return { pages: pending, merged: false };
  };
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
