export function composer({ $, input, button, image, attach, renderModels, tr, state }) {
  const preview = $("#preview");
  function drawPreview(source) {
    const scale = Math.min(1, 96 / Math.max(source.width, source.height));
    preview.width = Math.max(1, Math.round(source.width * scale));
    preview.height = Math.max(1, Math.round(source.height * scale));
    preview.getContext("2d").drawImage(source, 0, 0, preview.width, preview.height);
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
  async function prepare(file) {
    if (!file || !state.control || button.disabled) return;
    button.disabled = true;
    try {
      if (file.size > 16777216 || !/^image\/(png|jpeg|webp)$/.test(file.type))
        throw Error();
      const bitmap = await createImageBitmap(file);
      try {
        const canvas = document.createElement("canvas");
        for (
          let scale = Math.min(1, 1600 / Math.max(bitmap.width, bitmap.height));
          scale > 0;
          scale *= 0.75
        ) {
          canvas.width = Math.max(1, Math.round(bitmap.width * scale));
          canvas.height = Math.max(1, Math.round(bitmap.height * scale));
          canvas
            .getContext("2d")
            .drawImage(bitmap, 0, 0, canvas.width, canvas.height);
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
          if (Math.max(canvas.width, canvas.height) < 200) break;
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
  attach.onclick = () => {
    const f = document.createElement("input");
    f.type = "file";
    f.accept = "image/png,image/jpeg,image/webp";
    f.onchange = () => prepare(f.files[0]);
    f.click();
  };
  input.onpaste = (e) => {
    if (state.control && e.clipboardData.files.length) {
      e.preventDefault();
      prepare(e.clipboardData.files[0]);
    }
  };
  input.onkeydown = (e) => {
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      if (!button.disabled) input.form.requestSubmit();
    }
  };
  return {restorePreview};
}
