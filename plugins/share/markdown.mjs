export function visibleReply(text) {
  return /[^\p{White_Space}]/u.test(text ?? "");
}

// Only create known elements. Model output is never HTML or an image source.
function element(tag, text) {
  const el = document.createElement(tag);
  if (text !== undefined) el.textContent = text;
  return el;
}

function inline(target, text) {
  const tokens = /`([^`]+)`|\*\*([^*]+)\*\*|__([^_]+)__|\*([^*]+)\*|\[([^\]]{1,512})\]\((https?:\/\/[^\s)]+)\)/gu;
  let end = 0;
  for (const match of text.matchAll(tokens)) {
    target.append(text.slice(end, match.index));
    const [, code, bold, strong, italic, label, url] = match;
    if (url && URL.canParse(url)) {
      const link = element("a", label);
      link.href = url;
      link.title = url;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      target.append(link);
    } else if (url) target.append(match[0]);
    else target.append(element(code ? "code" : italic ? "em" : "strong", code ?? bold ?? strong ?? italic));
    end = match.index + match[0].length;
  }
  target.append(text.slice(end));
}

export function replyView(source, { preview = source, label, buttonClass }) {
  const body = element("div");
  const copy = element("button");
  copy.type = "button";
  copy.className = buttonClass;
  label(copy, "copy");
  const reply = { body, copy, text: source };
  body.append(markdown(preview));
  body.addEventListener("copy", event => {
    const selection = document.getSelection();
    if (!event.clipboardData || !selection?.rangeCount || selection.isCollapsed) return;
    const range = selection.getRangeAt(0);
    if (!body.contains(range.commonAncestorContainer) || range.toString() !== body.textContent) return;
    event.clipboardData.setData("text/plain", reply.text);
    event.preventDefault();
  });
  copy.onclick = async () => {
    try {
      await navigator.clipboard.writeText(reply.text);
      label(copy, "done");
    } catch { label(copy, "error"); }
    setTimeout(() => label(copy, "copy"), 1500);
  };
  return reply;
}

export function markdown(source) {
  const root = element("div");
  root.className = "reply-md";
  root.dir = "auto";
  if (source.length > 131072) {
    root.textContent = source;
    return root;
  }
  const lines = source.split(/\r?\n/);
  const cells = line => line.trim().replace(/^\||\|$/g, "").split("|").map(s => s.trim());
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const fence = line.match(/^\s*(`{3,}|~{3,})/);
    if (fence) {
      const start = ++i;
      while (i < lines.length && !lines[i].trimStart().startsWith(fence[1])) i++;
      const code=lines.slice(start,i).join("\n");
      const button=element("button","Copy");
      button.type="button";
      button.className="copy-btn";
      button.onclick=async()=>{
        try {await navigator.clipboard.writeText(code);button.textContent="Copied";}
        catch {button.textContent="Copy failed";}
      };
      root.append(element("pre",code),button);
      continue;
    }
    if (line.includes("|") && lines[i+1]?.includes("|") &&
        cells(lines[i+1]).every(s => /^:?-{3,}:?$/.test(s))) {
      const table = element("table");
      const row = (value, tag) => {
        const tr = table.insertRow();
        for (const valueCell of cells(value)) {
          const cell = element(tag);
          inline(cell, valueCell);
          tr.append(cell);
        }
      };
      row(line, "th");
      i++;
      while (lines[i+1]?.includes("|")) row(lines[++i], "td");
      root.append(table);
      continue;
    }
    const item = line.match(/^\s*([-*+]|\d+\.)\s+(.+)/);
    if (item) {
      const tag = item[1].length === 1 ? "ul" : "ol";
      let list = root.lastElementChild;
      if (list?.localName !== tag) {
        list = element(tag);
        if (tag === "ol") list.start = parseInt(item[1], 10);
        root.append(list);
      }
      const li = element("li");
      inline(li, item[2]);
      list.append(li);
      continue;
    }
    if (/^(-{3,}|\*{3,}|_{3,})$/.test(line.trim())) {
      root.append(element("hr"));
      continue;
    }
    const block = line.match(/^(#{1,6}\s+|> ?)(.*)/);
    const el = element(block ? block[1][0] === ">" ? "blockquote" : "h3" : "div");
    if (!line) el.append(element("br"));
    else inline(el, block ? block[2] : line);
    root.append(el);
  }
  return root;
}
