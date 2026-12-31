import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {mkdtemp,rm,mkdir} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {chromium,webkit} from '../clients/web/app/node_modules/playwright/index.mjs';
import {checkSiteThemes,checkWorkspacePluginTheme} from './theme-check.mjs';

const browsers={chromium,webkit},requested=process.argv[2];
if(requested&&!Object.hasOwn(browsers,requested))throw new Error('Expected chromium or webkit');
const origin=process.env.SITE_TEST_ORIGIN||'http://localhost:8090';
async function checkEarlySearch(page){
    const query='Manage sign-in plugins with i',input=page.locator('#search'),results=page.locator('#search-results');
    const script=origin+'/assets/site.js',index=origin+'/en/search-index.json';
    for(const action of ['clear','blur','search']){
        // Hold the module, not the input, so the first keystrokes really precede initialization.
        let release,requests=0;
        const gate=new Promise(resolve=>{release=resolve;});
        const hold=async route=>{await gate;await route.continue();};
        const count=request=>{if(request.url()===index)requests++;};
        page.on('request',count);
        await page.route(script,hold);
        try{
            await page.goto(origin+'/en/downloads/',{waitUntil:'commit'});
            await input.fill(query);
            if(action==='clear')await input.clear();
            if(action==='blur')await input.blur();
            assert.equal(requests,0);
            release();
            await page.waitForLoadState('load');
            assert.equal(await input.inputValue(),action==='clear'?'':query);
            if(action==='search'){
                await results.locator('a[href="/docs/chatgpt-login/en/"]').waitFor({timeout:5000});
                assert.equal(requests,1);
                await input.press('Escape');
            }else assert.equal(requests,0);
            assert.ok(await results.isHidden());
        }finally{
            release();
            await page.unroute(script,hold);
            page.off('request',count);
        }
    }
}
async function checkPublishedAssets(page){
    const manifest=await page.request.get(origin+'/downloads/cors-helper.json');
    assert.ok(manifest.ok());
    const {packages}=await manifest.json();
    const links=await page.locator('#cors-help a[download]').evaluateAll(items=>items.map(item=>item.href));
    assert.equal(packages.length,3);
    for(const {file,sha256} of packages){
        const published=origin+'/downloads/'+file;
        const workbench=[published,origin+'/app/downloads/'+file].find(url=>links.includes(url));
        assert.ok(workbench,`Missing workbench link for ${file}`);
        for(const url of new Set([published,workbench])){
            const response=await page.request.get(url);
            assert.ok(response.ok(),url);
            assert.equal(createHash('sha256').update(await response.body()).digest('hex'),sha256,file);
        }
    }
    const wasm=await page.request.get(origin+'/app/pkg/i_bg.wasm');
    assert.ok(wasm.ok());
    assert.match(wasm.headers()['content-type'],/^application\/wasm(?:;|$)/i);
}
async function checkInstalledWorkspace(context,page){
    await page.goto(origin+'/app/?lang=ja');
    await page.locator('#input:not(:disabled)').waitFor();
    await page.locator('#settings-btn').click();
    await page.locator('[data-settings-tab=appearance]').click();
    await page.locator('#lang-select').selectOption('fr');
    // Selecting an option does not wait for its on-demand language pack.
    await page.locator('html[lang=fr] link[rel=manifest][href$="/manifest.fr.webmanifest"]').waitFor({state:'attached'});
    const cdp=await context.newCDPSession(page);
    const {manifest,data}=await cdp.send('Page.getAppManifest');
    const manifestId=manifest.id;
    assert.equal(JSON.parse(data).name,'Espace de travail Harness');
    // Install from the page whose localized manifest was just verified.
    await cdp.send('PWA.install',{manifestId});
    try{
        await cdp.send('PWA.changeAppUserSettings',{manifestId,displayMode:'standalone'});
        for(let launch=0;launch<2;launch++){
            const [window]=await Promise.all([context.waitForEvent('page'),cdp.send('PWA.launch',{manifestId})]);
            try{
                await window.locator('#input:not(:disabled)').waitFor();
                assert.equal(window.url(),origin+'/app/');
                assert.equal(await window.locator('html').getAttribute('lang'),'fr');
                assert.ok(await window.evaluate(()=>matchMedia('(display-mode:standalone)').matches));
            }finally{await window.close();}
        }
    }finally{
        let timer;
        try{await Promise.race([cdp.send('PWA.uninstall',{manifestId}),new Promise((_,reject)=>{
            timer=setTimeout(()=>reject(new Error('PWA uninstall did not acknowledge')),15000);
        })]);}finally{clearTimeout(timer);}
    }
    console.log('PASS chromium: installed and reopened the standalone workspace without losing the language preference');
}
const profile=await mkdtemp(join(tmpdir(),'lninl-site-'));
await mkdir(new URL('../dist/site-screenshots/',import.meta.url),{recursive:true});
try{
    for(const [name,browser]of Object.entries(requested?{[requested]:browsers[requested]}:browsers)){
        const checkPwa=name==='chromium'&&process.env.SITE_TEST_SKIP_PWA!=='1';
        const context=await browser.launchPersistentContext(join(profile,name),{...(checkPwa?{channel:'chromium'}:{}),headless:true,viewport:{width:1440,height:1000}}),page=await context.newPage(),errors=[];
        page.on('pageerror',error=>errors.push(error.message));
        try{
            await checkEarlySearch(page);
            await checkSiteThemes(page,origin);
            await page.goto(origin+'/');await page.getByRole('heading',{name:/你的工具/}).waitFor();
            await page.screenshot({path:new URL(`../dist/site-screenshots/${name}-home.png`,import.meta.url).pathname,fullPage:true});
            await page.locator('#search').fill('harness-wasm-v1');await page.locator('#search-results a').first().waitFor();
            await page.goto(origin+'/docs/plugin-development/');assert.ok(await page.locator('article').textContent().then(text=>text.includes('hplugin.zip')));
            assert.equal(await page.locator('a[rel=canonical]').count(),0);
            await page.setViewportSize({width:390,height:844});await page.reload();assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
            await page.locator('.docs-menu summary').first().click();await page.getByRole('navigation',{name:'文档',exact:true}).waitFor();
            await page.screenshot({path:new URL(`../dist/site-screenshots/${name}-docs-mobile.png`,import.meta.url).pathname,fullPage:false});
            await page.goto(origin+'/');
            await page.locator('.language-menu summary').click();
            await page.locator('.language-menu a[hreflang=en]').click();
            await page.getByRole('heading',{name:/Your tools\. Your model\./}).waitFor();
            await page.locator('header a[href="/en/downloads/"]').click();
            await page.getByRole('heading',{name:'Download the native client'}).waitFor();
            await page.locator('header a[href="/en/plugins/"]').click();
            await page.getByRole('heading',{name:'Browser plugin catalog'}).waitFor();
            const sha='a'.repeat(64), catalog='https://qinains.github.io/i-plugins/index.json';
            const plugin={id:'example.test',name:'Test plugin',version:'1.0.0',description:'Synthetic fixture',repository:'https://github.com/example/test',source_revision:'b'.repeat(40),license:'MIT',package:{url:`https://qinains.github.io/i-plugins/packages/${sha}.hplugin.zip`,sha256:sha,size:1},permissions:{workspace:'read',storage:false}};
            let catalogStatus=200;
            await page.route(catalog,route=>route.fulfill({status:catalogStatus,headers:{'access-control-allow-origin':'*'},json:{schema_version:1,plugins:[plugin]}}));
            await page.getByRole('button',{name:'Load catalog'}).click();
            await page.getByText('Plugins loaded: 1.').waitFor();
            await page.getByText('Read workspace files · No private storage').waitFor();
            catalogStatus=503;
            await page.getByRole('button',{name:'Load catalog'}).click();
            await page.getByText(/Could not load the catalog/).waitFor();
            await page.locator('#search').fill('Manage sign-in plugins with i');
            await page.locator('#search-results a[href="/docs/chatgpt-login/en/"]').click();
            await page.getByRole('heading',{name:'Manage sign-in plugins with i'}).waitFor();
            await page.locator('header a[href="/en/docs/"]').click();
            await page.getByRole('heading',{name:'Quick start'}).waitFor();
            await page.locator('main a[href="/en/docs/deployment/"]').click();
            await page.getByRole('heading',{name:'Install and configure the native client'}).waitFor();
            assert.equal(await page.locator('#main-source').getAttribute('lang'),'en');
            await page.goto(origin+'/docs/chatgpt-login/en/');
            await page.locator('.language-menu summary').click();
            await page.locator('.language-menu a[hreflang=ar]').click();
            await page.waitForURL('**/docs/chatgpt-login/ar/',{waitUntil:'load'});
            assert.equal(await page.locator('html').getAttribute('dir'),'rtl');
            assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
            await page.locator('header a[href="/ar/"]').click();
            await page.waitForURL('**/ar/',{waitUntil:'load'});
            await page.getByRole('heading',{name:/أدواتك، ونموذجك/}).waitFor();
            assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
            await page.locator('header a[href="/app/?lang=ar"]').click();await page.locator('#input:not(:disabled)').waitFor({timeout:20000});
            assert.equal(await page.locator('html').getAttribute('lang'),'ar');
            await page.locator('#settings-btn').click();await page.locator('#cors-help summary').click();
            await checkPublishedAssets(page);
            await page.goto(origin+'/ar/plugins/');
            await page.locator('a[href^="/app/?view=plugins"]').click();
            await page.locator('#plugins-modal[open]').waitFor();
            assert.equal(await page.locator('html').getAttribute('lang'),'ar');
            await checkWorkspacePluginTheme(page);
            assert.deepEqual(errors,[]);console.log(`PASS ${name}: localized navigation, search, catalog, RTL, WASM MIME and extension download checksums`);
            if(checkPwa)await checkInstalledWorkspace(context,page);
        }finally{await context.close();}
    }
}finally{await rm(profile,{recursive:true,force:true});}
