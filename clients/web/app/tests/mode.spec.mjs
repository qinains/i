import {test,expect} from './fixtures.mjs';
async function command(page,text){await page.locator('#input').fill(text);await page.locator('#input').press('Enter');}
test('mode is session scoped, saved, and auto does not bypass script confirmation',async({page})=>{
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');await expect(page.locator('#execution-mode')).toHaveValue('ask');await command(page,'/mode auto');await expect(page.locator('#execution-mode')).toHaveValue('auto');await expect(page.locator('#output')).toContainText('Mode: auto');await page.reload();await expect(page.locator('#execution-mode')).toHaveValue('auto');await page.locator('#btn-new-session').click();await expect(page.locator('#execution-mode')).toHaveValue('ask');await page.locator('#session-tabs [role=tab]').first().click();await expect(page.locator('#execution-mode')).toHaveValue('auto');
    await page.evaluate(async()=>{const fs=await import('/platform.js');await fs.opfsWrite(await fs.opfsOpen(),'index.html',new TextEncoder().encode('<h1>Safe</h1><script>document.querySelector("h1").textContent="Unsafe"</script>'));});await page.locator('#btn-preview').click();page.once('dialog',dialog=>dialog.dismiss());await page.locator('#preview-scripts').click();await expect(page.locator('#preview-scripts')).not.toBeChecked();await expect(page.frameLocator('#preview-frame').locator('h1')).toHaveText('Safe');
});
test('a failed attempt to enable auto leaves the session in ask mode',async({page})=>{
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    await page.evaluate(()=>{
        const put=IDBObjectStore.prototype.put;
        IDBObjectStore.prototype.put=function(value,...args){
            if(this.name==='sessions'&&value.mode==='auto'){
                IDBObjectStore.prototype.put=put;
                this.transaction.abort();
                throw new DOMException('Injected mode change failure','QuotaExceededError');
            }
            return put.call(this,value,...args);
        };
    });
    await command(page,'/mode auto');
    await expect(page.locator('#save-status')).toHaveText('Save failed');
    await expect(page.locator('#execution-mode')).toHaveValue('ask');
    await command(page,'/mode status');
    await expect(page.locator('#output')).toContainText('Mode: ask');
    await expect(page.locator('#save-status')).toHaveText('Saved');
});

test('auto approves allowed model writes while ask still requires approval and pending approvals are not auto-resolved',async({page})=>{
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');await page.locator('#settings-btn').click();await page.locator('#protocol').selectOption('anthropic');await page.locator('#base-url').fill('http://127.0.0.1:4173/mock/v1');await page.locator('#model').fill('fixture');await page.locator('#api-key').fill('TEST_ANTHROPIC_KEY');await page.locator('#save-config').click();await page.locator('#close-settings').click();
    await command(page,'/mode auto');await command(page,'ANTHROPIC_MAKE');await expect(page.locator('#output')).toContainText('Anthropic done.');await expect(page.locator('#approval-panel')).toBeHidden();await page.locator('#btn-new-session').click();await expect(page.locator('#execution-mode')).toHaveValue('ask');await command(page,'ANTHROPIC_MAKE');await expect(page.locator('#approval-panel')).toBeVisible();page.once('dialog',dialog=>dialog.accept());await page.locator('#execution-mode').selectOption('auto');await expect(page.locator('#approval-panel')).toBeVisible();await page.locator('#deny').click();await expect(page.locator('#status')).toHaveText('Ready');
    await command(page,'ANTHROPIC_BAD_BATCH');await expect(page.locator('#output')).toContainText('unsupported Anthropic tool');await expect(page.locator('#approval-panel')).toBeHidden();
});
