import {api,enableForTab,disableForTab} from './actions.js';
import {permissionOrigins,makeRule} from './rules.js';
import {catalogs,directions} from './popup-locales.js';
import {selectLocale} from './popup-i18n.js';

const locale=selectLocale(navigator.languages?.length?navigator.languages:[navigator.language],Object.keys(catalogs));
const text=key=>catalogs[locale][key];
document.documentElement.lang=locale;
document.documentElement.dir=directions[locale];
for(const element of document.querySelectorAll('[data-message]'))element.textContent=text(element.dataset.message);

const $=id=>document.getElementById(id);
let tab;
function status(key,active=false){$('status').textContent=active?`${text(key)} ${text('active_rule')}`:text(key);}
function busy(value){$('enable').disabled=value;$('disable').disabled=value;}
async function activeRule(){
    return (await api.declarativeNetRequest.getSessionRules()).some(rule=>rule.id===tab.id+1);
}
async function main(){
    [tab]=await api.tabs.query({active:true,currentWindow:true});
    if(!tab?.url){status('missing');return;}
    try{makeRule(tab.id,tab.url,'https://api.example/chat/completions');}
    catch{status('missing');return;}
    const origin=document.createElement('bdi');origin.dir='ltr';origin.textContent=new URL(tab.url).origin;
    $('page').append(text('current'),' ',origin);
    const saved=await api.storage.local.get(`tab-${tab.id}`);$('endpoint').value=saved[`tab-${tab.id}`]?.endpoint??'';
    status(await activeRule()?'enabled':'disabled');busy(false);
}
$('enable').addEventListener('click',async()=>{
    busy(true);
    const endpoint=$('endpoint').value.trim();
    try{
        try{makeRule(tab.id,tab.url,endpoint);}catch{status('invalid_url',await activeRule().catch(()=>false));return;}
        // Request permission in the same click handler.
        if(!await api.permissions.request({origins:permissionOrigins(tab.url,endpoint)})){status('denied',await activeRule().catch(()=>false));return;}
        await enableForTab(tab.id,endpoint);status('enabled_retry');
    }catch{
        status('failed',await activeRule().catch(()=>false));
    }finally{busy(false);}
});
$('disable').addEventListener('click',async()=>{
    busy(true);try{await disableForTab(tab.id);status('disabled');}catch{status('disable_failed');}finally{busy(false);}
});
main().catch(()=>status('failed'));
