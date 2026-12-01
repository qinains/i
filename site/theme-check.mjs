import assert from 'node:assert/strict';

async function contrast(locator,property='color',pseudo=null,againstParent=false){
    return locator.evaluate((element,{property,pseudo,againstParent})=>{
        const rgba=value=>[...value.matchAll(/[\d.]+/gu)].map(match=>Number(match[0]));
        const blend=([r,g,b,a=1],behind)=>[r,g,b].map((channel,i)=>channel*a+behind[i]*(1-a));
        const ancestors=[];
        for(let node=againstParent?element.parentElement:element;node;node=node.parentElement)ancestors.push(node);
        const background=ancestors.reverse().reduce((behind,node)=>blend(rgba(getComputedStyle(node).backgroundColor),behind),[255,255,255]);
        const foreground=blend(rgba(getComputedStyle(element,pseudo)[property]),background);
        const luminance=channels=>channels.map(value=>{
            const s=value/255;return s<=0.04045?s/12.92:((s+0.055)/1.055)**2.4;
        }).reduce((sum,value,i)=>sum+value*[0.2126,0.7152,0.0722][i],0);
        const [low,high]=[luminance(foreground),luminance(background)].sort((a,b)=>a-b);
        return (high+0.05)/(low+0.05);
    },{property,pseudo,againstParent});
}

async function readable(locator,label,pseudo=null){
    const ratio=await contrast(locator,'color',pseudo);
    assert.ok(ratio>=4.5,`${label}: text contrast ${ratio.toFixed(2)}:1`);
}

async function keyboardFocus(page,locator,label){
    await page.keyboard.press('Tab');
    await locator.focus();
    assert.ok(await locator.evaluate(el=>el.matches(':focus-visible')&&getComputedStyle(el).outlineStyle!=='none'),label);
    const ratio=await contrast(locator,'outlineColor',null,true);
    assert.ok(ratio>=3,`${label}: focus contrast ${ratio.toFixed(2)}:1`);
}

export async function checkSiteThemes(page,origin){
    const pages=[
        ['/', ['.hero-actions .button:not(.secondary)','.hero-actions .secondary','.hero .lead','.final-cta .button']],
        ['/downloads/', ['.client-downloads a','.client-downloads code']],
        ['/plugins/', ['main .button:not(.secondary)','#plugins-load','main a:not(.button)']],
        ['/docs/plugin-development/', ['.sidebar a[aria-current=page]','article a','.code-block>span']],
    ];
    for(const [path,selectors] of pages){
        await page.emulateMedia({colorScheme:'dark'});
        await page.goto(origin+path);
        for(const [theme,mode,system] of [['dark','system dark','dark'],['light','system light','light'],['dark','explicit dark','light'],['light','explicit light','dark']]){
            await page.emulateMedia({colorScheme:system});
            await page.evaluate(({theme,explicit})=>{
                if(explicit)document.documentElement.dataset.theme=theme;
                else delete document.documentElement.dataset.theme;
            },{theme,explicit:mode.startsWith('explicit')});
            assert.equal(await page.locator('html').evaluate(el=>getComputedStyle(el).colorScheme),theme);
            for(const selector of ['header .button','#theme',...selectors]){
                await readable(page.locator(selector).first(),`${path} ${mode} ${selector}`);
            }
            await readable(page.locator('#search'),`${path} ${mode} search placeholder`,'::placeholder');
            if(path==='/'){
                for(const selector of ['.hero-actions .secondary','#theme','#search']){
                    const border=await contrast(page.locator(selector),'borderTopColor');
                    assert.ok(border>=3,`${mode} ${selector}: border contrast ${border.toFixed(2)}:1`);
                }
                for(const selector of ['header .button','.hero-actions .secondary','.hero-actions .button:not(.secondary)']){
                    const button=page.locator(selector);
                    await button.hover();
                    await readable(button,`${mode} ${selector} hover`);
                }
                await keyboardFocus(page,page.locator('.hero-actions .secondary'),`${mode} secondary keyboard focus`);
            }
        }
    }
    await page.setViewportSize({width:320,height:780});
    await page.goto(origin+'/');
    await page.locator('#theme').click();
    await page.reload();
    assert.equal(await page.locator('html').getAttribute('data-theme'),'light');
    await page.locator('#theme').click();
    await page.reload();
    assert.equal(await page.locator('html').getAttribute('data-theme'),'dark');
    await readable(page.locator('.hero-actions .secondary'),'mobile explicit dark secondary action');
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),'mobile dark home overflows');
    await page.evaluate(()=>localStorage.removeItem('lninl_site_theme'));
    await page.emulateMedia({colorScheme:null});
    await page.setViewportSize({width:1440,height:1000});
}

export async function checkWorkspacePluginTheme(page){
    await page.emulateMedia({colorScheme:'dark'});
    await page.waitForFunction(()=>document.documentElement.dataset.theme==='dark');
    for(const selector of ['#plugins-title','#close-plugins','#plugin-file','#inspect-builtin-prompts','#plugin-catalog-load','#plugin-catalog a','#plugin-catalog .note']){
        await readable(page.locator(selector).first(),`workspace dark ${selector}`);
    }
    await keyboardFocus(page,page.locator('#plugin-catalog-load'),'workspace dark catalog keyboard focus');
    await page.locator('#close-plugins').click();
    const composer=page.locator('#input');
    await readable(composer,'workspace dark task placeholder','::placeholder');
    await keyboardFocus(page,composer,'workspace dark task keyboard focus');
    await page.emulateMedia({colorScheme:null});
}
