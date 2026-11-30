import {test,expect} from './fixtures.mjs';

test('an unconfigured send keeps the draft and offers actionable connection settings',async({page})=>{
    const modelRequests=[];
    page.on('request',request=>{if(request.url().endsWith('/chat/completions'))modelRequests.push(request.url());});
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');
    await page.locator('#input').fill('keep the first task');
    await page.locator('#btn-send').click();
    const error=page.locator('#global-error');
    await expect(error).toContainText('The API URL is missing or invalid');
    await expect(page.locator('#input')).toHaveValue('keep the first task');
    await error.getByRole('button',{name:'Open connection settings'}).click();
    await expect(page.locator('#settings-modal')).toBeVisible();
    await expect(page.locator('#base-url')).toBeFocused();
    await expect(page.locator('#base-url')).toHaveAttribute('aria-invalid','true');
    await page.locator('#base-url').fill(new URL('/mock/v1',page.url()).href);
    await page.locator('#model').fill('fixture');
    await page.locator('#save-config').click();
    await expect(error).toBeHidden();
    await page.locator('#close-settings').click();
    await expect(page.locator('#input')).toHaveValue('keep the first task');
    expect(modelRequests).toHaveLength(0);
});

test('browser language guides a first visit without overriding a saved preference',async({page})=>{
    await page.addInitScript(()=>Object.defineProperty(navigator,'languages',{value:['zh-Hant-HK','en']}));
    await page.goto('/');
    await expect(page.locator('html')).toHaveAttribute('lang','zh-TW');
    await page.evaluate(()=>localStorage.setItem('i_lang','ja'));
    await page.reload();
    await expect(page.locator('html')).toHaveAttribute('lang','ja');
});

test('the full language catalog restores Arabic direction and follows an explicit switch back',async({page})=>{
    await page.addInitScript(()=>localStorage.setItem('i_lang','ar'));
    await page.goto('/');
    await expect(page.locator('html')).toHaveAttribute('dir','rtl');
    await page.locator('#settings-btn').click();
    await page.locator('[data-settings-tab=appearance]').click();
    await expect(page.locator('#lang-select option')).toHaveCount(17);
    await page.locator('#lang-select').selectOption('en');
    await expect(page.locator('html')).toHaveAttribute('dir','ltr');
});
