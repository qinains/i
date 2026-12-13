import {test,expect} from './fixtures.mjs';
test('corrupt transcript is isolated without losing workspace files or blocking startup',async({page})=>{
    await page.goto('/');
    // Saved can be shown between initial session creation and the final startup save.
    await expect(page.locator('#status')).toHaveText('Ready');
    await expect(page.locator('#save-status')).toHaveText('Saved');
    const corruptId=await page.evaluate(async()=>{
        const fs=await import('/platform.js');
        await fs.opfsWrite(await fs.opfsOpen(),'retained.txt',new TextEncoder().encode('keep me'));
        const {openStateStore}=await import('/state/store.js');
        const store=await openStateStore();
        let record;
        try{({sessions:[record]}=await store.load());}finally{store.close();}
        record.transcript=[null];
        await new Promise((resolve,reject)=>{
            const request=indexedDB.open('harness_state');
            request.onerror=()=>reject(request.error);
            request.onsuccess=()=>{
                const db=request.result,tx=db.transaction('sessions','readwrite');
                tx.oncomplete=()=>{db.close();resolve();};
                tx.onabort=()=>{db.close();reject(tx.error);};
                tx.objectStore('sessions').put(record);
            };
        });
        return record.id;
    });
    await page.reload();await expect(page.locator('#status')).toHaveText('Ready');await expect(page.locator('#global-error')).toContainText('invalid');await expect(page.locator('#input')).toBeEnabled();
    expect(await page.evaluate(async id=>{
        const {openStateStore}=await import('/state/store.js'),fs=await import('/platform.js');
        const store=await openStateStore();
        try{
            const {sessions,ui}=await store.load();
            return {transcript:sessions.find(record=>record.id===id)?.transcript,opened:ui.activeSessionId===id,
                file:new TextDecoder().decode(await fs.opfsRead(await fs.opfsOpen(),'retained.txt',100))};
        }finally{store.close();}
    },corruptId)).toEqual({transcript:[null],opened:false,file:'keep me'});
});
test('a replacement saved connection cannot send old history before explicit attachment',async({page})=>{
    await page.addInitScript(()=>localStorage.setItem('i_harness_config',JSON.stringify({version:2,settings:{
        base_url:'http://127.0.0.1:4173/mock/v1',model:'fixture',api_key:'DUMMY_ACCOUNT_A',
        protocol:'openai',max_steps:32,max_tokens:8192,use_max_tokens:true,language:'en',transport:'direct',stream:true,relay_token:'',
    }})));
    const requests=[];
    await page.route('**/mock/v1/chat/completions',route=>{
        requests.push({key:route.request().headers().authorization,body:route.request().postDataJSON()});
        return route.fulfill({contentType:'text/event-stream',body:'data: {"choices":[{"index":0,"delta":{"content":"fixture reply"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'});
    });
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');
    await expect(page.locator('#profile-select')).toHaveValue('default');
    await page.locator('#input').fill('HISTORY_MARKER');await page.locator('#input').press('Enter');
    await expect(page.locator('#output')).toContainText('fixture reply');await expect(page.locator('#status')).toHaveText('Ready');
    expect(requests.map(request=>request.key)).toEqual(['Bearer DUMMY_ACCOUNT_A']);
    await page.locator('#settings-btn').click();page.once('dialog',d=>d.accept());await page.locator('#delete-profile').click();
    await page.locator('#api-key').fill('DUMMY_ACCOUNT_B');await page.locator('#save-config').click();
    await expect(page.locator('#profile-select')).toHaveValue(/^[a-f0-9-]{36}$/u);
    await page.locator('#close-settings').click();
    await page.locator('#input').fill('Continue');await page.locator('#input').press('Enter');
    await expect(page.locator('#output')).toContainText('another or deleted connection');expect(requests).toHaveLength(1);
    await page.locator('#settings-btn').click();page.once('dialog',d=>d.accept());await page.locator('#attach-connection').click();
    await page.locator('#close-settings').click();await page.locator('#input').fill('Continue');await page.locator('#input').press('Enter');
    await expect.poll(()=>requests.length).toBe(2);
    expect(requests[1].key).toBe('Bearer DUMMY_ACCOUNT_B');
    expect(JSON.stringify(requests[1].body.messages)).toContain('HISTORY_MARKER');
});

test('upstream custom header echoes never reach the test result or saved transcript',async({page})=>{
    const secret='DUMMY_GATEWAY_CREDENTIAL';
    await page.route('**/mock/v1/chat/completions',route=>route.fulfill({
        status:401,json:{error:{message:`Gateway rejected ${route.request().headers()['x-test-gateway']}`}},
    }));
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');
    await page.locator('#settings-btn').click();await page.locator('#base-url').fill('http://127.0.0.1:4173/mock/v1');await page.locator('#model').fill('fixture');
    await page.locator('#connection-extra summary').click();await page.locator('#custom-headers').fill(JSON.stringify({'X-Test-Gateway':secret}));
    await page.locator('#stream').uncheck();await page.locator('#test-connection').click();
    await expect(page.locator('#test-result')).toContainText('Gateway rejected [redacted]');
    await expect(page.locator('#test-result')).not.toContainText(secret);
    await page.locator('#save-config').click();await page.locator('#close-settings').click();
    await page.locator('#input').fill('Test error handling');await page.locator('#input').press('Enter');
    await expect(page.locator('#output')).toContainText('Gateway rejected [redacted]');
    await expect(page.locator('#output')).not.toContainText(secret);
    await expect.poll(()=>page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        try{return JSON.stringify((await store.load()).sessions);}finally{store.close();}
    })).toContain('Gateway rejected [redacted]');
    expect(await page.evaluate(async()=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        try{return JSON.stringify({sessions:(await store.load()).sessions,connection:localStorage.getItem('i_harness_profiles')});}finally{store.close();}
    })).not.toContain(secret);
});
test('legacy configuration and malformed saved profiles never block local workspace startup',async({page})=>{
    await page.addInitScript(()=>localStorage.setItem('i_harness_config',JSON.stringify({version:2,settings:{base_url:'https://api.example/v1',model:'fixture',api_key:'DUMMY',protocol:'openai',max_steps:32,max_tokens:8192,use_max_tokens:true,language:'en',transport:'direct',stream:true,relay_token:''}})));
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');await expect(page.locator('#api-key')).toHaveValue('DUMMY');
});
test('saved profile credentials cannot resurrect after clear all; modal supports Escape focus return',async({page})=>{
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');await page.locator('#settings-btn').click();
    await page.locator('#base-url').fill('https://api.example/v1');await page.locator('#model').fill('fixture');await page.locator('#api-key').fill('DUMMY_PERSISTED');
    page.once('dialog',d=>d.accept('Connection A'));await page.locator('#save-as-profile').click();await expect(page.locator('#config-status')).toContainText('saved');
    await page.locator('[data-settings-tab=advanced]').click();await page.locator('details.danger summary').click();page.once('dialog',d=>d.accept());await page.locator('#clear-config').click();
    await page.keyboard.press('Escape');await expect(page.locator('#settings-btn')).toBeFocused();await page.reload();await expect(page.locator('#status')).toHaveText('Ready');await expect(page.locator('#api-key')).toHaveValue('');
    expect(await page.evaluate(()=>JSON.stringify(localStorage).includes('DUMMY_PERSISTED'))).toBe(false);
});
test('test request and real request use normalized endpoint and custom headers',async({page})=>{
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');await page.locator('#settings-btn').click();await page.locator('#base-url').fill('http://127.0.0.1:4173/mock/v1/');await page.locator('#model').fill('fixture');
    await page.locator('[data-settings-tab=connection]').click();await page.locator('#connection-extra summary').click();await page.locator('#custom-headers').fill('{"X-Client":"ui-test"}');await page.locator('#stream').uncheck();await page.locator('#save-config').click();
    const requests=[];await page.route('**/mock/v1/chat/completions',async route=>{requests.push(route.request());await route.fulfill({contentType:'application/json',body:JSON.stringify({choices:[{finish_reason:'stop',message:{role:'assistant',content:'OK'}}]})});});
    await page.locator('[data-settings-tab=connection]').click();await page.locator('#test-connection').click();await expect(page.locator('#test-result')).toHaveText('Connection verified.');await page.locator('#close-settings').click();
    await page.locator('#input').fill('REAL');await page.locator('#input').press('Enter');await expect(page.locator('#output')).toContainText('OK');
    expect(requests).toHaveLength(2);for(const request of requests)expect(request.headers()['x-client']).toBe('ui-test');
});
