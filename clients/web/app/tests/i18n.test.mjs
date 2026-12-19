import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {detectLanguage,loadLanguage,t} from '../i18n.js';
import {languages} from '../locale-index.js';
import {toolGroupTitle} from '../chat-ui.js';
import {words} from '../../../../plugins/share/labels.mjs';
const catalogs=Object.fromEntries(await Promise.all(languages.map(async({code})=>[code,
    JSON.parse(await readFile(new URL(`../../../../locales/web/${code}.json`,import.meta.url))) ])));

test('all workspace catalogs have the same keys and placeholders as English',()=>{
    const keys=Object.keys(catalogs.en).sort();
    const placeholders=text=>[...text.matchAll(/\{\w+\}/gu)].map(match=>match[0]).sort();
    for(const {code} of languages){
        const catalog=catalogs[code];
        assert.deepEqual(Object.keys(catalog).sort(),keys,code);
        for(const key of keys){
            assert.equal(typeof catalog[key],'string',`${code}: ${key}`);
            assert.deepEqual(placeholders(catalog[key]),placeholders(catalogs.en[key]),`${code}: ${key}`);
        }
    }
});

test('tool group counts match Terminal, Web and the Share viewer',async()=>{
    const groups=JSON.parse(await readFile(new URL('../../../terminal/src/group-labels.json',import.meta.url)));
    for(const {code} of languages){
        for(const count of [1,42]){
            const title=toolGroupTitle(count,'shell',key=>catalogs[code][key]);
            assert.equal(title,groups[code][count===1?0:1].replace('{count}',String(count))+' · shell');
            if(code==='en'||code==='zh-CN'){
                assert.equal(toolGroupTitle(count,'shell',key=>words[key][code==='en'?1:0]),title);
            }
        }
    }
});

test('browser language matching honors locale order, script, and explicit supported languages',()=>{
    const options=['en','zh-CN','zh-TW','ja','es'];
    assert.equal(detectLanguage(['xx','zh-Hant-HK','ja'],options),'zh-TW');
    assert.equal(detectLanguage(['zh-Hans-HK'],options),'zh-CN');
    assert.equal(detectLanguage(['es-MX','ja-JP'],options),'es');
    assert.equal(detectLanguage(['xx'],options),'en');
});

for(const [language,labels]of Object.entries({
    en:['Send','Queue message','Stop'],
    'zh-CN':['发送','追加','停止'],
    'zh-TW':['傳送','追加','停止'],
    ja:['送信','追加','停止'],
    ko:['보내기','추가','중지'],
    fr:['Envoyer','Ajouter à la file','Arrêter'],
    de:['Senden','Einreihen','Stoppen'],
}))test(`composer actions are translated in ${language}`,()=>{
    assert.deepEqual(['Send','Queue message','Stop'].map(key=>catalogs[language][key]),labels);
});

test('failed language downloads fall back to English without caching the failure',async({mock})=>{
    const fetch=mock.method(globalThis,'fetch',async()=>{throw new TypeError('offline');});
    await assert.rejects(loadLanguage('fr'),/offline/);
    assert.equal(t('Send','fr'),t('Send','en'));
    fetch.mock.mockImplementation(async()=>new Response('',{status:404}));
    await assert.rejects(loadLanguage('fr'),/unavailable/);
    assert.equal(t('Send','fr'),t('Send','en'));
    fetch.mock.mockImplementation(async url=>new Response(await readFile(url)));
    await loadLanguage('fr');
    assert.equal(t('Send','fr'),catalogs.fr.Send);
});

test('recovery, connection and PWA copy is localized in every selectable language',async({mock})=>{
    mock.method(globalThis,'fetch',async url=>new Response(await readFile(url)));
    const keys=['Export unsent messages','Responses always uses max_output_tokens.','New workspace…','Temporary workspace…',
        'Run a trusted connection plugin on this computer, then open its pairing link. Example:',
        'Offline: AI unavailable; local files and ZIP export remain available.',
        'Update postponed: state could not be saved.',
        'Checking open app tabs before updating...','Step {count}',
        'Workspace did not start: {reason}. Build with scripts/build_web.sh and serve over localhost or HTTPS.',
        'Found an unlisted workspace ({id}). Restore it without changing its files?',
        'Application is not ready.','Conversation not found.','Stop the running task before closing its tab.',
        'Finish or stop the current task first.','Remove attachments before using /reflect.','Reflection requires a model connection.',
        'Cannot change execution mode now.','Finish the active request first.','Model and a positive output token limit are required.',
        'DeepSeek maximum output tokens: {count}.','Relay access token is required.',
        'Conversation cleanup failed; saved conversations were retained.','Cannot load command catalog.',
        'Saved configuration needs attention; files and conversations remain available.','A saved connection is invalid and was not applied.',
        '{name} exceeds 8 MiB.','Custom headers must be a JSON object.','Invalid or reserved custom header.',
        'In progress','Awaiting approval','Interrupted','Download dependencies and preview',
        'Download the modules and their dependencies from {hosts} into this workspace?',
        'Could not download preview module: {path}'];
    for(const {code} of languages){
        if(code==='en')continue;
        await loadLanguage(code);
        for(const key of keys)assert.notEqual(t(key,code),t(key,'en'),`${code}: ${key}`);
        assert.match(t('Step {count}',code,{count:42}),/42/);
        assert.match(t('Workspace did not start: {reason}. Build with scripts/build_web.sh and serve over localhost or HTTPS.',code,{reason:'test-error'}),/test-error/);
        assert.match(t('{name} is running.',code,{name:'test-conversation'}),/test-conversation/);
        assert.match(t('{name} exceeds 8 MiB.',code,{name:'test-file'}),/test-file/);
        assert.match(t('DeepSeek maximum output tokens: {count}.',code,{count:42}),/42/);
        assert.match(t('{workspace} (temporary: reload discards all data) · /workspace',code,{workspace:'test-name'}),/test-name/);
    }
});
test('English fallback preserves overrides and interpolates without fetching a pack',()=>{
    for(const [key,text] of Object.entries(catalogs.en))assert.equal(t(key,'en'),text);
    assert.equal(t('Step {count}','en',{count:42}),'Step 42');
});
