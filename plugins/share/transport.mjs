const utf = new TextEncoder();
const limit = 45000;
export const supportsGzip = typeof CompressionStream === "function" &&
  typeof DecompressionStream === "function";

// Only the routing id, sequence and nonce are public. The codec is encrypted.
export function frame(peer, seq, iv, body) {
  if (seq > 0xffffffff || peer.length !== 36) throw Error("Invalid header");
  const out = new Uint8Array(52 + body.byteLength);
  out.set(utf.encode(peer));
  new DataView(out.buffer).setUint32(36, seq);
  out.set(iv, 40);
  out.set(new Uint8Array(body), 52);
  return out;
}
export function parseFrame(data) {
  if (data.byteLength < 69 || data.byteLength > 60000) throw Error("Invalid frame");
  return {
    peer: new TextDecoder().decode(new Uint8Array(data, 0, 36)),
    seq: new DataView(data).getUint32(36),
    iv: new Uint8Array(data, 40, 12), body: new Uint8Array(data, 52),
  };
}
async function transform(raw, codec) {
  const reader = new Blob([raw]).stream().pipeThrough(codec).getReader();
  const out = new Uint8Array(limit);
  let n = 0;
  for (;;) {
    const {value, done} = await reader.read();
    if (done) return out.subarray(0, n);
    if (value.length > limit - n) {
      await reader.cancel();
      throw Error("Oversized frame");
    }
    out.set(value, n);
    n += value.length;
  }
}
// A fragment may start in the middle of a base64 string. Replace only a
// multiple of four ASCII characters, leaving padding and UTF-8 bytes intact.
function compactImage(raw) {
  let start = 0;
  for (let i = 0; i <= raw.length; i++) {
    const b = raw[i];
    if ((b >= 65 && b <= 90) || (b >= 97 && b <= 122) ||
        (b >= 48 && b <= 57) || b === 43 || b === 47) continue;
    const n = (i - start) & ~3;
    if (n >= 512) {
      const binary = atob(String.fromCharCode(...raw.subarray(start, start + n)));
      const out = new Uint8Array(5 + raw.length - n + binary.length);
      const header = new DataView(out.buffer);
      out[0] = 3;
      header.setUint16(1, start);
      header.setUint16(3, binary.length);
      out.set(raw.subarray(0,start),5);
      out.set(Uint8Array.from(binary,c=>c.charCodeAt(0)),5 + start);
      out.set(raw.subarray(start + n),5 + start + binary.length);
      return out;
    }
    start = i + 1;
  }
  return raw;
}
export async function pack(raw, gzip, challenge, image = false) {
  if (raw.length > limit) throw Error("Oversized frame");
  if (image) return compactImage(raw);
  if (gzip && raw.length >= 1024) {
    try {
      // Keep the session challenge outside the compression dictionary.
      const suffix = challenge ? utf.encode(',"challenge":"' + challenge + '"}') : new Uint8Array();
      if (suffix.length && (suffix.length !== 52 ||
          !suffix.every((b,i) => raw[raw.length - suffix.length + i] === b))) return raw;
      const data = await transform(raw.subarray(0,raw.length - suffix.length), new CompressionStream("gzip"));
      if (data.length + suffix.length + 32 < raw.length) {
        const out = new Uint8Array(data.length + 1 + suffix.length);
        out[0] = suffix.length ? 2 : 1;
        out.set(suffix,1);
        out.set(data, 1 + suffix.length);
        return out;
      }
    } catch { /* Optional, independent compression per frame. */ }
  }
  return raw;
}
export async function unpack(raw, gzip) {
  if (raw.length > limit) throw Error("Oversized frame");
  if (raw[0] === 3) {
    const header = new DataView(raw.buffer, raw.byteOffset, raw.length);
    const offset = header.getUint16(1), n = header.getUint16(3);
    const start = 5 + offset, end = start + n;
    if (n < 384 || n % 3 || end > raw.length || raw.length - 5 + n / 3 > limit)
      throw Error("Invalid image frame");
    const out = new Uint8Array(raw.length - 5 + n / 3);
    out.set(raw.subarray(5,start));
    out.set(utf.encode(btoa(String.fromCharCode(...raw.subarray(start,end)))),offset);
    out.set(raw.subarray(end),offset + n * 4 / 3);
    return out;
  }
  if (raw[0] !== 1 && raw[0] !== 2) return raw;
  if (!gzip) throw Error("Unexpected codec");
  const start = raw[0] === 2 ? 53 : 1;
  const decoded = await transform(raw.subarray(start), new DecompressionStream("gzip"));
  if (start === 1) return decoded;
  const out = new Uint8Array(decoded.buffer, 0, decoded.length + start - 1);
  out.set(raw.subarray(1,start), decoded.length);
  return out;
}
