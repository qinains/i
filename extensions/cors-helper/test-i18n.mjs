import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {selectLocale} from './popup-i18n.js';

const read=path=>readFile(new URL(path,import.meta.url),'utf8').then(JSON.parse);
const codes=(await read('../../locales/languages.json')).map(({code})=>code);

test('popup follows browser priority, Chinese script and English fallback',()=>{
    assert.equal(selectLocale(['xx','fr-CA','de-DE'],codes),'fr');
    assert.equal(selectLocale(['zh-Hant-HK'],codes),'zh-TW');
    assert.equal(selectLocale(['zh-Hans-HK'],codes),'zh-CN');
    assert.equal(selectLocale(['ar-SA'],codes),'ar');
    assert.equal(selectLocale(['xx'],codes),'en');
});

test('all packaged popup copy is available in every supported language',async()=>{
    const keys=['description','endpoint','help','enable','disable','scope','limits','failures','current','missing',
        'enabled','disabled','enabled_retry','invalid_url','denied','active_rule','failed','disable_failed'].sort();
    const english=await read('./locales/en.json');
    for(const code of codes){
        const catalog=await read(`./locales/${code}.json`);
        assert.deepEqual(Object.keys(catalog).sort(),keys,code);
        for(const key of keys){
            assert.ok(catalog[key].trim(),`${code}: ${key}`);
            if(code!=='en')assert.notEqual(catalog[key],english[key],`${code}: ${key}`);
        }
    }
});
