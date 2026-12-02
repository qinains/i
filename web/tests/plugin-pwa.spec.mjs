import {test,expect} from './fixtures.mjs';
import {pluginPackage} from './plugin-fixtures.mjs';
import {corsDownloads} from '../cors-downloads.js';
test('plugin PWA preserves installed packages and grants through an update and offline subpath reload',async({page,context})=>{
    await page.goto('/sub/');await expect(page.locator('#status')).toHaveText('Ready');await page.evaluate(async()=>{await navigator.serviceWorker.ready;if(!navigator.serviceWorker.controller)await new Promise(r=>navigator.serviceWorker.addEventListener('controllerchange',r,{once:true}));});
    await page.evaluate(async bytes=>{
        const {openPluginStore}=await import('./plugins/store.js'),{PluginManager}=await import('./plugins/manager.js'),{inspectPluginPackage}=await import('./plugins/runner.js'),fs=await import('./platform.js');
        await fs.opfsWrite(await fs.opfsOpen(),'offline.txt',new TextEncoder().encode('offline plugin'));
        const s=await openPluginStore(),m=new PluginManager({store:s,inspectPackage:inspectPluginPackage}),p=await m.install(await m.preview(new Uint8Array(bytes)));await m.enable('default',p.id,{workspace:'read',storage:false});s.close();
    },await pluginPackage());
    const cachePrefix=`harness-pwa:${new URL('/sub/',page.url()).href}:`;
    const prompt='plugin-pkg/builtin.prompts-1.0.0.hplugin.zip',license='THIRD_PARTY_LICENSES.txt';
    const retained=[prompt,corsDownloads.chromium];
    await page.evaluate(async({prefix,retained,license})=>{
        const names=(await caches.keys()).filter(name=>name.startsWith(prefix)),core=await caches.open(names.find(name=>!name.endsWith(':lazy')));
        const lazy=await caches.open(names.find(name=>name.endsWith(':lazy')));
        for(const path of retained){
            const url=new URL(path,location.href);
            if(await core.match(url.href)||await lazy.match(url.href))throw new Error('Unused asset cached on first load');
            // Move a verified response into the core cache to simulate an older release.
            await core.put(url.href,await fetch(url));
            await lazy.delete(url.href);
        }
        await core.put(new URL(license,location.href).href,new Response('old bytes'));
    },{prefix:cachePrefix,retained,license});
    try {
        await page.request.get('/test-pwa-state?version=plugin-storage');
        await page.evaluate(async()=>{await (await navigator.serviceWorker.getRegistration()).update();});
        await expect(page.locator('#btn-update')).toBeVisible();
        // Leaving the scope releases the old worker without changing the origin's storage.
        await page.goto('/commands.json');
        await expect.poll(()=>page.evaluate(async prefix=>(await self.caches.keys()).filter(name=>name.startsWith(prefix)&&!name.endsWith(':lazy')),cachePrefix)).toEqual([cachePrefix+'fixture-plugin-storage']);
    } finally {await page.request.get('/test-pwa-state');}
    await context.setOffline(true);await page.goto('/sub/?view=plugins&lang=en');
    await expect(page.locator('#plugins-modal')).toBeVisible();
    await expect(page.locator('[data-plugin-id="example.word-count"]')).toContainText('Enabled');
    const result=await page.evaluate(async()=>{
        const {openPluginStore}=await import('./plugins/store.js'),{PluginManager}=await import('./plugins/manager.js'),{inspectPluginPackage,createPluginRun}=await import('./plugins/runner.js'),{createPluginBroker}=await import('./plugins/broker.js');
        const s=await openPluginStore(),m=new PluginManager({store:s,inspectPackage:inspectPluginPackage});
        const result=await m.withSnapshot('default',async snapshot=>{const descriptor=snapshot.tools[0],bytes=await m.loadModule(descriptor);const broker=createPluginBroker({snapshot,descriptor,store:s,context:{workspaceId:'default',sessionId:'offline',mode:'auto',signal:new AbortController().signal,pauseBudget:()=>{}}});return createPluginRun({descriptor,bytes,request:{id:'offline',event:'tool',workspace_id:'default',data:{name:'count_words',arguments:{path:'offline.txt'}}},onHostCall:broker}).result;});s.close();return JSON.parse(result.output);
    });
    expect(result).toEqual({characters:14,words:2});
    const urls=await page.evaluate(async()=>(await Promise.all((await caches.keys()).map(async name=>(await(await caches.open(name)).keys()).map(r=>new URL(r.url).pathname)))).flat());
    for(const path of retained)expect(urls).toContain('/sub/'+path);
    expect(urls).not.toContain('/sub/'+license);
    expect(urls).toContain('/sub/plugin-pkg/validator_bg.wasm');
    expect(urls.some(path=>path.endsWith('/offline.txt'))).toBe(false);
    await page.locator('#inspect-builtin-prompts').click();
    await expect(page.locator('#plugin-preview')).toContainText('builtin.prompts');
    const lazy=await page.evaluate(async prefix=>{
        const cache=await caches.open(prefix+'fixture-plugin-storage:lazy');
        return (await cache.keys()).map(request=>new URL(request.url).pathname);
    },cachePrefix);
    for(const path of retained)expect(lazy).toContain('/sub/'+path);
});
