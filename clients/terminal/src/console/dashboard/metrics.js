let captureTotals=null;
function compactionReport(body,zh=true) {
  const cost=body.summary_cost_usd, valid=n=>Number.isFinite(n)&&n>=0;
  const usd=n=>(n<0?'−':'')+'$'+Math.abs(n).toFixed(6);
  const lines=[];
  if(valid(cost))lines.push((zh?'摘要参考成本':'Summary reference cost')+' '+usd(cost));
  const cases=[
    [body.uncached_input_usd,zh?'未命中':'Uncached'],
    [body.cached_input_usd,zh?'全部命中':'Fully cached']
  ];
  for(const [gross,label] of cases){
    if(!valid(gross))continue;
    let line=label+' · '+(zh?'减少的输入成本':'Input avoided')+' '+usd(gross);
    if(valid(cost))line+=' · '+(zh?'净收益':'Net')+' '+usd(gross-cost);
    lines.push(line);
  }
  if(lines.length>Number(valid(cost)))lines.push(zh?
    '仅估算下一次请求，假设其余前缀的缓存状态不变；不含缓存重建费用，并非实际节省。':
    'One subsequent request, assuming unchanged cache hits elsewhere. Excludes cache rebuilds; not actual savings.');
  return lines;
}
function contextTrend(body,zh=true) {
  const {first,last}=body.model_input_span??{}, stats=body.prefix_stats??{};
  const valid=n=>Number.isSafeInteger(n)&&n>=0, lines=[];
  if(valid(first)&&valid(last))lines.push((zh?'主模型输入（首末请求）':'Main input (first → last)')+
    ' '+first+' → '+last+' ('+(last>first?'+':'')+(last-first)+' tokens)');
  const labels=zh?['系统','工具','历史','图片','稳定','未知']:['system','tools','history','images','stable','unknown'];
  const changes=['system','tools','history','images','stable','unknown'].flatMap((key,i)=>
    valid(stats[key])&&stats[key]>0?[labels[i]+' ×'+stats[key]]:[]);
  if(changes.length)lines.push((zh?'前缀对比：':'Prefix comparisons: ')+changes.join(' · '));
  if(valid(body.zero_reads)&&body.zero_reads>0){
    const n=body.zero_after_append;
    lines.push((zh?'零缓存读取':'Zero cache reads')+' ×'+body.zero_reads+
      (valid(n)&&n>0&&n<=body.zero_reads?(zh?' · 其中仅追加后 ':' · after append only ')+n:'')+
      (zh?'。前缀变化仅供排查，无法确定服务端未命中原因。':'. Prefix changes are clues, not provider miss reasons.'));
  }
  return lines;
}
function turnReport(body) {
  const status=body.failed===false?'运行完成':body.failed===true?'运行失败':'状态未知';
  const requests=Number.isSafeInteger(body.requests)&&body.requests>=0?body.requests:'未知';
  const check=body.verified===true?'验收通过':body.verified===false?'验收未通过':'无验收结果';
  const price=Number.isFinite(body.reference_usd)&&body.reference_usd>=0;
  const partial=Number.isSafeInteger(body.unpriced)&&body.unpriced>0;
  const discount=body.cache_read_discount_usd;
  const cost=price?(partial?'已计价部分 ':'')+'$'+body.reference_usd.toFixed(5):'未知';
  const saved=price&&Number.isFinite(discount)&&discount>0?'（已扣缓存折扣 $'+discount.toFixed(5)+'）':'';
  return (body.model??'?')+' · '+check+' · '+status+' · 含缓存参考成本 '+cost+saved+' · '+requests+' 次请求';
}
function costReport(body) {
  const {requests,unpriced,reference_usd:total,reference_usd_breakdown:parts}=body;
  if(!Number.isSafeInteger(requests)||requests<=0||!Number.isSafeInteger(unpriced)||
     unpriced<0||unpriced>requests)return '';
  const label='计价覆盖 '+(requests-unpriced)+'/'+requests+' 次请求';
  if(unpriced===requests||!parts||!Number.isFinite(total)||total<0)return label;
  const fields=[['uncached_input','未缓存输入'],['cached_input','缓存读取'],['cache_write','缓存写入'],['output','输出']];
  if(fields.some(([key])=>!Number.isFinite(parts[key])||parts[key]<0))return label;
  // The cached input rate already includes the read discount.
  const sum=fields.reduce((n,[key])=>n+parts[key],0);
  if(Math.abs(sum-total)>Math.max(1e-12,total*1e-9))return label;
  return [label,...fields.map(([key,name])=>name+' $'+parts[key].toFixed(6))].join(' · ');
}
function foldReport(f) {
  const valid=n=>Number.isSafeInteger(n)&&n>=0;
  if(!valid(f?.changes)||!f.changes) return [];
  const measured=valid(f.measured)&&f.measured<=f.changes?f.measured:0;
  const lines=['折叠与还原 · 可估算 '+measured+'/'+f.changes+' 次'];
  if(measured&&valid(f.estimated_reduced)&&valid(f.estimated_restored)){
    const net=f.estimated_reduced-f.estimated_restored;
    lines[0]+=' · 减少 '+f.estimated_reduced+' tokens · 还原 '+f.estimated_restored+' tokens'+
      ' · 估算净'+(net<0?'增加 ':'减少 ')+Math.abs(net)+' tokens';
  }
  if(valid(f.paired_cache_reads)&&f.paired_cache_reads>0&&f.paired_cache_reads<=f.changes&&
    valid(f.observed_read_increase)&&valid(f.observed_read_decrease)){
    const delta=f.observed_read_increase-f.observed_read_decrease;
    lines.push('相邻请求缓存读取 · '+f.paired_cache_reads+' 对 · 净变化 '+
      (delta>0?'+':'')+delta+' tokens（不代表折叠直接造成）');
  }
  return lines;
}
function changes(before,after) {
  const lines=[];
  function walk(a,b,path){
    if(a===b || lines.length>60) return;
    if(a && b && typeof a==='object' && typeof b==='object' && Array.isArray(a)===Array.isArray(b)){
      for(const k of new Set([...Object.keys(a),...Object.keys(b)])){
        if(lines.length>60) break;
        const suffix=Array.isArray(a)?'['+k+']':/^[a-zA-Z_]\w*$/.test(k)?'.'+k:'['+JSON.stringify(k)+']';
        walk(Object.hasOwn(a,k)?a[k]:undefined,Object.hasOwn(b,k)?b[k]:undefined,path+suffix);
      }
      return;
    }
    const left=JSON.stringify(a),right=JSON.stringify(b);
    let i=0;
    if(left && right) while(i<left.length && left[i]===right[i]) i++;
    // Keep context around the first difference, without splitting surrogate pairs.
    const boundary=(s,n)=>n>0 && /[\udc00-\udfff]/.test(s.charAt(n))?n-1:n;
    const brief=s=>{
      const start=boundary(s,Math.max(0,i-60));
      const end=boundary(s,start+220);
      return (start?'…':'')+s.slice(start,end)+(end<s.length?'…':'');
    };
    if(left===undefined) lines.push(path+' · 新增\n+ '+brief(right));
    else if(right===undefined) lines.push(path+' · 删除\n− '+brief(left));
    else lines.push(path+'\n− '+brief(left)+'\n+ '+brief(right));
  }
  walk(before,after,'$');
  if(lines.length>60) lines[60]='仅展示前 60 处变化';
  return lines.join('\n') || '可见字段相同';
}
function auditReport(body) {
  const count=n=>Number.isSafeInteger(n)&&n>=0;
  const signed=n=>(n>0?'+':'')+n;
  const kinds={system:'系统提示变化',tools:'工具定义变化',history:'历史变化',
    history_shortened:'历史缩短',append_only:'仅追加',scan_capped:'超出扫描范围'};
  const change=Object.hasOwn(kinds,body.first_change)?kinds[body.first_change]:
    body.first_change?'未分类变化':count(body.compared_prefix_items)?'未检测到变化':'首次采样';
  const parts=['前缀分析：'+change];
  if(count(body.compared_prefix_items)) parts.push('共同输入前缀 '+body.compared_prefix_items+' 项');
  if(body.prefix_scan_capped) parts.push('扫描已达上限，未比较全部内容');
  if(count(body.first_changed_item)) parts.push('首处输入变化：索引 '+body.first_changed_item+
    (body.image_changed===true?'（图片变化）':''));
  const tool=body.first_changed_tool;
  const reasons={schema:'参数定义变化',name_or_order:'名称或顺序变化',added:'新增',removed:'移除'};
  if(count(tool?.index)&&Object.hasOwn(reasons,tool.kind)) parts.push('tools['+tool.index+'] '+reasons[tool.kind]);
  if(count(body.body_bytes)) parts.push('请求体 '+body.body_bytes+' B'+
    (Number.isSafeInteger(body.body_bytes_delta)?'（'+signed(body.body_bytes_delta)+' B）':''));
  const sections={system:'系统',tool_schema:'工具定义',current_input:'本轮输入',history:'历史',tool_output:'工具结果',image:'图片'};
  for(const [key,label] of Object.entries(sections)){
    const n=body.section_json_bytes_delta?.[key];
    if(Number.isSafeInteger(n)&&n) parts.push(label+' '+signed(n)+' B');
  }
  return parts.join(' · ');
}
function prefixReport(before, after) {
  const field=['messages','input','history'].find(k=>Array.isArray(before[k]) && Array.isArray(after[k]));
  if(!field) return '';
  const settings=['model','instructions','system','tools','tool_choice','reasoning','reasoning_effort',
    'thinking','temperature','top_p','max_tokens','max_completion_tokens','max_output_tokens','response_format']
    .filter(key=>JSON.stringify(before[key])!==JSON.stringify(after[key]));
  const config=settings.length?'采样配置变化：'+settings.join('、')+'（不代表服务端缓存失效）\n':'';
  const a=before[field], b=after[field];
  let i=0;
  while(i<a.length && i<b.length && JSON.stringify(a[i])===JSON.stringify(b[i])) i++;
  const what=i===a.length?(i===b.length?'内容一致':'仅追加 '+(b.length-i)+' 项'):
    i===b.length?'移除尾部 '+(a.length-i)+' 项':'首个变化 '+field+'['+i+']';
  return config+'脱敏样本共同前缀 '+i+' 项 · '+what+'（不是实际缓存命中量）';
}
function modelOrder([name,m]) {
  // Compare like units, not cumulative spending across unequal run counts.
  const mean=n=>m.runs && Number.isFinite(n)?n/m.runs:Infinity;
  const known=!m.missing_requests && m.requests>0;
  return [
    name==='(other)' || name==='?' ? 1 : 0,
    m.checked ? -m.passed/m.checked : Infinity,
    m.checked ? 0 : -mean(m.ok),
    known && !m.unknown ? mean(m.cost) : Infinity,
    known ? mean(m.requests) : Infinity,
    m.timed===m.runs ? mean(m.ms) : Infinity,
    m.input && m.coverage_runs===m.runs && m.responses>0 && m.paired===m.responses ? 0 : 1,
    m.input ? -m.cached/m.input : Infinity
  ];
}
function compareModels(a,b) {
  const left=modelOrder(a),right=modelOrder(b);
  for(let i=0;i<left.length;i++){
    if(left[i]!==right[i]) return left[i]-right[i];
  }
  return a[0].localeCompare(b[0]);
}
function effects(items) {
  const count=n=>Number.isSafeInteger(n) && n>=0;
  const models=new Map(Object.entries(captureTotals?.models??{})), errors=new Map(Object.entries(captureTotals?.errors??{}));
  if(!captureTotals) for(const {row:{stage,body}} of items) {
    if(!body) continue;
    if(stage?.startsWith('tool.') && body.invalid_arguments===true){
      const name=typeof body.name==='string'?body.name:'?';
      errors.set(name,(errors.get(name)??0)+1);
    }
    if(stage!=='metrics.turn') continue;
    const model=typeof body.model==='string'?body.model:'?';
    const m=models.get(model)??{runs:0,ok:0,checked:0,passed:0,requests:0,cost:0,unknown:0,input:0,cached:0,ms:0,timed:0,paired:0,responses:0,coverage_runs:0};
    m.runs++;
    if(body.failed===false) m.ok++;
    if(typeof body.verified==='boolean'){m.checked++;if(body.verified) m.passed++;}
    const paired=body.cache?.paired_responses;
    const {input_tokens:input,cached_input_tokens:cached}=body.cache??{};
    const validPair=count(input)&&count(cached)&&cached<=input;
    const validCoverage=count(body.responses)&&count(paired)&&paired<=body.responses;
    if(validCoverage && validPair && (paired>0)===(input>0)){
      m.coverage_runs++;
      m.responses+=body.responses;
      m.paired+=paired;
    }
    if(!count(body.requests)) m.missing_requests=true;
    const requests=count(body.requests)?body.requests:0;
    m.requests+=requests;
    if(Number.isFinite(body.elapsed_ms) && body.elapsed_ms>=0){m.ms+=body.elapsed_ms;m.timed++;}
    if(Number.isFinite(body.reference_usd) && body.reference_usd>=0){
      m.cost+=body.reference_usd;
      m.unknown+=count(body.unpriced)?Math.min(requests,body.unpriced):0;
    } else m.unknown+=requests;
    if(validPair && (paired===undefined || (validCoverage && paired>0))){
      m.input+=input;
      m.cached+=cached;
    }
    models.set(model,m);
  }
  const lines=[];
  for(const [model,m] of [...models].sort(compareModels)){
    const verification=m.checked?'验收通过 '+m.passed+'/'+m.checked+'（覆盖 '+m.checked+'/'+m.runs+' 轮）':'无验收结果';
    const cost=m.missing_requests||m.unknown===m.requests?'未知':(m.unknown?'已计价部分 ':'')+'$'+m.cost.toFixed(5);
    const coverage=m.coverage_runs===m.runs&&m.responses?'（覆盖 '+m.paired+'/'+m.responses+' 响应）':'';
    const cache=m.input?(100*m.cached/m.input).toFixed(1)+'%':'未知';
    const elapsed=m.timed===m.runs?' · '+(m.ms/1000).toFixed(2)+' s':'';
    const averages=[];
    if(models.size>1 && m.runs>1){
      if(!m.missing_requests && !m.unknown && m.requests) averages.push('$'+(m.cost/m.runs).toFixed(5));
      if(!m.missing_requests) averages.push((m.requests/m.runs).toFixed(2)+' 次请求');
      if(m.timed===m.runs) averages.push((m.ms/m.runs/1000).toFixed(2)+' s');
    }
    const mean=averages.length?' · 每轮平均 '+averages.join(' / '):'';
    lines.push(model+' · '+verification+' · 运行完成 '+m.ok+'/'+m.runs+' · 含缓存参考成本 '+cost+(m.unknown?'（'+m.unknown+' 次未计价）':'')+' · '+(m.missing_requests?'未知':m.requests)+' 次请求'+elapsed+' · 缓存 '+cache+coverage+mean);
  }
  if(errors.size) lines.push('参数错误 · '+[...errors].sort((a,b)=>b[1]-a[1]).map(([name,n])=>name+' × '+n).join(' · '));
  if(captureTotals && lines.length) lines.unshift('本次采集累计 · 当前会话'+(models.size>1?' · 验收通过率优先，再看每轮低成本、少请求、短耗时、高缓存命中率。未验收的模型排在后面，先看运行完成率。':''));
  return lines.join('\n');
}
