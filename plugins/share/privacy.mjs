// Presentation only. Never rewrite a command, submission, stored transcript or image.
const hidden = "[redacted]";
export function maskText(text) {
  return text
    .replace(/#[a-f0-9-]{36}\.[\w-]{43}/gi, "#" + hidden)
    .replace(/\b(Bearer|Basic)[ \t]+[A-Za-z0-9._~+\/=-]{8,}/gi, "$1 " + hidden)
    .replace(/\b(?:sk-[\w-]{16,}|gh[pousr]_[\w]{20,}|github_pat_[\w]{20,})/g, hidden)
    .replace(/(\b(?:[\w-]{1,64}[_-])?(?:password|passwd|api[_-]?key|token|secret|authorization|cookie)["']?[ \t]*[:=][ \t]*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;]+)/gi, "$1" + hidden);
}

export function maskEvent(value) {
  if (typeof value === "string") return maskText(value);
  if (Array.isArray(value)) return value.map(maskEvent);
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries(Object.entries(value).map(([k, v]) => [
    k, /(?:^|[_-])(?:password|passwd|api[_-]?key|token|secret|authorization|cookie)$/i.test(k)
      ? hidden : maskEvent(v),
  ]));
}
