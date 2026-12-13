import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp,readFile,rm,writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {firefox} from '../../clients/web/app/node_modules/playwright/index.mjs';

const profile=await mkdtemp(join(tmpdir(),'harness-firefox-'));
const uuid='8dcd3ee7-1156-4b48-ac5d-fad45051bf4b';
const staged=new URL('../../dist/cors-helper/firefox/',import.meta.url);
const read=(url)=>readFile(url,'utf8').then(JSON.parse);
let child,socket;
try{
    const manifest=await read(new URL('manifest.json',staged));
    const id=manifest.browser_specific_settings.gecko.id;
    await writeFile(join(profile,'user.js'),`user_pref("intl.accept_languages", "ar-SA, ar");
user_pref("extensions.webextensions.uuids", ${JSON.stringify(JSON.stringify({[id]:uuid}))});
`);
    // Use Firefox's test-only privileged-page navigation with a fresh profile.
    child=spawn(firefox.executablePath(),['--headless','--no-remote','--profile',profile,
        '--remote-debugging-port','0','--remote-allow-system-access','about:blank'],{stdio:['ignore','pipe','pipe']});
    const endpoint=await new Promise((resolve,reject)=>{
        let log='';
        const timer=setTimeout(()=>reject(new Error(`Firefox did not start: ${log}`)),10000);
        const scan=chunk=>{
            log+=chunk;
            const match=log.match(/WebDriver BiDi listening on (ws:\/\/(?:127\.0\.0\.1|localhost):\d+)/u);
            if(match){clearTimeout(timer);resolve(match[1]);}
        };
        child.stdout.on('data',scan);child.stderr.on('data',scan);
        child.once('error',error=>{clearTimeout(timer);reject(error);});
        child.once('exit',()=>{clearTimeout(timer);reject(new Error(log));});
    });
    socket=new WebSocket(`${endpoint}/session`);
    await once(socket,'open');
    let sequence=0;
    const call=(method,params)=>new Promise((resolve,reject)=>{
        const id=++sequence;
        const timeout=setTimeout(()=>{socket.removeEventListener('message',receive);reject(new Error(`Firefox BiDi timed out: ${method}`));},10000);
        const receive=({data})=>{
            const response=JSON.parse(data);
            if(response.id!==id)return;
            clearTimeout(timeout);socket.removeEventListener('message',receive);
            if(response.type==='error')reject(new Error(`${method}: ${response.message}`));
            else resolve(response.result);
        };
        socket.addEventListener('message',receive);
        socket.send(JSON.stringify({id,method,params}));
    });
    const session=await call('session.new',{capabilities:{alwaysMatch:{}}});
    assert.equal((await call('webExtension.install',{extensionData:{type:'path',path:fileURLToPath(staged)}})).extension,id);
    const {contexts:[{context}]}=await call('browsingContext.getTree',{});
    await call('browsingContext.navigate',{context,url:`moz-extension://${uuid}/popup.html`,wait:'complete'});
    const evaluated=await call('script.evaluate',{target:{context},awaitPromise:true,expression:`(async()=>JSON.stringify({
        lang:document.documentElement.lang,dir:document.documentElement.dir,
        label:document.getElementById('enable').textContent,urlDir:document.getElementById('endpoint').dir,
        description:browser.runtime.getManifest().description,localized:browser.i18n.getMessage('extensionDescription'),
        granted:await browser.permissions.contains({origins:['http://127.0.0.1/*']}),
        rules:(await browser.declarativeNetRequest.getSessionRules()).length
    }))()`});
    assert.equal(evaluated.type,'success',JSON.stringify(evaluated));
    const result=JSON.parse(evaluated.result.value),ar=await read(new URL('./locales/ar.json',import.meta.url));
    assert.deepEqual([result.lang,result.dir,result.label,result.urlDir],['ar','rtl',ar.enable,'ltr']);
    assert.ok(result.localized);assert.equal(result.description,result.localized);
    assert.equal(result.granted,false);assert.equal(result.rules,0);
    await call('webExtension.uninstall',{extension:id});
    console.log(`PASS Firefox ${session.capabilities.browserVersion}: Arabic popup, native description, opt-in permissions and empty session rules`);
}finally{
    socket?.close();
    if(child?.pid&&child.exitCode===null&&child.signalCode===null){
        const exit=once(child,'exit');child.kill();await exit;
    }
    await rm(profile,{recursive:true,force:true});
}
