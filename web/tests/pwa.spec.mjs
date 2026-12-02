import {test,expect} from './fixtures.mjs';
async function ready(page,url='/') {
    await page.goto(url); await expect(page.locator('#status')).toHaveText('Ready');
    await page.evaluate(async () => {await navigator.serviceWorker.ready; if (!navigator.serviceWorker.controller) await new Promise(resolve => navigator.serviceWorker.addEventListener('controllerchange',resolve,{once:true}));});
}
async function optionalPaths(page){
    return page.evaluate(async () => (await Promise.all((await caches.keys()).filter(name=>name.endsWith(':lazy'))
        .map(async name=>(await(await caches.open(name)).keys()).map(request=>new URL(request.url).pathname)))).flat());
}
test('only used languages are cached and available for offline switching',async({page,context})=>{
    await page.goto('/?lang=ja');
    await expect(page.locator('#input')).toBeEnabled();
    await page.evaluate(async()=>{await navigator.serviceWorker.ready;if(!navigator.serviceWorker.controller)await new Promise(resolve=>navigator.serviceWorker.addEventListener('controllerchange',resolve,{once:true}));});
    await expect.poll(async()=>(await optionalPaths(page)).filter(path=>path.includes('/locale-packs/'))).toEqual(['/locale-packs/ja.json']);
    await expect.poll(async()=>(await optionalPaths(page)).filter(path=>path.endsWith('.webmanifest'))).toEqual(['/manifest.ja.webmanifest']);
    await context.setOffline(true);
    await page.reload();
    await expect(page.locator('#input')).toBeEnabled();
    await expect(page.locator('#pwa-status')).toContainText('オフライン');
    expect(await page.evaluate(async()=>(await (await fetch(document.querySelector('link[rel=manifest]').href)).json()).lang)).toBe('ja');
    await page.locator('#settings-btn').click();
    await page.locator('[data-settings-tab=appearance]').click();
    await page.locator('#lang-select').selectOption('fr');
    await expect(page.locator('#config-status')).toHaveText('この言語は現在利用できません。');
    await expect(page.locator('#lang-select')).toHaveValue('ja');
    await context.setOffline(false);
    await page.locator('#lang-select').selectOption('fr');
    await expect(page.locator('html')).toHaveAttribute('lang','fr');
    await expect.poll(async()=>(await optionalPaths(page)).filter(path=>path.includes('/locale-packs/')).sort()).toEqual(['/locale-packs/fr.json','/locale-packs/ja.json']);
    await expect.poll(async()=>(await optionalPaths(page)).filter(path=>path.endsWith('.webmanifest')).sort()).toEqual(['/manifest.fr.webmanifest','/manifest.ja.webmanifest']);
    await context.setOffline(true);
    await page.locator('#lang-select').selectOption('ja');
    await expect(page.locator('#pwa-status')).toContainText('オフライン');
    await page.locator('#lang-select').selectOption('fr');
    await expect(page.locator('#pwa-status')).toContainText('Hors ligne');
});
test('PWA caches only static resources; offline WASM, OPFS and ZIP work at a subpath', async ({page,context}) => {
    const optional=/locale-packs|THIRD_PARTY_LICENSES|plugins\/vendor\/NOTICE|harness-cors-helper-.*\.zip|validator|\.hplugin\.zip/u;
    const startupRequests=[];
    page.on('request',request=>startupRequests.push(new URL(request.url()).pathname));
    await ready(page,'/sub/');
    await page.locator('#file-input').setInputFiles({name:'offline.txt',mimeType:'text/plain',buffer:Buffer.from('offline workspace')});
    await expect(page.locator('#file-list')).toContainText('offline.txt');
    await page.locator('#settings-btn').click();await page.locator('#base-url').fill('http://127.0.0.1:4173/mock/v1');await page.locator('#model').fill('fixture');await page.locator('#api-key').fill('PRIVATE_KEY'); await page.locator('#remember-config').check();await page.locator('#save-config').click();await page.locator('#close-settings').click();
    const urls = await page.evaluate(async () => (await Promise.all((await caches.keys()).map(async name => (await (await caches.open(name)).keys()).map(r => r.url)))).flat());
    expect(urls.length).toBeGreaterThan(10); expect(urls.every(url => !/api\/|PRIVATE_KEY|test-pwa|mock/u.test(url))).toBeTruthy();
    expect(startupRequests.filter(path=>optional.test(path))).toEqual([]);
    expect(urls.filter(url=>optional.test(url))).toEqual([]);
    expect(urls.some(url=>new URL(url).pathname==='/sub/plugins/vendor/cordis.js')).toBe(true);
    expect(await page.evaluate(async ()=>(await fetch('./plugins/vendor/NOTICE')).ok)).toBe(true);
    await context.setOffline(true); await page.reload();
    await expect(page.locator('#status')).toHaveText('Ready'); await expect(page.locator('#file-list')).toContainText('offline.txt');
    const core=await page.evaluate(async()=>{
        const {Context,Service}=await import('./plugins/vendor/cordis.js');
        const response=await fetch('./plugins/vendor/NOTICE'),notice=await response.text();
        const root=new Context();await root.fiber.dispose();
        return {context:typeof Context,service:typeof Service,notice:response.ok&&notice.includes('911b19dc13d7c48475ac015682be4d6677d31491')&&notice.includes('Permission is hereby granted')};
    });
    expect(core).toEqual({context:'function',service:'function',notice:true});
    await expect(page.locator('#pwa-status')).toContainText('Offline');
    const download = page.waitForEvent('download'); await page.locator('#btn-download').click(); await download;
    await page.locator('#input').fill('ask AI'); await page.locator('#input').press('Enter');
    await expect(page.locator('#global-error')).toContainText('Offline: the unsent message and attachments are retained.');
    await expect(page.locator('#input')).toHaveValue('ask AI');
});
test('offline subpath PWA previews persisted local ES modules without runtime downloads',async({page,context})=>{
    await ready(page,'/sub/');await page.evaluate(async()=>{const fs=await import('./platform.js'),root=await fs.opfsOpen();for(const [path,text]of Object.entries({'index.html':'<p></p><script type="module" src="js/app.js"></script>','js/app.js':`import {message} from './lib.js'; document.querySelector('p').textContent=message;`,'js/lib.js':`export const message='Offline modules';`}))await fs.opfsWrite(root,path,new TextEncoder().encode(text));});
    await context.setOffline(true);await page.reload();await expect(page.locator('#status')).toHaveText('Ready');await page.locator('#btn-preview').click();page.once('dialog',dialog=>dialog.accept());await page.locator('#preview-scripts').check();await expect(page.frameLocator('#preview-frame').locator('p')).toHaveText('Offline modules');await expect(page.locator('#preview-frame')).toHaveAttribute('sandbox','allow-scripts');
});
test('updates fail safely on missing assets and wait for idle tabs before activation', async ({page,context}) => {
    await ready(page); const original = await page.evaluate(() => navigator.serviceWorker.controller.scriptURL);
    const other = await context.newPage(); await ready(other);
    try {
        await page.request.get('/test-pwa-state?version=broken&missing=1');
        await page.evaluate(async () => {const r = await navigator.serviceWorker.getRegistration(); await r.update(); if (r.installing) await new Promise(resolve => r.installing.addEventListener('statechange',function changed() {if (this.state === 'redundant' || this.state === 'installed') resolve();}));});
        expect(await page.evaluate(async () => !!(await navigator.serviceWorker.getRegistration()).waiting)).toBe(false);
        expect(await page.evaluate(() => navigator.serviceWorker.controller.scriptURL)).toBe(original);
        await page.request.get('/test-pwa-state?version=next');
        await page.evaluate(async () => {await (await navigator.serviceWorker.getRegistration()).update();});
        await expect(page.locator('#btn-update')).toBeVisible();
        await other.locator('#btn-new-session').click();await other.locator('#settings-btn').click();await other.locator('#base-url').fill('http://127.0.0.1:4173/mock/v1'); await other.locator('#model').fill('fixture');await other.locator('#save-config').click();await other.locator('#close-settings').click();
        await other.locator('#input').fill('STREAM'); await other.locator('#input').press('Enter'); await expect(other.locator('#output')).toContainText('First visible');
        await page.locator('#btn-update').click(); await expect(page.locator('#pwa-status')).toContainText('postponed');
        await expect(other.locator('#status')).toHaveText('Processing...');
        await other.locator('#btn-cancel').click(); await expect(other.locator('#status')).toHaveText('Ready');
        const reload = page.waitForEvent('load'); await page.locator('#btn-update').click(); await reload;
        await expect(page.locator('#status')).toHaveText('Ready');
        const names = await page.evaluate(() => caches.keys()); expect(names.some(name => name.endsWith('fixture-next'))).toBeTruthy();
    } finally {await page.request.get('/test-pwa-state'); await other.close();}
});
test('root update never locks another installed PWA sub-scope', async ({page,context}) => {
    await ready(page);
    const sub = await context.newPage(); await ready(sub,'/sub/');
    try {
        await page.request.get('/test-pwa-state?version=root-only');
        await page.evaluate(async () => {await (await navigator.serviceWorker.getRegistration()).update();});
        await expect(page.locator('#btn-update')).toBeVisible();
        const outcome = Promise.race([
            page.waitForEvent('load',{timeout:10000}).then(() => 'applied').catch(() => 'timeout'),
            page.locator('#pwa-status').filter({hasText:'Update postponed'}).waitFor({timeout:10000}).then(() => 'postponed').catch(() => 'timeout'),
        ]);
        await page.locator('#btn-update').click();
        const result = await outcome; expect(result).not.toBe('timeout');
        if (result === 'postponed') await expect(page.locator('#pwa-status')).toContainText('Close all app tabs');
        await expect(page.locator('#status')).toHaveText('Ready');
        await expect(sub.locator('#input')).toBeEnabled();
        expect(await sub.evaluate(() => navigator.serviceWorker.controller.scriptURL)).toContain('/sub/service-worker.js');
    } finally {await page.request.get('/test-pwa-state'); await sub.close();}
});
