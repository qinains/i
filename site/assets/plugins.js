import {fetchCatalog} from '/app/plugins/catalog.js';

const load=document.getElementById('plugins-load');
const list=document.getElementById('plugins-list');
const status=document.getElementById('plugins-status');
function node(tag,text){const element=document.createElement(tag);element.textContent=text;return element;}
function link(label,url){
    const element=node('a',label);element.href=url;
    element.target='_blank';element.rel='noopener noreferrer';element.referrerPolicy='no-referrer';
    return element;
}
function card(entry){
    const result=document.createElement('article');
    const links=document.createElement('p');
    links.append(link('查看固定版本源码',`${entry.repository}/tree/${entry.source_revision}`),' · ',link('下载插件包',entry.package.url));
    result.append(node('h2',entry.name),node('p',`${entry.id} · ${entry.version} · ${entry.license}`),
        node('p',entry.description),node('p',`workspace: ${entry.permissions.workspace}; storage: ${entry.permissions.storage}`),links);
    return result;
}
load.addEventListener('click',async()=>{
    load.disabled=true;status.textContent='正在加载目录…';list.replaceChildren();
    try{
        const {plugins}=await fetchCatalog();
        list.replaceChildren(...plugins.map(card));
        status.textContent=plugins.length?`已加载 ${plugins.length} 个插件。`:'目录暂时没有插件。';
    }catch{status.textContent='目录加载失败。请重试，或在工作台导入已有插件包。';}
    finally{load.disabled=false;}
});
