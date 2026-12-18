let controller;
function receive(data){
    captureTotals=data.enabled?data.totals??null:null;
    el('status').textContent=data.enabled?'仅本机 · 实时采集 · 保留最近 48 条':'采集已关闭。输入 /dashboard 重新开启。';
    const usage=data.usage || '暂无用量数据。';
    if(el('usage').textContent!==usage) el('usage').textContent=usage;
    if(data.samples.length || (cursor && data.first==null)) update(data);
    delay=data.samples.length?350:Math.min(1500,delay+250);
}
async function refresh() {
  clearTimeout(timer);
  if(document.hidden){controller?.abort(); return;}
  if(pending) return;
  controller=new AbortController();
  pending=true;
  try {
    const response=await fetch('/data',{headers:{'X-i-Dashboard':token,'X-i-After':String(cursor),'X-i-Live':'1'},cache:'no-store',signal:controller.signal});
    if(!response.ok) throw Error();
    if(response.headers.get('content-type')?.startsWith('application/x-ndjson')){
      const reader=response.body.pipeThrough(new TextDecoderStream()).getReader();
      let buffer='';
      while(true){
        const {done,value}=await reader.read();
        if(done) throw Error();
        const lines=(buffer+value).split('\n');
        buffer=lines.pop();
        for(const line of lines) if(line) receive(JSON.parse(line));
      }
    }else receive(await response.json());
  } catch {
    if(controller.signal.aborted) return;
    delay=Math.min(15000,delay*2);
    el('status').textContent='连接中断，正在重连…';
  } finally {
    pending=false;
    if(!document.hidden) timer=setTimeout(refresh,delay);
  }
}
document.addEventListener('visibilitychange',refresh);
refresh();
