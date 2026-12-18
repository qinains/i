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
