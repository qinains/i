// An independent, bounded window. Fold ids can precede the first timeline row.
const updateFolds=(()=>{
  const events=new Map(), menu=el('fold-history'), only=el('fold-only');
  const names={edit:'编辑上下文',fold:'自动折叠',history:'调整上下文',segment:'长输入分段',summary:'生成摘要'};
  const types={user:'用户输入',reply:'助手回复',call:'工具调用',tool:'工具结果',reason:'推理',system:'系统指令',other:'其他'};
  const states={kept:'原样保留',removed:'未原样保留',added:'新增或改写',tail:'自动追加'};
  const detail=el('fold-detail');
  const lanes=[el('fold-before'),el('fold-after')];
  const size=n=>n<1024?`${n} B`:n<1048576?`${(n/1024).toFixed(1)} KiB`:`${(n/1048576).toFixed(1)} MiB`;
  const number=n=>Number.isSafeInteger(n) && n>=0;
  function validSide(side){
    return side && number(side.total) && number(side.bytes) && Array.isArray(side.rows) && side.rows.length<=480 &&
      side.rows.every(row=>Array.isArray(row) && row.length===4 && number(row[0]) && row[0]>0 && row[0]<=side.total &&
        typeof row[1]==='string' && Object.hasOwn(types,row[1]) && number(row[2]) && number(row[3]));
  }
  function render(){
    const event=events.get(Number(menu.value));
    const empty=!event;
    el('fold-empty').hidden=!empty;
    el('fold-body').hidden=menu.hidden=empty;
    detail.textContent=detail.className='';
    for(const lane of lanes) lane.replaceChildren();
    if(empty){
      for(const field of el('fold-body').querySelectorAll('.fold-stats [id], .fold-key span, .fold-lane h3')) field.textContent='';
      return;
    }
    const {before,after,retained,tail}=event;
    el('fold-retained').textContent=`${retained} / ${before.total}`;
    el('fold-rate').textContent=before.total?`${(100*retained/before.total).toFixed(1)}%`:'—';
    el('fold-size').textContent=`${size(before.bytes)} → ${size(after.bytes)}`;
    const delta=after.bytes-before.bytes;
    el('fold-delta').textContent=delta===0?'无变化':(delta>0?'+':'−')+size(Math.abs(delta));
    const counts={kept:retained,removed:before.total-retained,added:after.total-tail-retained,tail};
    for(const [key,n] of Object.entries(counts)) el('fold-'+key).textContent=`${states[key]} ${n}`;
    el('fold-from').textContent=`前 · ${before.total}`;
    el('fold-to').textContent=`后 · ${after.total}`;
    const buttons=[new Map(),new Map()];
    let selected=[];
    function select(key,label,positions){
      for(const node of selected) node.setAttribute('aria-pressed','false');
      selected=[];
      let omitted=false;
      for(const [i,n] of positions.entries()){
        if(!n) continue;
        const node=buttons[i].get(n);
        if(!node){ omitted=true; continue; }
        selected.push(node);
        node.setAttribute('aria-pressed','true');
        // Scroll only the other lane, never jump away from the inspection panel.
        const lane=lanes[i], offset=node.getBoundingClientRect().top-lane.getBoundingClientRect().top;
        if(offset<0 || offset+node.offsetHeight>lane.clientHeight) lane.scrollTop+=offset-lane.clientHeight/2;
      }
      detail.className=key;
      detail.textContent=label+(omitted?' · 对应位置在省略区间内':'');
    }
    for(const [i,side] of [before,after].entries()){
      const lane=lanes[i];
      let last=0;
      function note(text){
        const span=document.createElement('span');
        span.textContent=text;
        lane.append(span);
      }
      for(const [pos,type,bytes,link] of side.rows){
        if(pos>last+1) note(`第 ${last+1}–${pos-1} 项未展开 · 统计含全部项目`);
        last=pos;
        if(only.checked && !link) continue;
        const key=link?'kept':!i?'removed':pos>after.total-tail?'tail':'added';
        const positions=i?[link,pos]:[pos,link];
        const path=positions.map((n,j)=>n?(j?'后 #':'前 #')+n:'—').join(' → ');
        const label=`${path} · ${types[type]} · ${states[key]} · ${bytes.toLocaleString('zh-CN')} B`;
        const button=document.createElement('button');
        button.textContent=String(pos);
        button.className=key;
        button.title=label;
        button.setAttribute('aria-label',label);
        button.setAttribute('aria-pressed','false');
        button.onclick=()=>select(key,label,positions);
        buttons[i].set(pos,button);
        lane.append(button);
      }
      if(!buttons[i].size) note(!side.total?'无项目':retained?'展示范围内没有保留项':'没有原样保留项');
      lane.scrollTop=0;
    }
    const focus=el('fold-after').querySelector('.kept') || el('fold-before').querySelector('.kept') || el('fold-body').querySelector('button');
    if(focus) focus.click();
    else detail.textContent=retained?'保留项在省略区间内。':'没有可对照的项目。';
  }
  menu.onchange=only.onchange=render;
  return (data,reset)=>{
    const batch=data.folds || [];
    if(!reset && !batch.length) return;
    const prior=Number(menu.value), follow=menu.selectedIndex<=0;
    if(reset){ events.clear(); only.checked=false; }
    el('fold-empty').textContent=data.enabled?'等待首次折叠、摘要或上下文编辑…':'调试已关闭，折叠记录已清空。';
    if(data.enabled) for(const item of batch){
      if(!item || !number(item.sequence) || !Object.hasOwn(names,item.event) || !validSide(item.before) || !validSide(item.after) ||
         !number(item.retained) || !number(item.tail) || item.retained>item.before.total || item.retained+item.tail>item.after.total) continue;
      events.set(item.sequence,item);
      if(events.size>12) events.delete(events.keys().next().value);
    }
    const list=[...events.values()].reverse();
    menu.replaceChildren(...list.map(({sequence,event,before,after},i)=>new Option(
      `${i?'':'最新 · '}#${sequence} ${names[event]} · ${before.total} → ${after.total}`,String(sequence))));
    if(!reset && !follow && events.has(prior)) menu.value=String(prior);
    else render();
  };
})();
