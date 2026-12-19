import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

test('compaction estimates expose opposite outcomes without double-counting cache discounts',()=>{
  const source=readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js',import.meta.url),'utf8');
  const report=runInNewContext(source+'\ncompactionReport');
  const body={uncached_input_usd:.002,cached_input_usd:.0001,summary_cost_usd:.001,cache_read_discount_usd:4};
  const lines=report(body,false);
  assert.ok(lines[1].endsWith('Net $0.001000'));
  assert.ok(lines[2].endsWith('Net −$0.000900'));
  assert.match(lines.at(-1),/not actual savings/);
  assert.ok(report({...body,summary_cost_usd:0})[2].endsWith('净收益 $0.000100'));
  assert.doesNotMatch(report({...body,summary_cost_usd:null}).join(' '),/净收益/);
  assert.equal(report({cached_input_usd:-1,summary_cost_usd:NaN}).length,0);
});

test('reference costs show coverage and reconcile components without a second discount',()=>{
  const source=readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js',import.meta.url),'utf8');
  const costReport=runInNewContext(source+'\ncostReport');
  const parts={uncached_input:.000060,cached_input:.000009,output:.000120,cache_write:.000010};
  const body={requests:3,unpriced:1,reference_usd:.000199,reference_usd_breakdown:parts,cache_read_discount_usd:.000171};
  assert.equal(costReport(body),'计价覆盖 2/3 次请求 · 未缓存输入 $0.000060 · 缓存读取 $0.000009 · 缓存写入 $0.000010 · 输出 $0.000120');
  assert.equal(costReport({...body,unpriced:3}),'计价覆盖 0/3 次请求');
  assert.equal(costReport({...body,reference_usd:.000189}),'计价覆盖 2/3 次请求');
  assert.equal(costReport({...body,reference_usd_breakdown:{...parts,output:null}}),'计价覆盖 2/3 次请求');
  assert.equal(costReport({}),'');
});

test('turn and fold diagnostics keep estimates separate from reported cache changes',()=>{
  const source=readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js',import.meta.url),'utf8');
  const {turnReport,foldReport,contextTrend}=runInNewContext(source+'\n({turnReport,foldReport,contextTrend})');
  assert.equal(contextTrend({}).length,0);
  const trend={model_input_span:{first:100,last:80},prefix_stats:{tools:1},zero_reads:2,zero_after_append:1};
  assert.match(contextTrend(trend).join(' '),/-20 tokens.*工具 ×1.*仅追加后 1.*无法确定/);
  assert.match(contextTrend(trend,false).join(' '),/tools ×1.*not provider miss reasons/);
  assert.match(turnReport({}),/状态未知 .*未知 次请求/);
  assert.match(turnReport({failed:false,requests:0}),/无验收结果 · 运行完成 .*0 次请求/);
  assert.match(turnReport({verified:true,reference_usd:0.1,cache_read_discount_usd:0.04,unpriced:1}),/验收通过 .*已计价部分 \$0\.10000.*已扣缓存折扣 \$0\.04000/);
  assert.match(turnReport({failed:true}),/运行失败/);
  assert.equal(foldReport(null).length,0);
  const unknown=foldReport({changes:2,measured:0,estimated_reduced:null,estimated_restored:null});
  assert.equal(unknown.join(''),'折叠与还原 · 可估算 0/2 次');
  const f={changes:3,measured:2,estimated_reduced:400,estimated_restored:100,
    paired_cache_reads:1,observed_read_increase:0,observed_read_decrease:30};
  const [estimate,observed]=foldReport(f);
  assert.match(estimate,/2\/3.*估算净减少 300 tokens/);
  assert.match(observed,/1 对.*净变化 -30 tokens/);
  const restored=foldReport({...f,estimated_restored:600,paired_cache_reads:0});
  assert.equal(restored.length,1);
  assert.match(restored[0],/估算净增加 200 tokens/);
});

test('adjacent requests show the changed fragment, literal keys and exact truncation',()=>{
  const source=readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js',import.meta.url),'utf8');
  const changes=runInNewContext(source+'\nchanges');
  const request=value=>({messages:[{content:'😀'.repeat(500)+value+'🧠'.repeat(500)}]});
  const delta=changes(request('旧'),request('新'));
  assert.ok(delta.startsWith('$.messages[0].content\n− …'));
  assert.match(delta,/旧.*…\n\+ ….*新.*…$/u);
  assert.ok(delta.length<500 && !/[\ud800-\udfff]/u.test(delta));
  assert.equal(changes({'a.b':null},{constructor:'test'}),
    '$["a.b"] · 删除\n− null\n$.constructor · 新增\n+ "test"');
  assert.equal(changes(request('x'),request('x')),'可见字段相同');
  assert.doesNotMatch(changes([],Array(60).fill(1)),/仅展示/);
  const capped=changes([],Array(61).fill(1));
  assert.match(capped,/仅展示前 60 处变化$/);
  assert.ok(!capped.includes('$[60]'));
});

test('redacted prefix distinguishes append, rewrite, removal and settings changes', () => {
  const source = readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js', import.meta.url), 'utf8');
  const report = runInNewContext(source + '\nprefixReport');
  for(const key of ['messages','input','history']){
    const a = {[key]:[{content:'a'}, {content:'b'}]};
    const b = {[key]:[...a[key], {content:'c'}]};
    assert.match(report(a,b), /仅追加 1/);
    assert.match(report(b,a), /移除尾部 1/);
    assert.match(report(a,{...b,tools:[]}), /配置变化：tools/);
    assert.match(report(a,{...b,system:'changed',temperature:0}),/配置变化：system、temperature.*\n.*仅追加 1/);
    assert.ok(report(a,{[key]:[a[key][0],{}]}).includes(key+'[1]'));
  }
  assert.equal(report({},{}),'');
});

test('wire audit reports changes without raw bodies or inferred cache hits',()=>{
  const source=readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js',import.meta.url),'utf8');
  const report=runInNewContext(source+'\nauditReport');
  assert.match(report({compared_prefix_items:null}),/首次采样/);
  assert.match(report({compared_prefix_items:0}),/未检测到变化/);
  const capped=report({first_change:'scan_capped',compared_prefix_items:512,prefix_scan_capped:true});
  assert.match(capped,/512 项.*扫描已达上限/);
  assert.doesNotMatch(capped,/未检测到变化|命中/);
  const text=report({first_change:'tools',first_changed_tool:{index:0,kind:'schema'},
    first_changed_item:0,image_changed:true,body_bytes:50000,body_bytes_delta:-22,
    section_json_bytes_delta:{tool_output:12,history:-34,system:0}});
  assert.match(text,/索引 0（图片变化）.*tools\[0\] 参数定义变化.*50000 B（-22 B）.*历史 -34 B.*工具结果 \+12 B/);
  assert.doesNotMatch(text,/系统|命中|undefined|NaN/);
});

test('live filtering scans each retained sample once per search term', () => {
  const load = name => readFileSync(new URL(`../clients/terminal/src/console/dashboard/${name}.js`, import.meta.url), 'utf8');
  const view = load('view');
  const source = load('metrics') + '\n' + view.slice(view.indexOf('function matchesSearch('), view.indexOf("for(const id of ['filter'"));
  const rows = new Map();
  const elements = {
    filter: { value: 'SHell' }, view: { value: 'all' }, failed: { checked: false },
    effects: {}, totals: {}, empty: {}, feed: { querySelector: () => true },
  };
  const filter = runInNewContext(source + '\nfilter', {
    rows, el: id => elements[id], category: () => 'tools',
  });
  let scans = 0;
  for (let i = 0; i < 48; i++) {
    const row = { toJSON() { scans++; return i % 2 ? 'shell' : 'read'; } };
    rows.set(i, { row, node: {} });
    filter();
    assert.equal(rows.get(i).node.hidden, i % 2 === 0);
  }
  assert.equal(scans, 48);
  elements.filter.value = '';
  filter();
  assert.equal(rows.get(0).node.hidden, false);
  assert.equal(scans, 48);
  elements.filter.value = 'read';
  filter();
  assert.equal(rows.get(1).node.hidden, true);
  assert.equal(scans, 96);
  const turn = {model:'test',failed:false,requests:2,reference_usd:0.25,cache:{input_tokens:100,cached_input_tokens:75}};
  rows.set(50,{node:{},row:{stage:'metrics.turn',body:turn}});
  rows.set(51,{node:{},row:{stage:'metrics.turn',body:{...turn,failed:true,unpriced:2,reference_usd:null,cache:null}}});
  rows.set(52,{node:{},row:{stage:'tool.result',body:{name:'read',invalid_arguments:true}}});
  filter();
  assert.match(elements.effects.textContent,/test .*1\/2 .*0\.25000.*2 次未计价.*4 次请求.*75\.0%/);
  assert.match(elements.effects.textContent,/read × 1/);
});

test('host verification is distinct from completion and survives aggregation',()=>{
  const source=readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js',import.meta.url),'utf8');
  const rows=[true,false,null].map(verified=>({row:{stage:'metrics.turn',body:{
    model:'x',failed:false,verified,requests:2,responses:2,
    cache:{paired_responses:1,input_tokens:10,cached_input_tokens:8}
  }}}));
  const raw=runInNewContext(source+'\neffects(rows)',{rows});
  assert.match(raw,/验收通过 1\/2（覆盖 2\/3 轮） · 运行完成 3\/3 .*缓存 80.0%（覆盖 3\/6 响应）/);
  const totals={models:{x:{checked:2,passed:1,ok:3,runs:3,requests:6,unknown:6,input:30,cached:24,coverage_runs:3,paired:3,responses:6}}};
  assert.equal(runInNewContext(source+'\ncaptureTotals=totals;effects([])',{totals}).split('\n')[1],raw);
});

test('model comparison ranks verified outcomes, then per-turn metrics, never partial prices',()=>{
  const source=readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js',import.meta.url),'utf8');
  const sample={runs:1,checked:1,passed:1,ok:1,requests:2,cost:1,unknown:0,ms:500,timed:1,input:10,cached:5};
  const models={
    'unverified':{...sample,checked:0,passed:0,cost:0},
    'failed':{...sample,passed:0,cost:0},
    'partial':{...sample,cost:0.01,unknown:1},
    'expensive':{...sample,cost:2,requests:1},
    'more':{...sample,requests:3,ms:10},
    'slow':{...sample,ms:600,cached:10},
    'base':sample,
    'cache':{...sample,cached:8},
    'many':{...sample,runs:4,checked:4,passed:4,ok:4,cost:3,requests:12,timed:4,ms:4000},
  };
  const report=runInNewContext(source+'\ncaptureTotals={models};effects([])',{models});
  assert.deepEqual(report.split('\n').slice(1).map(line=>line.split(' ')[0]),
    ['many','cache','base','slow','more','expensive','partial','failed','unverified']);
  assert.match(report,/many .*每轮平均 \$0\.75000 \/ 3\.00 次请求 \/ 1\.00 s/);
  const rows=['higher','lower'].map((model,i)=>({row:{stage:'metrics.turn',body:{
    model,verified:true,failed:false,requests:1,reference_usd:2-i
  }}}));
  assert.match(runInNewContext(source+'\neffects(rows)',{rows}),/^lower /);
});

test('complete cache coverage breaks a tie before the paired rate; impossible counts are excluded',()=>{
  const source=readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js',import.meta.url),'utf8');
  const effects=runInNewContext(source+'\neffects');
  const rows=[['partial',1,10],['full',2,6],['none',0,10],['impossible',3,10]].map(
    ([model,paired_responses,cached_input_tokens])=>({row:{stage:'metrics.turn',body:{
      model,requests:2,responses:2,verified:true,failed:false,reference_usd:.01,elapsed_ms:50,
      cache:{paired_responses,input_tokens:10,cached_input_tokens}
    }}}));
  const lines=effects(rows).split('\n');
  assert.match(lines[0],/^full .*缓存 60.0%（覆盖 2\/2 响应）/);
  assert.match(lines[1],/^partial .*缓存 100.0%（覆盖 1\/2 响应）/);
  for(const line of lines.slice(2))assert.match(line,/缓存 未知$/);
});

test('model effects weight paired tokens, isolate costs and omit incomplete timings', () => {
  const source = readFileSync(new URL('../clients/terminal/src/console/dashboard/metrics.js', import.meta.url), 'utf8');
  const effects = runInNewContext(source + '\neffects');
  const turn = body => ({row: {stage: 'metrics.turn', body}});
  const rows = [
    turn({model:'alpha', failed:false, requests:1, elapsed_ms:100, reference_usd:0.01,
      cache:{input_tokens:100, cached_input_tokens:100}}),
    turn({model:'beta', requests:1, failed:true, unpriced:1, reference_usd:null}),
    turn({model:'alpha', failed:false, requests:2, elapsed_ms:1150, reference_usd:0.02,
      cache:{input_tokens:900, cached_input_tokens:0}}),
    {row:{stage:'metrics.usage', body:{model:'alpha', requests:3, reference_usd:42}}},
  ];
  const [alpha, beta] = effects(rows).split('\n');
  assert.match(alpha, /^alpha .*2\/2 .*\$0\.03000 .*3 次请求 .*1\.25 s .*10\.0% · 每轮平均 \$0\.01500 \/ 1\.50 次请求 \/ 0\.63 s$/);
  assert.match(beta, /^beta .*0\/1 .*成本 未知.*1 次请求 .*缓存 未知$/);
  assert.doesNotMatch(beta, /\$| s /);
  delete rows[2].row.body.elapsed_ms;
  assert.doesNotMatch(effects(rows), / s /);
  assert.equal(effects([]), '');
  const partial=effects([
    turn({requests:1,cache:{input_tokens:100}}),
    turn({requests:1,reference_usd:null,cache:{input_tokens:10,cached_input_tokens:11}}),
    turn({requests:1,reference_usd:-1,cache:{cached_input_tokens:9}}),
  ]);
  assert.match(partial,/0\/3 .*成本 未知.*3 次未计价.*缓存 未知$/);
  assert.doesNotMatch(partial,/NaN|undefined|\$/);
  const totals={models:{alpha:{runs:55,ok:54,requests:110,cost:3,unknown:0,input:100,cached:80,timed:55,ms:3500}},
    errors:{read:1,shell:5}};
  const accumulated=runInNewContext(source+'\ncaptureTotals=totals; effects(rows)',{totals,rows});
  assert.match(accumulated,/54\/55 .*3\.00000.*110 次请求.*80\.0%/);
  assert.match(accumulated,/shell × 5 .*read × 1/);
  assert.doesNotMatch(accumulated,/beta/);
});
