import {test,expect} from './fixtures.mjs';
import {pluginPackage} from './plugin-fixtures.mjs';
test('a package selected while the initial registry refresh is pending is not discarded',async({page})=>{
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');
    await page.evaluate(async()=>{
        const {PluginManager}=await import('/plugins/manager.js'),list=PluginManager.prototype.list;
        const gate=new Promise(resolve=>{window.releasePluginList=resolve;});
        PluginManager.prototype.list=async function(){window.pluginListPending=true;await gate;return list.call(this);};
    });
    await page.locator('#plugins-btn').click();
    await expect.poll(()=>page.evaluate(()=>window.pluginListPending)).toBe(true);
    await page.locator('#plugin-file').setInputFiles({name:'count.hplugin.zip',mimeType:'application/zip',buffer:Buffer.from(await pluginPackage())});
    await page.evaluate(()=>window.releasePluginList());
    await expect(page.locator('#plugin-preview')).toContainText('Unverified publisher');
});
test('plugin UI requests persistent storage without blocking installation or grant restoration',async({page})=>{
    await page.addInitScript(()=>{
        window.storageRequests=0;
        Object.defineProperty(Object.getPrototypeOf(navigator.storage),'persist',{value:async()=>{window.storageRequests++;throw new Error('test permission failure');}});
    });
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');await page.locator('#plugins-btn').click();
    await page.locator('#plugin-file').setInputFiles({name:'count.hplugin.zip',mimeType:'application/zip',buffer:Buffer.from(await pluginPackage())});
    await expect(page.locator('#plugin-preview')).toContainText('Unverified publisher');
    expect(await page.evaluate(()=>window.storageRequests)).toBe(0);
    await page.locator('#plugin-install').click();
    const card=page.locator('[data-plugin-id="example.word-count"]');await expect(card).toContainText('Disabled');
    expect(await page.evaluate(()=>window.storageRequests)).toBe(1);
    page.once('dialog',d=>d.accept());await card.locator('[data-plugin-action=enable]').click();await expect(card).toContainText('Enabled');
    await page.reload();await expect(page.locator('#status')).toHaveText('Ready');await page.locator('#plugins-btn').click();await expect(card).toContainText('Enabled');
    page.once('dialog',d=>d.accept());await card.locator('[data-plugin-action=uninstall]').click();await expect(card).toHaveCount(0);
});
test('plugin UI Chinese controls fit phone and never render manifest names as HTML',async({page})=>{
    await page.setViewportSize({width:320,height:812});await page.goto('/?lang=zh-CN');await expect(page.locator('#status')).toHaveText('就绪');
    const opener=page.locator('header #plugins-btn');
    await expect(opener).toHaveText('插件');
    await page.locator('#settings-btn').click();await expect(page.locator('#settings-modal [data-settings-tab]')).toHaveCount(4);await page.locator('#close-settings').click();
    await opener.click();await expect(page.getByRole('dialog',{name:'插件'})).toBeVisible();
    await expect(page.locator('#inspect-builtin-prompts')).toHaveText('查看内置提示词管理器');
    await page.locator('#plugin-file').setInputFiles({name:'count.hplugin.zip',mimeType:'application/zip',buffer:Buffer.from(await pluginPackage({name:'<img src=x onerror="window.pluginXSS=1">'}))});await expect(page.locator('#plugin-preview')).toContainText('未验证发布者');
    expect(await page.locator('#plugin-preview img').count()).toBe(0);expect(await page.evaluate(()=>window.pluginXSS)).toBeUndefined();
    for(const selector of ['header','#plugins-modal','#plugin-panel'])expect(await page.locator(selector).evaluate(element=>element.scrollWidth<=element.clientWidth+1)).toBe(true);
    await page.keyboard.press('Escape');await expect(page.locator('#plugins-modal')).not.toBeVisible();await expect(opener).toBeFocused();
});
