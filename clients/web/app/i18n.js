import {languages,englishOverrides} from './locale-index.js';

const catalogs=new Map([['en',englishOverrides]]);
export async function loadLanguage(code){
    if(catalogs.has(code))return;
    if(!languages.some(item=>item.code===code))throw new Error('Unsupported language.');
    const response=await fetch(new URL(`locale-packs/${code}.json`,import.meta.url),{credentials:'omit'});
    if(!response.ok)throw new Error('Language pack unavailable.');
    catalogs.set(code,await response.json());
}

function t(key, lang, values={}) {
    const local=catalogs.get(lang);
    const text=local&&Object.hasOwn(local,key)?local[key]:Object.hasOwn(englishOverrides,key)?englishOverrides[key]:key;
    return text.replace(/\{(\w+)\}/gu,(match,name)=>Object.hasOwn(values,name)?String(values[name]):match);
}
export function uiText(key,values={}){return t(key,document.documentElement.lang,values);}

export function populateLanguageSelect(select){
    const selected=select.value;
    select.replaceChildren(...languages.map(({code,name,dir})=>{
        const option=select.ownerDocument.createElement('option');option.value=code;option.textContent=name;option.lang=code;option.dir=dir;return option;
    }));
    if(languages.some(item=>item.code===selected))select.value=selected;
}

export function detectLanguage(preferences,supported=languages.map(item=>item.code)){
    for(const preference of preferences??[]){
        if(typeof preference!=='string')continue;
        const tag=preference.toLowerCase(),parts=tag.split('-');
        const exact=supported.find(language=>language.toLowerCase()===tag);if(exact)return exact;
        const family=parts[0];
        const candidate=family==='zh'
            ? parts.includes('hans')?'zh-CN':parts.includes('hant')||parts.some(part=>['tw','hk','mo'].includes(part))?'zh-TW':'zh-CN'
            : supported.find(language=>language.toLowerCase()===family);
        if(supported.includes(candidate))return candidate;
    }
    return supported.includes('en')?'en':supported[0]??'en';
}

export function applyTranslations(lang) {
    // Update all elements with data-i18n attribute
    document.querySelectorAll('[data-i18n]').forEach(el => {
        // Skip elements that have element children (e.g., buttons with SVG icons)
        if(el.querySelector('*'))return;
        const key = el.getAttribute('data-i18n');
        el.textContent = t(key, lang);
    });

    // Update all elements with data-i18n-placeholder attribute
    document.querySelectorAll('[data-i18n-placeholder]').forEach(el => {
        const key = el.getAttribute('data-i18n-placeholder');
        el.placeholder = t(key, lang);
    });

    // Update all elements with data-i18n-title attribute
    document.querySelectorAll('[data-i18n-title]').forEach(el => {
        const key = el.getAttribute('data-i18n-title');
        el.title = t(key, lang);
    });
    document.querySelectorAll('[data-i18n-aria-label]').forEach(el=>el.setAttribute('aria-label',t(el.dataset.i18nAriaLabel,lang)));

    // Update document language
    document.documentElement.lang = lang;
    document.documentElement.dir=languages.find(item=>item.code===lang)?.dir??'ltr';
}

export { t };

export function applyWorkspaceTranslations(language){
    applyTranslations(language);
    const manifest=document.querySelector('link[rel=manifest]');
    const filename=language==='en'||!languages.some(({code})=>code===language)?
        'manifest.webmanifest':`manifest.${language}.webmanifest`;
    const manifestUrl=new URL(filename,import.meta.url).href;
    if(manifest&&manifest.href!==manifestUrl)manifest.href=manifestUrl;
    document.title=t('Harness Browser Workspace',language);
    const groups={connection:'Model connection',recovery:'Workspace & recovery',appearance:'Appearance',advanced:'Advanced'};
    document.querySelectorAll('[data-settings-tab]').forEach(element=>element.textContent=t(groups[element.dataset.settingsTab]??element.dataset.settingsTab,language));
}
