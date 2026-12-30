const el = id => document.getElementById(id);
const token = location.hash.slice(1);
const rows = new Map();
let cursor=0, unread=0, timer, pending=false, delay=500, captureOrigin;
function parseArgs(value) {
  if(typeof value==='string') {
    try { return JSON.parse(value); } catch {}
  }
  return value;
}
function source(row){
  return el('body').checked ? (row.body ?? row) : row;
}
function showJSON({row,raw,expand,collapse,original},mode='auto') {
  if(original){
    expand.hidden=collapse.hidden=true;
    raw.className='json plain';
    raw.textContent=JSON.stringify(source(row));
    return;
  }
  const tree=renderJSON(raw,source(row),mode);
  expand.hidden=collapse.hidden=!tree;
}
function stringJSON(value){
  if(typeof value!=='string') return;
  const marker='\nExample:';
  const split=value.lastIndexOf(marker);
  const lead=split<0?'':value.slice(0,split+marker.length);
  const text=lead?value.slice(lead.length).trim().replace(/\.$/,''):value.trim();
  if(!text.startsWith('{') && !text.startsWith('[')) return;
  const parsed=parseArgs(text);
  if(typeof parsed!=='string') return {parsed,lead};
}
function jsonToken(kind,text){
  const span=document.createElement('span');
  span.className=kind;
  span.textContent=text;
  return span;
}
function textKind(text){
  if(typeof text!=='string') return;
  if(text.length<=131072 && /^(?:#{1,6} |>| {0,3}(?:`{3}|~{3}|[-*+] |\d+\. )|\|? *:?-{3,}:? *\|)|\*\*[^*\n]+\*\*|`[^`\n]+`|\[[^\]\n]{1,512}\]\(https?:\/\//m.test(text)) return 'Markdown';
  if(/[\r\n]/.test(text)) return 'Text';
}
function stringTag(kind){
  const badge=jsonToken('str-tag','str · '+kind);
  badge.title='原始类型为字符串，复制时保留原文';
  return badge;
}
function renderJSON(raw,value,mode='auto') {
  const indent=Number(el('format').value);
  const tree=el('tree').checked && indent!==0;
  const decode=el('decode').checked;
  raw.className='json'+(!tree?' plain':indent===4?' four':'');
  if(!tree){
    const text=JSON.stringify(value,null,indent);
    raw.textContent=text;
    if(indent && text.length<=500000){
      const fragment=document.createDocumentFragment();
      const tokens=/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:e[+-]?\d+)?|true|false|null/g;
      let offset=0;
      for(const match of text.matchAll(tokens)){
        const token=match[0], end=match.index+token.length;
        const kind=token[0]==='"'?(text[end]===':'?'key':'string'):
          token==='null'?'null':token==='true'||token==='false'?'boolean':'number';
        fragment.append(text.slice(offset,match.index),jsonToken(kind,token));
        offset=end;
      }
      fragment.append(text.slice(offset));
      raw.replaceChildren(fragment);
    }
    return false;
  }
  let budget=350;
  function branch(v,key,comma,depth){
    budget--;
    const prefix=key===null?[]:[jsonToken('key',JSON.stringify(key)),': '];
    const embedded=decode && stringJSON(v);
    if(embedded){
      prefix.push(stringTag('JSON'));
      if(embedded.lead) prefix.push(jsonToken('string',embedded.lead+'\n'));
      v=embedded.parsed;
    }
    const kind=decode && textKind(v);
    if(kind){
      const node=document.createElement('details'), title=document.createElement('summary');
      title.append(...prefix,stringTag(kind),comma);
      node.append(title);
      const populate=()=>{
        if(node.open && node.childElementCount===1)
          node.append(kind==='Markdown'?markdown(v):jsonToken('multiline',v));
      };
      node.ontoggle=populate;
      node.open=mode!=='none';
      populate();
      return node;
    }
    const array=Array.isArray(v);
    const keys=v!==null && typeof v==='object'?Object.keys(v):[];
    if(!keys.length){
      const line=document.createElement('div');
      line.className='leaf';
      const token=jsonToken(v===null?'null':typeof v,JSON.stringify(v));
      line.append(...prefix,token,comma);
      return line;
    }
    const node=document.createElement('details'), title=document.createElement('summary');
    const count=document.createElement('span'), children=document.createElement('div'), end=document.createElement('div');
    count.className='count';
    const close=(array?']':'}')+comma;
    count.textContent=' … '+close+'  '+keys.length+(array?' 项':' 个字段');
    title.append(...prefix,array?'[':'{',count);
    children.className='children';
    end.className='end';
    end.textContent=close;
    node.append(title,children,end);
    const populate=()=>{
      if(children.childElementCount) return;
      keys.forEach((k,i)=>children.append(branch(v[k],array?null:k,i===keys.length-1?'':',',depth+1)));
    };
    node.ontoggle=()=>{if(node.open) populate();};
    if(mode==='all'||(mode==='auto' && (depth===0 || depth<8 && keys.length<=budget))){
      node.open=true;
      populate();
    }
    return node;
  }
  raw.replaceChildren(branch(value,null,'',0));
  return true;
}
const requestRow=row=>/\.(before_plugin|request)$/.test(row.stage);
function category(row){
  if(row.stage==='tool.verification') return 'verification';
  if(row.stage.startsWith('tool.')) return 'tools';
  if(row.stage==='metrics.prefix'||row.stage==='metrics.cache_refresh'||row.body?.purpose==='cache_refresh') return 'cache';
  if(row.stage==='metrics.usage'||row.stage==='metrics.turn'||row.stage==='metrics.compaction'||row.stage==='debug.fold') return 'context';
  return 'network';
}
// Avoid fetching the entire retained history on first paint.
const visibleWire=new IntersectionObserver(entries=>{
  for(const entry of entries){
    const panel=entry.target;
    if(entry.isIntersecting && panel.isConnected && !panel.touched){
      visibleWire.unobserve(panel);
      panel.open=true;
    }
  }
});
function rawPanel(add,row){
  const detail=add('details','');
  const summary=document.createElement('summary');
  const label=row.stage==='wire.request'?'请求正文':row.stage==='wire.response'?'响应正文 · HTTP '+row.body.status:row.stage.startsWith('tool.')?'工具参数和结果':'插件转换前 · 非最终请求';
  summary.textContent=label+' · '+row.raw_bytes+' B';
  const pretty=document.createElement('button'),copy=document.createElement('button'),block=document.createElement('div');
  block.className='json plain';
  detail.append(summary,pretty,copy,block);
  let controller;
  detail.ontoggle=async()=>{
    detail.touched=true;
    visibleWire.unobserve(detail);
    controller?.abort();
    pretty.onclick=copy.onclick=detail.redraw=null;
    block.className='json plain';
    block.textContent='';
    if(!detail.open) return;
    controller=new AbortController();
    const {signal}=controller;
    block.textContent='加载中…';
    pretty.hidden=true;
    copy.textContent='复制原文';
    try {
      const response=await fetch('/raw/'+row.sequence,{headers:{'X-i-Dashboard':token},cache:'no-store',signal});
      if(!response.ok) throw Error();
      const text=await response.text();
      if(signal.aborted) return;
      const value=parseArgs(text);
      if(value && typeof value==='object'){
        pretty.hidden=false;
        const toggle=()=>{
          if(!detail.redraw){
            detail.redraw=()=>renderJSON(block,value);
            detail.redraw();
            pretty.textContent='查看原文';
          }else{
            detail.redraw=null;
            block.className='json plain';
            block.textContent=text;
            pretty.textContent='格式化';
          }
        };
        pretty.onclick=toggle;
        toggle();
      }else block.textContent=text;
      copy.onclick=async()=>{
        try { await navigator.clipboard.writeText(text); copy.textContent='已复制'; }
        catch { copy.textContent='复制失败'; }
      };
    } catch { if(!signal.aborted) block.textContent='原文已过期或连接已断开。'; }
  };
  return detail;
}
function append(row,first) {
  const node=document.createElement('article');
  const add=(tag,text)=>{
    const child=document.createElement(tag);
    child.textContent=text;
    node.append(child);
    return child;
  };
  const when=row.time_ms?new Date(row.time_ms).toLocaleTimeString()+' · ':'';
  const tag=row.turn?row.turn.slice(-6)+' / '+row.request+' · ':'';
  add('h3',when+tag+row.stage+' · #'+row.sequence);
  const wire=row.raw_bytes?rawPanel(add,row):null;
  if(row.raw_omitted) add('p','原文超过 16 MiB，未保留 · '+row.raw_omitted+' B');
  const body=row.body ?? row;
  if(row.omitted) add('p',row.omitted);
  if(requestRow(row) && row.body){
    const prev=[...rows.values()].reverse().find(x=>x.row.sequence>=first && x.row.stage===row.stage)?.row;
    if(prev?.body){
      const diff=add('details','');
      const title=document.createElement('summary');
      title.textContent='与请求 #'+prev.sequence+' 对比 · 最多 60 处';
      diff.append(title);
      diff.ontoggle=()=>{
        if(diff.open && diff.childElementCount===1){
          const block=document.createElement('pre');
          block.textContent=[prefixReport(prev.body,row.body),changes(prev.body,row.body)].filter(Boolean).join('\n');
          diff.append(block);
        }
      };
    }
  }
  if(category(row)==='network' && !requestRow(row) && row.turn){
    const pair=[...rows.values()].reverse().find(x=>x.row.sequence>=first && requestRow(x.row) && x.row.turn===row.turn && x.row.request===row.request);
    if(pair) add('p','请求 #'+pair.row.sequence+' → '+(row.time_ms-pair.row.time_ms)+' ms');
  }
  if(row.stage==='metrics.prefix' && row.body) add('p',auditReport(body));
  if(row.stage==='metrics.compaction'){
    const zh=navigator.language.startsWith('zh');
    const names={start:'开始摘要',fold:'折叠',summary:'已摘要',rollback:'已回滚',skipped:'未应用',request_failed:'摘要请求失败'};
    const reasons={no_gain:'没有节省',still_over_limit:'仍然超限',empty_summary:'空摘要',invalid_summary:'摘要无效',archive_failed:'归档失败',concurrent_edit:'工作上下文已修改',no_safe_reduction:'无法安全缩减',limit:'硬限制',threshold_or_rejection:'阈值或服务商拒绝'};
    const describe=(table,key)=>zh&&Object.hasOwn(table,key)?table[key]:String(key).replaceAll('_',' ');
    names.edit='工作上下文编辑';
    reasons.oversize_input='超长输入分段';
    Object.assign(reasons,{threshold:'主动阈值',fallback:'窗口预留',provider_rejection:'服务商拒绝',incomplete_summary:'摘要不完整，保留原文'});
    if(body.delta){
      const d=body.delta;
      add('p',(zh?'消息':'Messages')+' '+d.items_before+' → '+d.items_after+' (+'+d.added+' −'+d.removed+') · '+d.bytes_before+' → '+d.bytes_after+' B · '+(zh?'图片':'Images')+' '+d.images_before+' → '+d.images_after);
    }
    for(const line of compactionReport(body,zh))add('p',line);
    add('strong',[describe(names,body.event),body.reason&&describe(reasons,body.reason),body.local&&(zh?'本地摘录':'Local excerpts')].filter(Boolean).join(' · '));
    if(Number.isFinite(body.before))add('p',(zh?'估算输入 ':'Estimated input ')+body.before+(Number.isFinite(body.after)?' → '+body.after:'')+(Number.isFinite(body.released)?(zh?' · 释放 ':' · Freed ')+body.released+' tokens':''));
  }
  if(row.stage==='metrics.usage'){
    const ctx=body.context??{};
    const zh=navigator.language.startsWith('zh');
    if(body.purpose==='cache_refresh')add('strong',zh?'Anthropic 缓存保活':'Anthropic cache refresh');
    if(ctx.text_sizes)add('p',Object.entries(ctx.text_sizes).map(([k,v])=>k+' '+v+' B').join(' · '));
    add('p','本次 '+(body.tokens??'—')+' tokens · 参考成本 '+(body.reference_usd==null?'未知':'$'+body.reference_usd.toFixed(6))+' · 上下文估算 '+(ctx.estimated_input_tokens??'—')+'/'+(ctx.capacity??'—'));
  }
  if(row.stage==='metrics.turn'){
    const lane=body.summary;
    if(lane?.requests){
      const zh=navigator.language.startsWith('zh');
      add('p',(zh?'摘要参考成本':'Summary reference cost')+' '+(Number.isFinite(lane.estimated_usd)?'$'+lane.estimated_usd.toFixed(6):'—')+' · '+(zh?'已计价':'Priced')+' '+lane.priced_responses+'/'+lane.requests);
    }
    const pair=body.folds?.provider_input_pair;
    if(Array.isArray(pair))add('p',(navigator.language.startsWith('zh')?'前后实测输入（含新增消息）':'Reported input (includes new messages)')+' '+pair.join(' → '));
    add('p',turnReport(body));
    for(const line of contextTrend(body,navigator.language.startsWith('zh'))) add('p',line);
    const breakdown=costReport(body);
    if(breakdown) add('p',breakdown);
    if(Number.isFinite(body.elapsed_ms)&&body.elapsed_ms>=0) add('p','耗时 '+(body.elapsed_ms/1000).toFixed(2)+' s'+
      (Number.isSafeInteger(body.repeated_reads)?' · 重复读取模式 '+body.repeated_reads+' 次':''));
    for(const [label,values,unit] of [['阶段耗时',body.exclusive_ms,' ms'],['累计输入文本估算（不含工具定义与图片）',body.estimated_text_tokens,' tokens']]){
      const entries=Object.entries(values??{}).filter(([,n])=>Number.isFinite(n)&&n>0).sort((a,b)=>b[1]-a[1]);
      if(entries.length) add('p',label+' · '+entries.map(([key,n])=>key+' '+Math.round(n)+unit).join(' · '));
    }
    for(const line of foldReport(body.folds)) add('p',line);
  }
  if(body.failed && row.stage!=='metrics.turn') add('strong',body.invalid_arguments?'参数错误':'失败 · '+(body.phase??body.submission??''));
  if(row.stage.startsWith('tool.')){
    if(typeof body.arguments?.description==='string')add('strong',body.arguments.description);
    const usage=[...rows.values()].reverse().find(x=>x.row.sequence>=first&&x.row.turn===row.turn&&x.row.request===row.request&&x.row.stage==='metrics.usage'&&x.row.body?.purpose!=='cache_refresh')?.row.body;
    if(Number.isFinite(usage?.reference_usd))add('p',(navigator.language.startsWith('zh')?'所属模型请求参考成本':'Parent request estimate')+' $'+usage.reference_usd.toFixed(6));
    add('p',body.name+' · '+body.elapsed_ms+' ms'+(body.exit_code==null?'':' · Exit '+body.exit_code));
    if(typeof body.arguments?.command==='string') add('pre',body.arguments.command).className='command';
    if(body.failed || category(row)==='verification') add('pre',typeof body.result==='string'?body.result:JSON.stringify(body.result,null,2));
  }
  const seen=new Set();
  function tools(calls) {
    if(!Array.isArray(calls)) return;
    for(const call of calls) {
      const fn=call?.function ?? call;
      const id=call?.call_id ?? call?.id;
      if(!fn?.name || (id && seen.has(id))) continue;
      if(id) seen.add(id);
      const args=parseArgs(fn.arguments);
      add('strong',fn.name);
      const command=args?.command;
      const block=add('pre',typeof command==='string' ? command : JSON.stringify(args ?? {},null,2));
      if(typeof command==='string') block.className='command';
    }
  }
  if(Array.isArray(body.choices)) for(const choice of body.choices) {
    const message=choice?.message;
    tools(message?.tool_calls);
    tools(message?._responses_output);
    if(typeof message?.content==='string' && message.content) add('pre',message.content);
  }
  tools(body.output);
  if(body.usage) add('p','输入 '+(body.usage.prompt_tokens ?? body.usage.input_tokens ?? '—')+' · 缓存 '+(body.usage.prompt_tokens_details?.cached_tokens ?? body.usage.input_tokens_details?.cached_tokens ?? '—')+' · 输出 '+(body.usage.completion_tokens ?? body.usage.output_tokens ?? '—'));
  const detail=add('details','');
  detail.className='payload';
  const summary=document.createElement('summary');
  summary.textContent=row.stage==='wire.request'?'查看请求元数据':'查看 JSON 预览';
  const viewer=document.createElement('div'),actions=document.createElement('div'),raw=document.createElement('div');
  viewer.className='viewer';
  actions.className='actions';
  const heading=document.createElement('strong');
  heading.textContent='JSON · #'+row.sequence;
  actions.append(heading);
  function action(label){
    const button=document.createElement('button');
    button.textContent=label;
    actions.append(button);
    return button;
  }
  const expand=action('全部展开'), collapse=action('全部折叠'), original=action('查看原始 JSON'), copy=action('复制预览');
  viewer.append(actions,raw);
  detail.append(summary,viewer);
  const item={row,node,detail,raw,expand,collapse,wire};
  original.onclick=()=>{
    item.original=!item.original;
    original.textContent=item.original?'格式化':'查看原始 JSON';
    showJSON(item);
  };
  expand.onclick=()=>showJSON(item,'all');
  collapse.onclick=()=>showJSON(item,'none');
  copy.onclick=async()=>{
    try{
      await navigator.clipboard.writeText(JSON.stringify(source(row),null,Number(el('format').value)));
      copy.textContent='已复制';
    }catch{copy.textContent='复制失败';}
    setTimeout(()=>copy.textContent='复制预览',1600);
  };
  detail.ontoggle=()=>{
    if(!detail.open) raw.replaceChildren();
    else if(!raw.hasChildNodes()) showJSON(item);
  };
  rows.set(row.sequence,item);
  el('feed').append(node);
  if(category(row)==='network'){
    if(wire) visibleWire.observe(wire);
    else {
      // The toggle event runs later, after update() has already positioned the feed.
      detail.open=true;
      showJSON(item);
    }
  }
}
// Samples are immutable. Retain the match, not a second copy of the payload.
function matchesSearch(item,term) {
  if(!term) return true;
  if(item.searchTerm!==term){
    item.searchMatch=JSON.stringify(item.row).toLowerCase().includes(term);
    item.searchTerm=term;
  }
  return item.searchMatch;
}
function filter() {
  const term=el('filter').value.toLowerCase();
  const view=el('view').value;
  let tokens=0,cost=0,priced=0,steps=0,failed=0;
  for(const item of rows.values()){
    const {node,row}=item;
    const kind=category(row);
    const bad=!!row.body?.failed;
    if(bad) failed++;
    if(row.stage==='metrics.usage' && row.body){
      steps++;
      tokens+=row.body.tokens??0;
      if(row.body.reference_usd!=null){cost+=row.body.reference_usd;priced++;}
    }
    node.hidden=!(view==='all'||view===kind||view==='overview' && kind==='context'||view==='tools' && kind==='verification'||view==='cache' && kind==='context')
      || el('failed').checked && !bad || !matchesSearch(item,term);
  }
  el('totals').textContent='已保留记录 · '+steps+' 次用量 · '+tokens+' tokens · 参考成本 '+(priced?'$'+cost.toFixed(5):'未知')+' ('+priced+'/'+steps+') · '+failed+' 次失败';
  el('effects').textContent=effects(rows.values());
  el('empty').hidden=!!el('feed').querySelector('article:not([hidden])');
  el('empty').textContent=term?'没有匹配的样本。':'等待请求…';
}
for(const id of ['filter','view','failed']) el(id).oninput=filter;
for(const id of ['format','body','decode','tree']) el(id).oninput=()=>{
  for(const item of rows.values()){
    if(item.detail.open) showJSON(item);
    item.wire?.redraw?.();
  }
};
const bottom=()=>document.documentElement.scrollHeight-innerHeight-scrollY<=24;
function badge(){
  if(bottom()) unread=0;
  el('latest').hidden=bottom();
  el('latest').textContent=(unread?unread+' 条新记录 · ':'')+'↓ 回到最新';
}
window.addEventListener('scroll',badge,{passive:true});
el('latest').onclick=()=>{
  for(const [id,item] of rows) if(item.expired) {
    if(item.wire) visibleWire.unobserve(item.wire);
    item.node.remove();
    rows.delete(id);
  }
  filter();
  scrollTo(0,document.documentElement.scrollHeight);
};
function update(data) {
  const follow=bottom() && !getSelection()?.toString() && !el('filter').value;
  const anchor=follow ? null : [...rows.values()].find(x=>!x.node.hidden && x.node.getBoundingClientRect().bottom>0)?.node;
  const top=anchor?.getBoundingClientRect().top;
  const reset=data.first==null || captureOrigin!==data.origin || (data.origin==null && data.first>cursor);
  captureOrigin=data.origin;
  updateFolds(data,reset);
  if(reset) { visibleWire.disconnect(); rows.clear(); el('feed').replaceChildren(); cursor=unread=0; }
  for(const [id,item] of rows) if(id<data.first) {
    if(item.node===anchor) { item.expired=true; continue; }
    if(item.wire) visibleWire.unobserve(item.wire);
    item.node.remove(); rows.delete(id);
  }
  for(const row of data.samples) {
    if(row.sequence<=cursor) continue;
    append(row,data.first);
    cursor=row.sequence;
  }
  filter();
  if(follow && data.samples.length) scrollTo(0,document.documentElement.scrollHeight);
  else {
    if(anchor?.isConnected) scrollBy(0,anchor.getBoundingClientRect().top-top);
    unread+=data.samples.filter(x=>!rows.get(x.sequence)?.node.hidden).length;
  }
  badge();
}
