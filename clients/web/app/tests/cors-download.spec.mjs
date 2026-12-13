import {test,expect} from './fixtures.mjs';
import {readFile} from 'node:fs/promises';
const {version}=JSON.parse(await readFile(new URL('../../../../extensions/cors-helper/manifest.json',import.meta.url),'utf8'));
test('lninl helper packages download from localized installation instructions',async({page})=>{
    await page.goto('/');await expect(page.locator('#input')).toBeEnabled();await page.locator('#settings-btn').click();await page.locator('[data-settings-tab=appearance]').click();await page.locator('#lang-select').selectOption('zh-CN');await page.locator('[data-settings-tab=connection]').click();await page.locator('#cors-help summary').click();
    const heading=page.locator('#cors-help summary'),brand=heading.locator('.helper-brand-i');
    await expect(heading).toHaveText('lninl helper');await expect(brand).toHaveText('i');
    expect(await brand.evaluate(element=>getComputedStyle(element).color!==getComputedStyle(element.parentElement).color)).toBe(true);
    await expect(page.locator('#cors-help')).toContainText('不能修复 OPTIONS');await expect(page.locator('#cors-help')).toContainText('Xcode');
    const links=page.locator('#cors-help a[download]');await expect(links).toHaveCount(3);
    const filenames=[];
    for(const link of await links.all()){
        const waiting=page.waitForEvent('download');await link.click();const download=await waiting;
        filenames.push(download.suggestedFilename());
        expect(await download.failure()).toBeNull();
    }
    expect(filenames.sort()).toEqual(['chromium','firefox','safari'].map(browser=>`lninl-helper-${browser}-${version}.zip`));
});
