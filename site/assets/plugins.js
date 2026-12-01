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
    links.append(link(list.dataset.source,`${entry.repository}/tree/${entry.source_revision}`),' · ',link(list.dataset.download,entry.package.url));
    const workspace={none:list.dataset.none,read:list.dataset.read,'read-write':list.dataset.readWrite}[entry.permissions.workspace];
    const storage=entry.permissions.storage?list.dataset.storage:list.dataset.noStorage;
    result.append(node('h2',entry.name),node('p',`${entry.id} · ${entry.version} · ${entry.license}`),
        node('p',entry.description),node('p',`${workspace} · ${storage}`),links);
    return result;
}
load.addEventListener('click',async()=>{
    load.disabled=true;status.textContent=status.dataset.loading;list.replaceChildren();
    try{
        const {plugins}=await fetchCatalog();
        list.replaceChildren(...plugins.map(card));
        const count=new Intl.NumberFormat(document.documentElement.lang).format(plugins.length);
        status.textContent=plugins.length?status.dataset.loaded.replace('{count}',count):status.dataset.empty;
    }catch{status.textContent=status.dataset.error;}
    finally{load.disabled=false;}
});
