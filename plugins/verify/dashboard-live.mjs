// Invoked by the Rust fixture, which owns the real loopback server.
import assert from 'node:assert/strict';
import {chromium} from 'playwright';

const url=new URL(process.env.I_TEST_DASHBOARD_URL);
assert.equal(url.hostname,'127.0.0.1');
assert.equal(url.protocol,'http:');
assert.match(url.hash,/^#[0-9a-f]{32}$/);
const browser=await chromium.launch({headless:true});
try {
  const page=await browser.newPage();
  page.setDefaultTimeout(8000);
  const errors=[];
  const streams=[];
  page.on('pageerror',e=>errors.push(e.message));
  page.on('response',response=>{
    if(response.url()===url.origin+'/data') streams.push(response.headers()['content-type']);
  });
  const denied=await page.request.get(url.origin+'/data');
  assert.equal(denied.status(),404);
  const pageResponse=await page.goto(url.href);
  const csp=pageResponse.headers()['content-security-policy'];
  const nonce=csp.match(/script-src 'nonce-([a-f0-9]+)'/)?.[1];
  assert.ok(nonce);
  assert.ok(csp.includes("style-src 'nonce-"+nonce+"'"));
  assert.equal(await page.evaluate(()=>document.querySelector('style').nonce),nonce);
  assert.equal(await page.evaluate(()=>document.querySelector('script').nonce),nonce);
  const feed=page.locator('#feed article');
  await feed.first().waitFor();
  assert.match(await page.locator('#effects').innerText(),/first-model/);
  assert.equal(await page.locator('#usage').textContent(),'turn 1');
  const original=await feed.first().elementHandle();
  await checkStringJSON(page);
  console.log('loaded');
  await feed.nth(1).waitFor();
  assert.ok(await original.evaluate(node=>node.isConnected));
  assert.match(await page.locator('#effects').innerText(),/second-model/);
  assert.equal(await page.locator('#usage').textContent(),'turn 2');
  console.log('appended');
  await feed.first().waitFor({state:'detached'});
  assert.equal(await page.locator('#effects').textContent(),'');
  assert.match(await page.locator('#status').innerText(),/采集已关闭/);
  assert.deepEqual(streams,['application/x-ndjson']);
  assert.deepEqual(errors,[]);
} finally {
  await browser.close();
}

async function checkStringJSON(page){
  const wire=JSON.stringify({
    arguments:'{"action":"search","query":"build"}',
    text:'{"matches":[{"preview":"<b>literal</b>"}],"next_start":null}',
    error:'ERROR: invalid input\nExample: {"start":0}.',
    items:'[]', broken:'{oops}', id:'123', enabled:true, count:5, missing:null,
    answer:'### Title\n**bold**\n```bash\nls -la\n```\n> note\n<img src=x>',
    lines:'first\nsecond', literal:'abc\\ndef'
  });
  await page.route('**/raw/999',route=>route.fulfill({body:wire}));
  await page.evaluate(text=>{
    append({sequence:999,stage:'wire.response',raw_bytes:text.length,body:JSON.parse(text)},1);
  },wire);
  const card=page.locator('#feed article').last();
  const raw=card.locator(':scope > details > .json');
  await card.scrollIntoViewIfNeeded();
  await raw.locator('.reply-md').waitFor();
  assert.equal(await raw.locator('.reply-md h3').textContent(),'Title');
  assert.equal(await raw.locator('.reply-md pre').textContent(),'ls -la');
  assert.equal(await raw.locator('.reply-md img').count(),0);
  assert.equal(await raw.locator('.multiline').textContent(),'first\nsecond');
  await card.locator('.payload > summary').click();
  const preview=card.locator('.payload .json');
  await preview.locator('.str-tag').first().waitFor();
  assert.deepEqual(await preview.locator('.str-tag').allTextContents(),[...Array(4).fill('str · JSON'),'str · Markdown','str · Text']);
  assert.match(await preview.innerText(),/ERROR: invalid input/);
  assert.match(await preview.innerText(),/"start": 0/);
  assert.match(await preview.innerText(),/"id": "123"/);
  assert.equal(await preview.locator('b').count(),0);
  for(const tree of [true,false]){
    await page.locator('#tree').setChecked(tree);
    const colors=await preview.evaluate(node=>['key','string','number','boolean','null']
      .map(kind=>getComputedStyle(node.querySelector('.'+kind)).color));
    assert.equal(new Set(colors).size,5);
  }
  await page.check('#tree');
  assert.equal(await raw.locator('.str-tag').count(),6);
  await card.getByText('查看原始 JSON',{exact:true}).click();
  assert.equal(await preview.textContent(),wire);
  await card.locator('.payload').getByText('格式化',{exact:true}).click();
  await page.uncheck('#decode');
  assert.equal(await card.locator('.str-tag').count(),0);
  await page.check('#decode');
  await card.getByText('查看原文',{exact:true}).click();
  assert.equal(await raw.textContent(),wire);
  await page.evaluate(()=>{rows.get(999).node.remove();rows.delete(999);});
}
