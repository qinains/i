import {test} from 'node:test';
import assert from 'node:assert/strict';
import {pinnedPreviewModule,previewDependencyPath,previewDownloader} from '../preview-dependencies.js';
const href='https://cdn.jsdelivr.net/npm/@scope/pkg@1.2.3/dist/index.mjs';
const js={'content-type':'application/javascript; charset=utf-8'};
const approval=()=>new AbortController().signal;
test('only pinned JavaScript files on supported HTTPS CDN paths qualify',async()=>{
    assert.equal(pinnedPreviewModule(new URL(href+'#view')),href);
    assert.equal(pinnedPreviewModule(new URL('https://unpkg.com/pkg@1.2.3-beta.1/dist/main.js')),'https://unpkg.com/pkg@1.2.3-beta.1/dist/main.js');
    for(const url of [
        href+'?module',href.replace('1.2.3','latest'),href.replace('1.2.3','^1.2.3'),
        href.replace('https','http'),href.replace('cdn.jsdelivr.net','cdn.jsdelivr.net:444'),
        href.replace('cdn.jsdelivr.net','cdn.jsdelivr.net.other.invalid'),
        href.replace('cdn.jsdelivr.net','user:pass@cdn.jsdelivr.net'),
        href.replace('/npm/','/gh/'),href.replace('index.mjs','index.json'),
    ])assert.equal(pinnedPreviewModule(new URL(url)),null,url);
    assert.match(await previewDependencyPath(href),/^\/preview-dependencies\/index-[a-f0-9]{64}\.js$/u);
});
test('downloads are anonymous, reject redirects, reuse identical requests, and enforce limits',async({mock})=>{
    const fetch=mock.method(globalThis,'fetch',async()=>new Response('test',{headers:js}));
    const {download,files}=previewDownloader(approval(),{maxBytes:4,maxFiles:1},key=>key);
    const path=await previewDependencyPath(href);
    assert.equal(new TextDecoder().decode((await download(href,path)).bytes),'test');
    assert.equal(await download(href,path),files.get(path));
    const [[url,options]]=fetch.mock.calls.map(call=>call.arguments);
    assert.equal(url,href);
    assert.deepEqual({...options,signal:undefined},{mode:'cors',credentials:'omit',referrerPolicy:'no-referrer',redirect:'error',signal:undefined});
    await assert.rejects(download('https://unpkg.com/other@1.2.3/index.js','/other.js'),/size or file limit/u);
    assert.equal(fetch.mock.callCount(),1);
});
test('non-JavaScript, oversized streams and rejected requests never populate the cache',async({mock})=>{
    const fetch=mock.method(globalThis,'fetch',async()=>new Response('not JS',{headers:{'content-type':'text/html'}}));
    const {download,files}=previewDownloader(approval(),{maxBytes:4,maxFiles:2},key=>key);
    const path=await previewDependencyPath(href);
    await assert.rejects(download(href,path),/Could not download/u);
    fetch.mock.mockImplementation(async()=>new Response('12345',{headers:js}));
    await assert.rejects(download(href,path),/size or file limit/u);
    fetch.mock.mockImplementation(async()=>{throw new TypeError('Network error');});
    await assert.rejects(download(href,path),/Could not download/u);
    assert.equal(files.size,0);
});
