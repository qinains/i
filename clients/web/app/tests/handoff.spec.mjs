import {test,expect} from './fixtures.mjs';

async function ready(page,language='en'){
    await page.goto('/?lang='+language);
    await expect(page.locator('#input')).toBeEnabled({timeout:15000});
}
async function open(page){
    await page.locator('#btn-history').click();
    await page.locator('#history-handoffs').click();
    await expect(page.locator('#handoff-modal')).toBeVisible();
}

test('workspaces exchange both receipts across tabs and retain the result after reload',async({page,context})=>{
    await ready(page,'zh-CN');
    const recipient=await context.newPage();await ready(recipient,'zh-CN');
    page.once('dialog',dialog=>dialog.accept('Build'));
    await page.locator('#workspace-select').selectOption('__new__');
    await expect(page.locator('#workspace-select option:checked')).toHaveText('Build');
    await open(recipient);await open(page);
    await expect(page.locator('#handoff-to option')).toContainText('Default');
    const text='Build the test artifact.\nDo not deploy.';
    await page.locator('#handoff-message').fill(text);
    await page.locator('#handoff-send').click();
    const outgoing=page.locator('#handoff-list li'),incoming=recipient.locator('#handoff-list li');
    await expect(outgoing).toContainText('已排队');
    await expect(incoming.locator('.handoff-text')).toHaveText(text);
    await incoming.getByRole('button',{name:'接收任务'}).click();
    await expect(outgoing).toContainText('已接收');
    await expect(recipient.locator('#input')).toBeEmpty();
    await incoming.getByRole('button',{name:'载入输入框'}).click();
    await expect(recipient.locator('#handoff-modal')).toBeHidden();
    // Short handoffs stay visible for review; only drafts over 512 characters fold.
    await expect(recipient.locator('#input')).toHaveValue(`[任务交接]\n${text}`);
    expect(await recipient.locator('#output').textContent()).not.toContain('Build the test artifact');
    await open(recipient);
    await incoming.locator('textarea').fill('Tests passed; artifact is available.');
    await incoming.getByRole('button',{name:'回传结果'}).click();
    await expect(outgoing).toContainText('已完成');
    await expect(outgoing).toContainText('Tests passed; artifact is available.');
    await recipient.close();
    await page.reload();await expect(page.locator('#input')).toBeEnabled({timeout:15000});
    await open(page);await expect(outgoing).toContainText('Tests passed; artifact is available.');
});

test('mailbox storage serializes duplicate sends, rejects a third party, and does not replace a result',async({page})=>{
    await ready(page);
    const data=await page.evaluate(async()=>{
        const api=await import('/handoffs.js');
        const {id}=await api.sendHandoff({from:'source',to:'target',text:'Task'});
        await Promise.all([api.sendHandoff({id,from:'source',to:'target',text:'Task'}),api.sendHandoff({id,from:'source',to:'target',text:'Task'})]);
        const rejects=async action=>{try{await action();return false;}catch{return true;}};
        const outsider=await rejects(()=>api.acceptHandoff(id,'source'));
        const premature=await rejects(()=>api.replyToHandoff(id,'target','completed','too early'));
        await Promise.all([api.acceptHandoff(id,'target'),api.acceptHandoff(id,'target')]);
        await Promise.all([api.replyToHandoff(id,'target','completed','done'),api.replyToHandoff(id,'target','completed','done')]);
        const overwrite=await rejects(()=>api.replyToHandoff(id,'target','failed','different'));
        await api.closeHandoffStore();
        const sent=await api.listHandoffs('source');
        return {outsider,premature,overwrite,sent,unrelated:await api.listHandoffs('other')};
    });
    expect(data).toMatchObject({outsider:true,premature:true,overwrite:true,sent:[{status:'completed',reply:{outcome:'completed',text:'done'}}],unrelated:[]});
});
