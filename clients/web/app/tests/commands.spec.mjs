import {test,expect} from './fixtures.mjs';
async function start(page){await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');}
test('multiline composer grows and Shift+Enter never accepts a suggestion',async({page})=>{
    const errors=[];
    page.on('pageerror',error=>errors.push(error.message));
    await start(page);
    const input=page.locator('#input');
    await input.fill('/mo');
    const height=(await input.boundingBox()).height;
    await input.press('Shift+Enter');
    await expect(input).toHaveValue('/mo\n');
    await expect(page.locator('#command-menu')).toBeHidden();
    expect((await input.boundingBox()).height).toBeGreaterThan(height);
    await input.fill('/help');
    await input.dispatchEvent('compositionstart');
    await input.press('Enter');
    await expect(input).not.toHaveValue('');
    await input.dispatchEvent('compositionend');
    await input.fill('/help');
    await input.press('Enter');
    await expect(input).toHaveValue('');
    await expect.poll(async()=>(await input.boundingBox()).height).toBe(height);
    await input.fill('Long draft '.repeat(24));
    const wide=(await input.boundingBox()).height;
    await page.setViewportSize({width:390,height:844});
    await expect.poll(async()=>(await input.boundingBox()).height).toBeGreaterThan(wide);
    expect(errors).toEqual([]);
});
test('completed command keeps the default and subcommands visible without adding a space',async({page})=>{
    await start(page);
    const input=page.locator('#input'),menu=page.locator('#command-menu');
    await input.fill('/mo');
    await input.press('Tab');
    await expect(input).toHaveValue('/mode');
    await expect(menu.locator('strong')).toHaveText(['/mode','/mode ask','/mode auto','/mode status']);
    await input.press('Enter');
    await expect(input).toHaveValue('');
    await expect(menu).toBeHidden();
});
test('slash menu filters, completes without executing, and supports Escape, IME and phone taps',async({page})=>{
    await start(page);const input=page.locator('#input'),menu=page.locator('#command-menu');await input.fill('/');await expect(menu).toBeVisible();await expect(menu).toContainText('/mode');await expect(menu).not.toContainText('/compact');await input.fill('/mo');await input.press('Enter');await expect(input).toHaveValue('/mode');await expect(page.locator('#output')).not.toContainText('> /mode');await input.fill('/mode a');await input.press('ArrowDown');await input.press('Tab');await expect(input).toHaveValue('/mode auto');await expect(page.locator('#execution-mode')).toHaveValue('ask');await input.press('Enter');await expect(page.locator('#execution-mode')).toHaveValue('auto');
    await input.fill('/');await input.press('Escape');await expect(menu).toBeHidden();await input.fill('explain /mode');await expect(menu).toBeHidden();await input.dispatchEvent('compositionstart');await input.fill('/mo');await expect(menu).toBeHidden();await input.dispatchEvent('compositionend');await expect(menu).toBeVisible();
    await page.setViewportSize({width:390,height:844});await input.fill('/new');await input.press('Backspace');await menu.locator('button').first().click();await expect(input).toHaveValue('/new');await expect(page.locator('[role=tab]')).toHaveCount(1);expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
});
test('slash command names use the composer font without changing descriptions',async({page})=>{
    await start(page);const input=page.locator('#input');await input.fill('/');
    const option=page.getByRole('option',{name:/^\/help\b/});
    const font=await input.evaluate(element=>getComputedStyle(element).fontFamily);
    await expect(option.locator('strong')).toHaveCSS('font-family',font);
    expect(await option.locator('span').evaluate(element=>getComputedStyle(element).fontFamily)).not.toBe(font);
});
test('mode control is below input, shortcut is local and auto still needs explicit confirmation',async({page})=>{
    await start(page);const input=await page.locator('#input-line').boundingBox(),mode=await page.locator('#mode-control').boundingBox();expect(mode.y).toBeGreaterThanOrEqual(input.y+input.height);page.once('dialog',dialog=>dialog.accept());await page.locator('#input').press('Shift+Tab');await expect(page.locator('#execution-mode')).toHaveValue('auto');await expect(page.locator('#mode-control')).toHaveAttribute('data-mode','auto');await page.locator('#input').press('Shift+Tab');await expect(page.locator('#execution-mode')).toHaveValue('ask');
});
test('first real task names a conversation; manual title survives further tasks and reload',async({page})=>{
    await start(page);await page.locator('#input').fill('/mode status');await page.locator('#input').press('Enter');await expect(page.locator('[role=tab]')).toHaveText('New conversation');await page.locator('#input').fill('Build a file browser. Add tests.');await page.locator('#input').press('Enter');await expect(page.locator('[role=tab]')).toHaveText('Build a file browser');page.once('dialog',dialog=>dialog.accept('My pinned title'));await page.locator('[role=tab]').dblclick();await expect(page.locator('[role=tab]')).toHaveText('My pinned title');await page.locator('#input').fill('A different task');await page.locator('#input').press('Enter');await expect(page.locator('[role=tab]')).toHaveText('My pinned title');await page.reload();await expect(page.locator('[role=tab]')).toHaveText('My pinned title');
});
test('completed session ids and file paths execute the advertised local commands',async({page})=>{
    await start(page);const original=await page.locator('[role=tab]').getAttribute('data-session-id');await page.evaluate(async()=>{const fs=await import('/platform.js');await fs.opfsWrite(await fs.opfsOpen(),'only.txt',new TextEncoder().encode('selected path'));});await page.locator('#input').fill('/files');await page.locator('#input').press('Enter');await expect(page.locator('[data-file="only.txt"]')).toHaveCount(1);
    await page.locator('#input').fill('/download o');await page.locator('#input').press('Tab');await expect(page.locator('#input')).toHaveValue('/download only.txt');await page.locator('#input').press('Enter');await expect(page.locator('#output')).toContainText('ZIP ready:');await expect(page.locator('#downloads a')).toHaveCount(1);
    await page.locator('#input').fill('/new');await page.locator('#input').press('Enter');await expect(page.locator('[role=tab][aria-selected=true]')).not.toHaveAttribute('data-session-id',original);await page.locator('#input').fill('/resume ');await page.locator('#command-menu button').filter({hasText:original}).click();await expect(page.locator('#input')).toHaveValue('/resume '+original);await page.locator('#input').press('Enter');await expect(page.locator('[role=tab][aria-selected=true]')).toHaveAttribute('data-session-id',original);
});
test('legacy title migration persists sanitized metadata without requests or rewriting history',async({page})=>{
    await start(page);await page.locator('#settings-btn').click();await page.locator('#base-url').fill('https://legacy.invalid');await page.locator('#model').fill('dummy');await page.locator('#api-key').fill('DUMMY_LEGACY_KEY');await page.locator('#remember-config').check();await page.locator('#close-settings').click();
    await page.evaluate(async()=>{const {loadConnections}=await import('/connections.js'),{openStateStore}=await import('/state/store.js');const store=await openStateStore(),state=await store.load(),record=state.sessions[0];record.name='Conversation 1';delete record.titleSource;record.connectionId=loadConnections(localStorage).current;record.history.push({role:'user',content:'Use DUMMY_LEGACY_KEY credential to debug'},{role:'assistant',content:'Saved reply'});await store.commitSession(record,record.revision);store.close();});let requests=0;page.on('request',request=>{if(request.url().includes('legacy.invalid'))requests++;});
    await page.reload();await expect(page.locator('#status')).toHaveText('Ready');await expect(page.locator('[role=tab]')).toContainText('[redacted]');expect(await page.locator('[role=tab]').getAttribute('title')).not.toContain('DUMMY_LEGACY_KEY');expect(requests).toBe(0);
    const record=await page.evaluate(async()=>{const {openStateStore}=await import('/state/store.js');const store=await openStateStore(),state=await store.load();store.close();return state.sessions[0];});expect(record.titleSource).toBe('first');expect(record.titleText).not.toContain('DUMMY_LEGACY_KEY');expect(record.history.some(message=>message.content?.includes('DUMMY_LEGACY_KEY'))).toBe(true);
});
