const root=document.documentElement;
try{const saved=localStorage.getItem('lninl_site_theme');if(saved==='light'||saved==='dark')root.dataset.theme=saved;}catch{}
document.getElementById('theme').addEventListener('click',()=>{
    const dark=root.dataset.theme?root.dataset.theme==='dark':matchMedia('(prefers-color-scheme:dark)').matches;
    root.dataset.theme=dark?'light':'dark';try{localStorage.setItem('lninl_site_theme',root.dataset.theme);}catch{}
});
if(matchMedia('(max-width:720px)').matches)document.querySelector('.docs-menu')?.removeAttribute('open');
for(const link of document.querySelectorAll('.sidebar a'))if(new URL(link.href).pathname===location.pathname)link.setAttribute('aria-current','page');
const input=document.getElementById('search'),results=document.getElementById('search-results');let indexPromise,searchId=0;
const normalize=(text,lang)=>text.normalize('NFC').toLocaleLowerCase(lang);
async function search(){
    const id=++searchId,query=input.value.trim();results.replaceChildren();results.hidden=!query;if(!query)return;
    try{
        indexPromise??=fetch(input.dataset.index,{credentials:'omit'}).then(response=>{if(!response.ok)throw new Error('Search unavailable');return response.json();});
        const pages=await indexPromise;if(id!==searchId)return;
        const matches=pages.filter(page=>{
            const text=normalize(page.title+' '+page.text,page.lang);
            return normalize(query,page.lang).split(/\s+/u).every(term=>text.includes(term));
        }).slice(0,10);
        for(const page of matches){const li=document.createElement('li'),link=document.createElement('a');link.href=page.url;link.lang=page.lang;link.dir=page.dir;link.textContent=page.title;li.append(link);results.append(li);}
        if(!matches.length){const li=document.createElement('li');li.textContent=results.dataset.empty;results.append(li);}
    }catch{indexPromise=null;if(id===searchId){const li=document.createElement('li');li.textContent=results.dataset.error;results.append(li);}}
}
input.addEventListener('input',search);
// The module can finish loading after a visitor has already typed.
if(document.activeElement===input&&input.value.trim())search();
input.addEventListener('keydown',event=>{if(event.key==='Escape'){results.hidden=true;input.blur();}});
document.addEventListener('click',event=>{if(!event.target.closest('.search-bar'))results.hidden=true;});
