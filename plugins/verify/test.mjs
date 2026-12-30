import {test} from 'node:test';
import assert from 'node:assert/strict';
import {createServer} from 'node:http';
import {once} from 'node:events';
import {readFile,rm} from 'node:fs/promises';
import {dirname} from 'node:path';
import {session,testOrigin} from './browser.mjs';
import {chromium} from 'playwright';

test('shared browser presentation copies shell and fenced code without formatting',async t=>{
  const browser=await chromium.launch({headless:true});
  t.after(()=>browser.close());
  const page=await browser.newPage();
  const modules=new Map();
  for(const name of ['chat-ui','markdown']){
    const src=await readFile(new URL('../share/'+name+'.mjs',import.meta.url),'utf8');
    assert.equal(src,await readFile(new URL('../../clients/web/app/'+name+'.js',import.meta.url),'utf8'));
    modules.set('/'+name+'.js',src);
    modules.set('/'+name+'.mjs',src);
  }
  modules.set('/render.mjs',await readFile(new URL('../share/render.mjs',import.meta.url),'utf8'));
  await page.route('**/*',route=>{
    const src=modules.get(new URL(route.request().url()).pathname);
    return route.fulfill(src?{contentType:'application/javascript',body:src}:{contentType:'text/html',body:'<body></body>'});
  });
  await page.goto('http://127.0.0.1:8080/');
  const result=await page.evaluate(async()=>{
    const {toolArguments,toolResult}=await import('/chat-ui.js');
    const {markdown}=await import('/markdown.js');
    let copied=[];
    Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:s=>copied.push(s)}});
    toolArguments(document.body,'shell',JSON.stringify({command:'echo "hi"\npwd',timeout_seconds:15}));
    toolResult(document.body,'bad',{elapsed_ms:20,exit_code:2,failed:true});
    document.body.append(markdown('```js\nconst x = 1;\n```'));
    for(const button of document.querySelectorAll('button')) await button.onclick();
    return {copied,text:document.body.innerText};
  });
  assert.deepEqual(result.copied,['echo "hi"\npwd','const x = 1;']);
  assert.match(result.text,/20 ms · Exit 2 · Failed/);
  const replies=await page.evaluate(async()=>{
    const {renderer}=await import('/render.mjs');
    const {render}=renderer({tr:key=>key});
    const target=document.createElement('section');
    document.body.append(target);
    render(target,{output:' \n',messageId:'saved'});
    render(target,{output:'\n'});
    const empty=target.innerText;
    render(target,{output:'first'});
    render(target,{output:'\n\n'});
    render(target,{output:'second'});
    await new Promise(resolve=>requestAnimationFrame(resolve));
    const copied=[];
    Object.defineProperty(navigator,'clipboard',{value:{writeText:s=>copied.push(s)}});
    await target.lastChild.querySelector('button').onclick();
    return [empty,target.lastChild.hidden,copied];
  });
  assert.deepEqual(replies,['',false,['\nfirst\n\nsecond']]);
  const grouped=await page.evaluate(async()=>{
    const {renderer}=await import('/render.mjs');
    const {render}=renderer({tr:key=>key,canControl:()=>true});
    const target=document.createElement('section');
    const send=(type,id,display)=>render(target,{tool:{type,id,name:'read',arguments:{path:id},display}});
    send('tool','a');
    target.firstElementChild.open=true;
    send('tool','b');
    send('tool_result','b',{output:'OK'});
    send('tool_result','a',{output:'bad',failed:true});
    const group=target.firstElementChild;
    render(target,{user:'break'});
    send('tool','c');
    return [group.open,group.firstChild.textContent,
      group.querySelectorAll('details:not([data-done])').length,
      group.querySelector('[data-id="a"]').textContent.includes('bad'),
      target.lastElementChild.dataset.id];
  });
  assert.deepEqual(grouped,[true,'2 tool calls · read · b · ⚠ 1',0,true,'c']);
});

async function dashboardPage(){
  const load=name=>readFile(new URL('../../clients/terminal/src/console/dashboard'+name,import.meta.url),'utf8');
  const styles=await load('/style.css');
  const markdown=await readFile(new URL('../share/markdown.mjs',import.meta.url),'utf8');
  const scripts=await Promise.all(['metrics','view','folds','stream'].map(name=>load('/'+name+'.js')));
  return (await load('.html')).replaceAll('@NONCE@','fixture').replace('@STYLE@',()=>styles)
    .replace('@MARKDOWN@',()=>markdown.replaceAll('export function ','function '))
    .replace('@SCRIPT@',()=>scripts.join('\n'));
}

test('dashboard appends, decodes once, keeps scroll and clears on disable',async t=>{
  const html=await dashboardPage();
  const browser=await chromium.launch({headless:true});
  t.after(()=>browser.close());
  const page=await browser.newPage({viewport:{width:390,height:650}});
  await page.addInitScript(()=>Object.defineProperty(navigator,'clipboard',{value:{writeText:s=>window.copied=s}}));
  const args=JSON.stringify({command:'echo "hello"\npwd'});
  const message={tool_calls:[{id:'one',function:{name:'shell',arguments:args}}],
    _responses_output:[{call_id:'one',name:'shell',arguments:args}]};
  const rows=Array.from({length:12},(_,i)=>({sequence:i+1,stage:'response',body:{choices:[{message}]}}));
  let count=10;
  await page.route('**/*',route=>{
    if(route.request().url().endsWith('/data')){
      const after=Number(route.request().headers()['x-i-after']);
      return route.fulfill({json:{enabled:!!count,first:count?1:null,samples:rows.slice(after,count)}});
    }
    return route.fulfill({contentType:'text/html',body:html});
  });
  await page.goto('http://127.0.0.1:8080/#fixture');
  const wait=n=>page.waitForFunction(n=>document.querySelectorAll('article').length===n,n,{timeout:5000});
  await wait(10);
  assert.equal(await page.locator('.command').count(),10);
  assert.equal(await page.locator('.command').first().textContent(),'echo "hello"\npwd');
  const detail=page.locator('.payload').first();
  const tree=detail.locator('.json');
  await tree.locator('.multiline').first().waitFor({timeout:3000});
  assert.ok(await detail.evaluate(node=>node.open));
  // The tree annotates decoded strings. Both copies should expand exactly once.
  assert.deepEqual(await tree.locator('.str-tag').allTextContents(),['str · JSON','str · Text','str · JSON','str · Text']);
  assert.deepEqual(await tree.locator('.multiline').allTextContents(),Array(2).fill(JSON.parse(args).command));
  await page.uncheck('#decode');
  assert.deepEqual(JSON.parse(await tree.innerText()),rows[0].body);
  await page.check('#decode');
  await detail.getByText('全部折叠').click();
  assert.equal(await tree.locator('details[open]').count(),0);
  await detail.getByText('全部展开').click();
  assert.equal(await tree.locator('.multiline:visible').count(),2);
  await detail.getByText('复制预览').click();
  assert.deepEqual(JSON.parse(await page.evaluate(()=>window.copied)),rows[0].body);
  await page.emulateMedia({colorScheme:'dark'});
  assert.ok(await tree.evaluate(node=>node.scrollWidth<=node.clientWidth+1));
  await page.selectOption('#format','0');
  assert.equal(await tree.locator('details').count(),0);
  await detail.locator(':scope > summary').click();
  await page.evaluate(()=>scrollTo(0,350));
  count=11;
  await wait(11);
  assert.equal(await page.evaluate(()=>scrollY),350);
  await page.locator('#latest').click();
  count=12;
  await wait(12);
  assert.ok(await page.evaluate(()=>document.documentElement.scrollHeight-innerHeight-scrollY<2));
  count=0;
  await wait(0);
});

test('dashboard fetches exact wire JSON only on expansion and copies original bytes',async t=>{
  const html=await dashboardPage();
  const browser=await chromium.launch({headless:true});
  t.after(()=>browser.close());
  const page=await browser.newPage();
  page.setDefaultTimeout(5000);
  await page.addInitScript(()=>Object.defineProperty(navigator,'clipboard',{value:{writeText:s=>window.copied=s}}));
  const body=JSON.stringify({input:'<script>test</script>'+'x'.repeat(70000),arguments:'{"value":1}'});
  // Start off screen whether the initial render follows the bottom or not.
  const spacer=sequence=>({sequence,stage:'response',body:{choices:[{message:{content:'line\n'.repeat(60)}}]}});
  const rows=[spacer(1),{sequence:2,stage:'wire.request',raw_bytes:body.length},spacer(3)];
  let fetched=0;
  await page.route('**/*',route=>{
    if(route.request().url().endsWith('/raw/2')){
      assert.equal(route.request().headers()['x-i-dashboard'],'fixture');
      fetched++;
      return route.fulfill({contentType:'application/json',body});
    }
    if(route.request().url().endsWith('/data')){
      const after=Number(route.request().headers()['x-i-after']);
      return route.fulfill({json:{enabled:true,first:1,samples:rows.filter(row=>row.sequence>after)}});
    }
    return route.fulfill({contentType:'text/html',body:html});
  });
  await page.goto('http://127.0.0.1:8080/#fixture');
  const panel=page.locator('article > details').filter({has:page.getByText(/^请求正文 · /)});
  await panel.waitFor();
  assert.ok(await panel.evaluate(node=>!node.open && (node.getBoundingClientRect().top>=innerHeight || node.getBoundingClientRect().bottom<=0)));
  assert.equal(fetched,0);
  await panel.scrollIntoViewIfNeeded();
  await panel.locator('.string').filter({hasText:'<script>test</script>'}).waitFor();
  assert.ok(await panel.evaluate(node=>node.open));
  await panel.getByText('查看原文',{exact:true}).click();
  assert.equal(await panel.locator('.json').textContent(),body);
  await panel.getByText('格式化',{exact:true}).click();
  await panel.getByText('复制原文',{exact:true}).click();
  assert.equal(await page.evaluate(()=>window.copied),body);
  assert.equal(fetched,1);
});

test('dashboard retains the reading position across ring rollover, never across sessions',async t=>{
  const html=await dashboardPage();
  const browser=await chromium.launch({headless:true});
  t.after(()=>browser.close());
  const page=await browser.newPage({viewport:{width:390,height:650}});
  let origin=1,first=1;
  await page.route('**/*',route=>{
    if(!route.request().url().endsWith('/data')) return route.fulfill({contentType:'text/html',body:html});
    const after=Number(route.request().headers()['x-i-after']);
    const samples=Array.from({length:48},(_,i)=>({sequence:first+i,stage:'native.model.request',body:{model:'m'+(first+i)}}))
      .filter(row=>row.sequence>after);
    return route.fulfill({json:{enabled:true,origin,first,samples}});
  });
  await page.goto('http://127.0.0.1:8080/#fixture');
  const wait=n=>page.waitForFunction(n=>document.querySelector('article:last-child h3')?.textContent.endsWith('#'+n),n,{timeout:5000});
  await wait(48);
  const top=await page.evaluate(()=>{
    scrollTo(0,2000);
    window.pinned=[...document.querySelectorAll('article')].find(node=>node.getBoundingClientRect().bottom>0);
    return pinned.getBoundingClientRect().top;
  });
  first=100;
  await wait(147);
  assert.equal(await page.locator('article').count(),49);
  assert.ok(await page.evaluate(top=>pinned.isConnected && Math.abs(pinned.getBoundingClientRect().top-top)<1,top));
  assert.doesNotMatch(await page.locator('article').nth(1).innerText(),/与请求/);
  assert.match(await page.locator('article').nth(2).innerText(),/与请求 #100/);
  await page.locator('#latest').click();
  assert.equal(await page.locator('article').count(),48);
  await page.evaluate(()=>{
    scrollTo(0,2000);
    window.pinned=[...document.querySelectorAll('article')].find(node=>node.getBoundingClientRect().bottom>0);
  });
  origin=first=148;
  await wait(195);
  assert.equal(await page.locator('article').count(),48);
  assert.equal(await page.evaluate(()=>pinned.isConnected),false);
});

test('dashboard streams paired requests, usage, differences and failures',async t=>{
  const html=await dashboardPage();
  const request=(model,tail)=>({model,messages:[{role:'user',content:'重复前缀'.repeat(300)+tail}]});
  const samples=[
    ['native.model.request',request('old','修改前')],['native.model.response',{}],
    ['native.model.request',request('new','修改后')],['metrics.usage',{tokens:321,reference_usd:0.1}],
    ['metrics.prefix',{first_change:'history',first_changed_item:0,body_bytes:60000,body_bytes_delta:30}],
    ['tool.verification',{name:'check',failed:true,result:'missing field',invalid_arguments:true}],
    ['metrics.turn',{model:'new',requests:2,responses:2,verified:true,failed:false,reference_usd:0.1,unpriced:0,cache_read_discount_usd:0.04,
      cache:{paired_responses:1,input_tokens:100,cached_input_tokens:70},elapsed_ms:1250,repeated_reads:2,
      exclusive_ms:{model:1050,tool:200},estimated_text_tokens:{history:100},
      folds:{changes:3,measured:2,estimated_reduced:40,estimated_restored:5,
        paired_cache_reads:1,observed_read_increase:0,observed_read_decrease:15}}]
  ].map(([stage,body],i)=>({sequence:i+1,turn:'sample',request:i<2?1:2,time_ms:100+i,stage,body}));
  const server=createServer((req,res)=>{
    if(req.url==='/data'){
      res.writeHead(200,{'Content-Type':'application/x-ndjson'});
      for(const row of samples) res.write(JSON.stringify({enabled:true,first:1,samples:[row]})+'\n');
    }else res.end(html);
  }).listen(0,'127.0.0.1');
  await once(server,'listening');
  t.after(()=>{server.closeAllConnections();server.close();});
  const browser=await chromium.launch({headless:true});
  t.after(()=>browser.close());
  const page=await browser.newPage();
  await page.goto('http://127.0.0.1:'+server.address().port+'/#fixture');
  await page.getByText('请求 #1 → 1 ms').waitFor({timeout:5000});
  await page.getByText('前缀分析：历史变化 · 首处输入变化：索引 0 · 请求体 60000 B（+30 B）').waitFor({timeout:3000});
  await page.getByText('与请求 #1 对比',{exact:false}).click({timeout:3000});
  const diff=await page.locator('details[open] pre').filter({hasText:'采样配置变化：model'}).innerText({timeout:3000});
  assert.ok(diff.includes('首个变化 messages[0]'));
  assert.ok(diff.includes('$.messages[0].content'));
  assert.match(diff,/− ….*修改前.*\n\+ ….*修改后/);
  assert.ok(diff.length<600);
  assert.match(await page.locator('#totals').textContent(),/321 tokens.*0\.10000/);
  const effects=page.locator('#effects');
  await effects.filter({hasText:'new · 验收通过 1/1（覆盖 1/1 轮） · 运行完成'}).waitFor({timeout:3000});
  assert.match(await effects.innerText(),/70\.0%（覆盖 1\/2 响应）/);
  assert.match(await effects.innerText(),/new .*1\/1 .*0\.10000.*2 次请求.*1\.25 s.*70\.0%/);
  assert.match(await effects.innerText(),/check × 1/);
  await page.selectOption('#view','cache');
  assert.equal(await page.locator('article:visible').count(),3);
  const turn=await page.locator('article:visible').filter({hasText:'重复读取模式'}).innerText();
  assert.match(turn,/含缓存参考成本 \$0\.10000（已扣缓存折扣 \$0\.04000）/);
  assert.match(turn,/重复读取模式 2 次/);
  assert.match(turn,/model 1050 ms .*tool 200 ms/);
  assert.match(turn,/history 100 tokens/);
  assert.match(turn,/减少 40 tokens .*还原 5 tokens/);
  assert.match(turn,/可估算 2\/3 次.*估算净减少 35 tokens/);
  assert.match(turn,/相邻请求缓存读取 .*1 对 .*净变化 -15 tokens/);
  await page.selectOption('#view','verification');
  await page.check('#failed');
  assert.match(await page.locator('article:visible').innerText(),/missing field/);
});

test('isolated UI, assertions, mobile layout, screenshots and origin limits', async t => {
  for (const url of ['https://example.org','file:///tmp','http://user@127.0.0.1:8080']) {
    assert.throws(()=>testOrigin(url));
  }
  async function serve(fn) {
    const server = createServer(fn).listen(0,'127.0.0.1');
    await once(server,'listening');
    t.after(()=>server.close());
    return 'http://127.0.0.1:'+server.address().port;
  }
  let outside=0;
  const foreign=await serve((req,res)=>{outside++; res.end('not permitted');});
  const origin=await serve((req,res)=>{
    if(req.url==='/redirect'){res.writeHead(302,{location:foreign});res.end();return;}
    res.setHeader('content-type','text/html');
    res.end('<label>Item<input></label><button onclick="document.querySelector(\'p\').textContent=document.querySelector(\'input\').value">Add</button><p></p><img src="/redirect"><img src="'+foreign+'">');
  });
  const {run,close}=session(origin);
  try {
    await assert.rejects(run({action:'open',path:foreign}),/Outside/);
    const opened=await run({action:'open'});
    assert.match(opened.tree,/Add/);
    await run({action:'fill',role:'textbox',name:'Item',text:'Proof'});
    const clicked=await run({action:'click',role:'button',name:'Add'});
    assert.ok(clicked.change.added.some(line=>line.includes('Proof')));
    const {evidence:crop}=await run({action:'screenshot',role:'button',name:'Add'});
    try {assert.ok(crop.scope==='element' && crop.width<390 && crop.height>0);}
    finally {await rm(dirname(crop.file),{recursive:true});}
    assert.deepEqual((await run({action:'assert',text:'Proof'})).evidence,{visible:'Proof'});
    assert.equal((await run({action:'resize',viewport:'mobile'})).viewport.width,390);
    const {evidence:{file}}=await run({action:'screenshot'});
    try {assert.equal((await readFile(file)).toString('ascii',1,4),'PNG');}
    finally {await rm(dirname(file),{recursive:true});}
    assert.equal(outside,0);
    await assert.rejects(run({action:'assert',text:'Missing'}),e=>/Timeout/.test(e.message) && e.observation.tree.includes('Proof'));
  } finally {await close();}
});
