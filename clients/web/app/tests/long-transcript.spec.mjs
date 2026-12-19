import {readFile} from 'node:fs/promises';
import {test,expect} from './fixtures.mjs';

test('history navigation follows the selected language and bounds mounted rows',async({page})=>{
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');
    await page.locator('#settings-btn').click();
    await page.locator('[data-settings-tab=appearance]').click();
    await page.locator('#lang-select').selectOption('zh-CN');
    await expect(page.locator('#status')).toHaveText('就绪');
    const id=await page.locator('[role=tab][aria-selected=true]').getAttribute('data-session-id');
    await page.evaluate(async id=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        try{
            const record=(await store.load()).sessions.find(item=>item.id===id);
            record.transcript=Array.from({length:400},(_,i)=>({type:'user',text:'row-'+i}));
            await store.commitSession(record,record.revision);
        }finally{store.close();}
    },id);
    await page.reload();await expect(page.locator('#status')).toHaveText('就绪');
    const output=page.locator('#output'),lines=output.locator('.line.user');
    await expect(lines).toHaveCount(120);
    const older=output.getByRole('button',{name:/加载更早的消息/});
    await older.click();await older.click();
    await expect(lines).toHaveCount(240);
    await expect(output.getByRole('button',{name:/加载较新的消息/})).toBeVisible();
    await output.getByRole('button',{name:'回到底部'}).click();
    await expect(lines.last()).toContainText('row-399');
    await expect(lines).toHaveCount(120);
    const edge=async down=>output.evaluate((el,down)=>{
        el.scrollTop=down?el.scrollHeight:0;
        const top=el.getBoundingClientRect().top;
        const anchor=[...el.querySelectorAll('.line.user')].find(row=>row.getBoundingClientRect().bottom>top);
        return {text:anchor.textContent,y:anchor.getBoundingClientRect().top};
    },down);
    const check=async anchor=>{
        const row=lines.filter({hasText:anchor.text}).first();
        await expect.poll(async()=>Math.abs(await row.evaluate(el=>el.getBoundingClientRect().top)-anchor.y)).toBeLessThan(2);
    };
    const first=await edge(false);
    await expect(lines.first()).toContainText('row-160');
    await check(first);
    const second=await edge(false);
    await expect(lines.first()).toContainText('row-40');
    await check(second);
    const third=await edge(true);
    await expect(lines.last()).toContainText('row-399');
    await check(third);
    await expect(lines).toHaveCount(240);
    await output.evaluate(el=>{
        getSelection().selectAllChildren(el.querySelector('.line.user'));
        el.scrollTop=0;
    });
    await page.waitForTimeout(200);
    await expect(lines.first()).toContainText('row-160');
    expect(await page.evaluate(()=>getSelection().toString())).toContain('row-160');
});

test('large messages render a bounded preview and the download preserves all text',async({page})=>{
    const value='BEGIN '+ 'x'.repeat(128*1024)+' FULL MESSAGE TAIL';
    await page.goto('/');await expect(page.locator('#status')).toHaveText('Ready');
    const id=await page.locator('[role=tab][aria-selected=true]').getAttribute('data-session-id');
    await page.evaluate(async({id,value})=>{
        const {openStateStore}=await import('/state/store.js'),store=await openStateStore();
        try{
            const record=(await store.load()).sessions.find(session=>session.id===id);
            record.transcript.push({type:'user',text:value});
            await store.commitSession(record,record.revision);
        }finally{store.close();}
    },{id,value});
    await page.reload();await expect(page.locator('#status')).toHaveText('Ready');
    const line=page.locator('#output .line.user').last();
    await expect(line).toContainText('BEGIN');await expect(line).not.toContainText('FULL MESSAGE TAIL');
    expect((await line.textContent()).length).toBeLessThan(17*1024);
    const downloaded=page.waitForEvent('download');await line.getByRole('button',{name:'Download full message'}).click();
    const file=await downloaded;
    expect(file.suggestedFilename()).toBe('i-message.txt');
    expect(await readFile(await file.path(),'utf8')).toBe(value);
});
