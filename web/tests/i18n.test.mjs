import test from 'node:test';
import assert from 'node:assert/strict';
import {detectLanguage,t} from '../i18n.js';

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
    assert.deepEqual(['Send','Queue message','Stop'].map(key=>t(key,language)),labels);
});
