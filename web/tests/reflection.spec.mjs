import {test,expect} from './fixtures.mjs';

test('reflection uses one tool-free request, displays the report, and keeps it out of history',async({page})=>{
    const bodies=[];
    await page.route('**/mock/v1/chat/completions',async route=>{
        const incoming=route.request().postDataJSON();bodies.push(incoming);
        const text=['Original reply','Reflection report','Later reply'][bodies.length-1];
        await route.fulfill({contentType:'text/event-stream',body:`data: ${JSON.stringify({choices:[{index:0,delta:{content:text},finish_reason:'stop'}]})}\n\ndata: [DONE]\n\n`});
    });
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');
    await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill(new URL('/mock/v1',page.url()).href);
    await page.locator('#model').fill('fixture');
    await page.locator('#remember-config').check();
    await page.locator('#save-config').click();await page.locator('#close-settings').click();
    async function send(text){await page.locator('#input').fill(text);await page.locator('#btn-send').click();}
    await send('Original question');await expect(page.locator('#output .assistant')).toContainText('Original reply');
    await expect(page.locator('#status')).toHaveText('Ready');
    page.once('dialog',dialog=>dialog.accept());
    await send('/reflect user');await expect(page.locator('#output .analysis')).toContainText('Reflection report');
    expect(bodies).toHaveLength(2);
    expect(bodies[1].tools).toBeUndefined();
    expect(bodies[1].messages.map(message=>message.role)).toEqual(['system','user']);
    expect(bodies[1].messages[1].content).toContain('Original question');
    expect(bodies[1].messages[1].content).not.toContain('Original reply');
    await expect(page.locator('#status')).toHaveText('Ready');
    await send('Later question');await expect(page.getByText('Later reply',{exact:false})).toBeVisible();
    expect(bodies).toHaveLength(3);
    expect(JSON.stringify(bodies[2].messages)).not.toContain('Reflection report');
    expect(JSON.stringify(bodies[2].messages)).toContain('Original reply');
});
