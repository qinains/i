import {node} from '../render.js';
import {uiText} from '../i18n.js';
import {isTemporaryWorkspace} from '../workspaces.js';
import {fetchCatalog,previewCatalogPlugin} from './catalog.js';
import {PROMPT_PLUGIN,promptEditor} from './prompts.js';
const text=(tag,key,className='')=>{const element=node(tag,uiText(key),className);element.dataset.i18n=key;return element;};
function permissions(p){return [uiText(p.workspace==='read-write'?'Read and modify workspace files':p.workspace==='read'?'Read workspace files':'No workspace file access'),uiText(p.storage?'Private plugin storage':'No private plugin storage')].join(' · ');}
function securityReport(checks){
    const details=node('details');
    details.append(text('summary','Host security checks'),node('p',permissions({workspace:checks.workspace,storage:checks.pluginStorage}),'note'),
        text('p','No direct access to app credentials, browser storage, network or shell.','note'),
        text('p','Capability checks do not prove plugin code is harmless. Review the publisher and requested access.','plugin-warning'));
    return details;
}
export function mountPluginSettings({manager,currentWorkspace,isBusy,onError,onBusy=()=>{},promptStore,defaultPrompt}){
    const panel=document.getElementById('plugin-panel');let busy=false,idle=Promise.resolve(),storageRequested=false;
    const abort=new AbortController();
    const file=node('input');file.id='plugin-file';file.type='file';file.accept='.hplugin.zip,application/zip';file.setAttribute('aria-label',uiText('Choose plugin package'));file.dataset.i18nAriaLabel='Choose plugin package';
    const status=node('p','','note');status.id='plugin-status';status.role='status';
    const previewBox=node('section','','plugin-card');previewBox.id='plugin-preview';previewBox.hidden=true;
    const list=node('div');list.id='plugin-list';
    const catalog=node('section'),catalogList=node('div');catalog.id='plugin-catalog';catalogList.id='plugin-catalog-list';
    const catalogStatus=node('p','','note');catalogStatus.id='plugin-catalog-status';catalogStatus.role='status';
    panel.append(text('h2','Installed plugins'),text('p','Import a Rust-built WASM plugin package. Installation does not enable it.','note'),file,status,previewBox,list,catalog);
    const getManager=()=>typeof manager==='function'?manager():Promise.resolve(manager);
    function controls(){for(const element of panel.querySelectorAll('input,button'))element.disabled=busy||isBusy();}
    function action(fn,feedback=status){if(busy||isBusy())return idle;busy=true;onBusy(true);controls();idle=(async()=>{try{await fn();}catch(error){feedback.textContent=uiText('Plugin operation failed: {reason}',{reason:String(error?.message??error)});onError(error);}finally{busy=false;onBusy(false);controls();}})();return idle;}
    function button(key,fn,feedback){const element=text('button',key);element.type='button';element.addEventListener('click',()=>action(fn,feedback));return element;}
    const load=button('Load catalog',async()=>{
        catalogStatus.textContent='';clearPreview();
        const result=await fetchCatalog({signal:abort.signal});
        catalogList.replaceChildren();
        if(!result.plugins.length)catalogList.append(text('p','No plugins available.','note'));
        for(const entry of result.plugins){
            const card=node('article','','plugin-card');card.dataset.catalogPlugin=entry.id;
            card.append(node('h3',`${entry.name} · ${entry.version}`),node('p',entry.description),
                node('p',`${entry.id} · ${entry.license}`,'note'),node('p',permissions(entry.permissions),'note'));
            const source=text('a','Source');source.href=`${entry.repository}/tree/${entry.source_revision}`;
            source.target='_blank';source.rel='noopener noreferrer';
            const feedback=node('div','','note');feedback.role='status';
            const progress=node('progress');progress.hidden=true;progress.max=entry.package.size;
            progress.setAttribute('aria-label',uiText('Download and inspect'));progress.dataset.i18nAriaLabel='Download and inspect';
            const inspect=button('Download and inspect',async()=>{
                for(const status of catalogList.querySelectorAll('[role=status]'))status.textContent='';
                feedback.textContent=uiText('Loading…');clearPreview();
                progress.value=0;progress.hidden=false;
                try {
                    const m=await getManager();
                    showPreview(await previewCatalogPlugin(m,entry,{signal:abort.signal,onProgress:received=>{progress.value=received;}}),m);
                    feedback.textContent='';
                } finally {progress.hidden=true;}
            },feedback);inspect.dataset.catalogInspect=entry.id;
            const actions=node('div','','actions');actions.append(source,inspect);card.append(actions,progress,feedback);catalogList.append(card);
        }
        catalogStatus.textContent=uiText('Catalog updated. Choose a package to inspect before installing.');
    },catalogStatus);load.id='plugin-catalog-load';
    const submit=text('a','Submit a plugin');submit.href='https://github.com/qinains/i-plugins';submit.target='_blank';submit.rel='noopener noreferrer';
    const catalogActions=node('div','','actions');catalogActions.append(load,submit);
    catalog.append(text('h2','Plugin catalog'),text('p','Catalog listing does not grant permissions or verify publisher identity.','note'),catalogActions,catalogStatus,catalogList);
    function clearPreview(){previewBox.replaceChildren();previewBox.hidden=true;}
    function requestPersistentStorage(){
        if(storageRequested)return;
        storageRequested=true;
        // Request during the install gesture, without making installation depend on permission.
        try{void navigator.storage?.persist?.().catch(()=>{});}catch{}
    }
    function showPreview(p,m,{bundled=false}={}){
        clearPreview();
        previewBox.append(node('h3',`${p.manifest.name} · ${p.manifest.version}`),text('p',bundled?'Bundled with i':'Unverified publisher',bundled?'note':'plugin-warning'),node('p',p.manifest.id,'note'),node('p',permissions(p.manifest.permissions),'note'),node('p',p.digest,'plugin-digest note'));
        const tools=node('ul');for(const tool of p.manifest.tools)tools.append(node('li',`${tool.name} — ${tool.description}`));previewBox.append(tools,securityReport(p.securityChecks));
        const install=button('Install / update',async()=>{requestPersistentStorage();await m.install(p);clearPreview();file.value='';status.textContent=uiText('Installed. Enable it for a workspace. Updates require re-enabling.');await refresh();});install.id='plugin-install';
        const cancel=button('Cancel',async()=>{clearPreview();file.value='';});previewBox.append(install,cancel);previewBox.hidden=false;
        previewBox.scrollIntoView({block:'nearest'});
    }
    async function refresh(){
        const workspace=currentWorkspace();if(!workspace)return;
        const m=await getManager(),records=await m.list();list.replaceChildren();
        if(!records.length)list.append(text('p','No plugins installed.','note'));
        if(!isTemporaryWorkspace(workspace)&&!records.some(record=>record.id===PROMPT_PLUGIN)){
            const inspect=button('Inspect bundled prompt manager',async()=>{
                const response=await fetch(new URL('../plugin-pkg/builtin.prompts-1.0.0.hplugin.zip',import.meta.url),{credentials:'omit',redirect:'error',signal:abort.signal});
                if(!response.ok)throw new Error('Bundled prompt manager unavailable.');
                const preview=await m.preview(new Uint8Array(await response.arrayBuffer()));
                if(preview.manifest.id!==PROMPT_PLUGIN)throw new Error('Invalid bundled prompt manager.');
                showPreview(preview,m,{bundled:true});
            });inspect.id='inspect-builtin-prompts';list.append(inspect);
        }
        for(const record of records){
            const card=node('section','','plugin-card');card.dataset.pluginId=record.id;
            card.append(node('h3',`${record.manifest.name} · ${record.version}`),node('p',record.id,'note'),node('p',record.digest,'plugin-digest note'));
            const grant=record.grants.find(g=>g.workspaceId===workspace&&g.version===record.version&&g.digest===record.digest),available=record.status==='installed';
            card.append(text('p',!available?'Plugin files unavailable or damaged':grant?'Enabled':'Disabled','plugin-state'));
            if(available&&record.id===PROMPT_PLUGIN&&grant?.permissions.storage&&promptStore){
                card.append(await promptEditor({store:await promptStore(),workspaceId:workspace,defaultPrompt:await defaultPrompt(),isBusy:()=>busy||isBusy()||workspace!==currentWorkspace()}));
            }
            if(available){
                card.append(node('p',permissions(record.manifest.permissions),'note'));
                card.append(securityReport(record.securityChecks));
                const tools=node('ul');for(const tool of record.manifest.tools)tools.append(node('li',`${tool.name} — ${tool.description}`));card.append(tools);
            }
            const actions=node('div','','actions');
            if(available&&!isTemporaryWorkspace(workspace)){
                const toggle=button(grant?'Disable':'Enable for this workspace',async()=>{
                    if(currentWorkspace()!==workspace)throw new Error('Workspace changed. Reopen plugin settings.');
                    if(grant)await m.disable(workspace,record.id);
                    else{if(!confirm(uiText('Enable this plugin for the current workspace with these permissions?')+'\n'+permissions(record.manifest.permissions)))return;await m.enable(workspace,record.id,record.manifest.permissions);}
                    await refresh();
                });toggle.dataset.pluginAction=grant?'disable':'enable';actions.append(toggle);
                const clear=button('Clear private data…',async()=>{if(confirm(uiText('Clear this plugin’s private data in the current workspace? Project files are retained.'))){await m.clearData(workspace,record.id);status.textContent=uiText('Private plugin data cleared.');if(record.id===PROMPT_PLUGIN)await refresh();}});actions.append(clear);
            }else if(isTemporaryWorkspace(workspace))card.append(text('p','Plugins are unavailable in temporary workspaces.','note'));
            const uninstall=button('Uninstall…',async()=>{if(!confirm(uiText('Uninstall this plugin? Project files and private plugin data are retained.')))return;await m.uninstall(record.id);await refresh();});uninstall.dataset.pluginAction='uninstall';actions.append(uninstall);card.append(actions);list.append(card);
        }
        controls();
    }
    file.addEventListener('change',()=>{const selected=file.files[0];void idle.then(()=>action(async()=>{
        clearPreview();if(!selected)return;
        if(selected.size>10*1024*1024)throw new Error(uiText('Plugin package exceeds 10 MiB.'));
        const m=await getManager();showPreview(await m.preview(new Uint8Array(await selected.arrayBuffer())),m);
    }));});
    return {refresh:()=>action(refresh),updateControls:controls,dispose:()=>{abort.abort();panel.replaceChildren();}};
}
