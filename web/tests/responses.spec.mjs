import {test,expect} from './fixtures.mjs';
import {sendResponses} from './responses-fixture.mjs';

for(const stream of [false,true])test(`Responses ${stream?'SSE':'JSON'} uses Cordis tool approval and replay`,async({page})=>{
    const requests=[];
    await page.route('**/mock/v1/responses',async route=>{
        const request=route.request().postDataJSON();
        requests.push(request);
        assertRequest(request,route.request().headers());
        const chunks=[];let status,headers;
        sendResponses({
            writeHead(code,value){status=code;headers=value;},
            write(value){chunks.push(value);},
            end(value){if(value)chunks.push(value);},
        },request);
        await route.fulfill({status,headers,body:chunks.join('')});
    });
    await page.goto('/');
    await expect(page.locator('#status')).toHaveText('Ready');
    await page.locator('#settings-btn').click();
    await page.locator('#protocol').selectOption('responses');
    expect(await page.locator('#reasoning-effort option:enabled').evaluateAll(options=>options.map(option=>option.value))).toEqual(['default','none','low','medium','high','xhigh']);
    await page.locator('#base-url').fill(new URL('/mock/v1',page.url()).href);
    await page.locator('#model').fill('fixture');
    await page.locator('#api-key').fill('FIXTURE');
    await page.locator('#stream').setChecked(stream);
    await page.locator('#save-config').click();
    await page.locator('#close-settings').click();
    await page.locator('#input').fill('RESPONSES_MAKE');
    await page.locator('#input').press('Enter');
    await expect(page.locator('#approval-panel')).toBeVisible();
    await expect(page.locator('#file-list')).not.toContainText('responses.txt');
    await page.locator('#approve').click();
    await expect(page.locator('#output')).toContainText('Responses done.');
    await expect(page.locator('#output')).not.toContainText('fixture-encrypted');
    await expect(page.locator('#file-list')).toContainText('responses.txt');
    expect(requests).toHaveLength(2);
    expect(requests[1].input.some(item=>item.encrypted_content==='fixture-encrypted')).toBe(true);
    expect(requests[1].input.at(-1)).toMatchObject({type:'function_call_output',call_id:'responses_write'});
});

function assertRequest(request,headers){
    expect(headers.authorization).toBe('Bearer FIXTURE');
    expect(request.store).toBe(false);
    expect(request.max_output_tokens).toBeGreaterThan(0);
    expect(request.messages).toBeUndefined();
    expect(request.tools.some(tool=>tool.type==='function'&&tool.name==='write')).toBe(true);
}
