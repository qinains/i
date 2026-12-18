import {imageScale,drawThumbnail,pastedImages,bindComposer,mountCamera} from './chat-ui.mjs';
export {imageScale};
export function composer({ $, input, button, image, attach, renderModels, tr, state }) {
  const preview = $("#preview");
  function drawPreview(source) {
    drawThumbnail(preview,source);
    preview.hidden = false;
  }
  async function restorePreview(data) {
    preview.hidden = true;
    if (!data || data.length > 360000) return;
    try {
      const blob = new Blob([Uint8Array.from(atob(data), c => c.charCodeAt(0))], { type: "image/png" });
      const bitmap = await createImageBitmap(blob);
      try { if (data === state.png) drawPreview(bitmap); }
      finally { bitmap.close(); }
    } catch { /* A missing preview does not change the draft. */ }
  }
  image.onclick = () => {
    state.png = null;
    preview.hidden = true;
    preview.width = 0;
    image.hidden = true;
    renderModels();
  };
  mountCamera(input,()=>state.control && state.connection, file=>prepare(file),attach);
  async function prepare(file, original = false) {
    if (!file || !state.control || button.disabled) return;
    const connection=state.connection;
    button.disabled = true;
    try {
      if (file.size > 16777216 || !/^image\/(png|jpeg|webp)$/.test(file.type))
        throw Error();
      const bitmap = await createImageBitmap(file);
      try {
        if(!state.control || state.connection!==connection)return;
        if (bitmap.width * bitmap.height > 32000000) throw Error();
        const canvas = document.createElement("canvas");
        for (
          let scale = imageScale(bitmap.width, bitmap.height, original);
          scale > 0;
          scale *= 0.75
        ) {
          canvas.width = Math.max(1, Math.round(bitmap.width * scale));
          canvas.height = Math.max(1, Math.round(bitmap.height * scale));
          const ctx = canvas.getContext("2d");
          ctx.imageSmoothingQuality = "high";
          ctx.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
          const data = canvas.toDataURL("image/png").split(",")[1];
          if (data?.length <= 360000) {
            state.png = data;
            drawPreview(canvas);
            renderModels();
            image.hidden = false;
            state.dimensions = canvas.width + "×" + canvas.height;
            image.textContent =
              tr("image") + " " + state.dimensions + " × " + tr("remove");
            return;
          }
          if (original || Math.max(canvas.width, canvas.height) < 200) break;
        }
        throw Error();
      } finally {
        bitmap.close();
      }
    } catch {
      alert(tr("format"));
    } finally {
      button.disabled = input.disabled;
    }
  }
  attach.onclick = (event) => {
    const f = document.createElement("input");
    f.type = "file";
    f.accept = "image/png,image/jpeg,image/webp";
    f.onchange = () => prepare(f.files[0], event.shiftKey);
    f.click();
  };
  input.onpaste = (e) => {
    const [file]=pastedImages(e);
    if (state.control && file) {
      e.preventDefault();
      prepare(file);
    }
  };
  return {restorePreview, resize:bindComposer(input,button)};
}
export function terminalPanel({$,send,tr}) {
  const panel = $("#terminal"), toggle = $("#terminal-toggle");
  const log = $("#terminal pre"), line = $("#terminal input"), submit = $("#terminal-send");
  let ticket, job, revision, seq = 0, timer, refresh;
  function clear(){
    clearTimeout(timer);
    clearTimeout(refresh);
    seq++;
    line.hidden = submit.hidden = true;
    line.value = log.textContent = "";
    ticket = job = revision = null;
  }
  function request(data, background=false){
    if (!background) clear();
    else seq++;
    const id = seq;
    timer = setTimeout(()=> {
      clear();
      log.textContent = tr("terminalUnknown");
    }, 10000);
    send({...data, terminalId:id});
  }
  function follow(){
    if (panel.hidden || toggle.hidden) return;
    if (document.hidden) return;
    request({terminal:"tail",job,revision},true);
  }
  document.addEventListener("visibilitychange",()=>{
    if (!document.hidden && job != null) {
      clearTimeout(refresh);
      clearTimeout(timer);
      follow();
    }
  });
  $("#terminal-refresh").onclick = ()=>request({terminal:"tail"});
  toggle.onclick = ()=> {
    panel.hidden = !panel.hidden;
    if (panel.hidden) clear();
    else request({terminal:"tail"});
  };
  submit.onclick = ()=> {
    if (ticket) request({terminal:"input",ticket,line:line.value});
  };
  return {
    reset(enabled=false){
      clear();
      panel.hidden = true;
      toggle.hidden = !enabled;
    },
    receive({terminalId,terminal}){
      if (terminalId!==seq || panel.hidden || toggle.hidden) return;
      clearTimeout(timer);
      seq++;
      if (!terminal) {
        clear();
        log.textContent=tr("terminalOff");
      }
      else if ("accepted" in terminal) {
        log.textContent=tr(terminal.accepted?"terminalSent":"terminalUnknown");
        if (terminal.accepted) refresh=setTimeout(follow,300);
      }
      else {
        if (job!==terminal.job || ticket!==terminal.ticket) line.value="";
        const bottom=job!==terminal.job || log.scrollHeight-log.scrollTop-log.clientHeight<24;
        job=terminal.job;
        revision=terminal.revision;
        const text=terminal.unchanged ? log.textContent : "#"+job+"\n"+terminal.text;
        const changed=log.textContent!==text;
        if (changed) log.textContent=text;
        if (bottom) log.scrollTop=log.scrollHeight;
        ticket=terminal.ticket;
        line.hidden=submit.hidden=!ticket;
        refresh=setTimeout(follow,changed?750:2500);
      }
    },
  };
}
