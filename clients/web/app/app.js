import {originals,replaceWorking} from './state/history-evidence.js';
import {requiresPrivacy} from './state/records.js';
import {contextVersions,popProjection} from './state/history-checkpoint.js';
import {deliverySummary,meterDetails,referenceCost} from './meter.js';
import {amendmentIntent,amendmentPin,goalCommand,taskDraft} from './goal.js';
import {downloadBlob,publishArchive} from './download.js';
import {DEFAULT_CONFIGURATION,saveConfiguration,clearConfiguration,deleteProfile,getProfileNames,modelMaximum,modelSuggestions,harnessControls,parseHarnessControls,bindContextBudget} from './config.js';
import {loadConnections,saveConnection} from './connections.js';
import {cachePwaLocale,registerPwa} from './pwa.js';
import {requestCompletion,normalizeEndpoint,validateCustomHeaders} from './transport.js';
import {consumePairingFragment,connectionPluginDraft,configurationForManifest,validateConnectionPlugin,validateConnectionManifest,localHelperRequest,visiblePluginModels,loginAccount} from './connection-plugin.js';
import {openStateStore,withWorkspaceLock} from './state/store.js';
import {changeButtons,showReview} from './rewind.js';
import {recoverableFiles} from './file-recovery.js';
import {draftBackup} from './state/draft-backup.js';
import {displayName,listWorkspaceDirectories,isTemporaryWorkspace} from './workspaces.js';
import {opfsOpenWorkspace,opfsClearTmp,opfsFileVersion,opfsMetadata,opfsWithTransaction,opfsWrite} from './platform.js';
import {FileRefresh} from './file-refresh.js';
import {mountScratchControls} from './scratch-ui.js';
import {mountPreview} from './preview.js';
import {renderFileTree,viewState,persistentView} from './file-browser.js';
import {mountCommands,searchUserInputs} from './commands.js';
import {updateTitle,compactTitleFromHistory} from './titles.js';
import {TaskController,liveCommand} from './task-controller.js';
import {questionToolEvent} from './question-history.js';
import {eventSummary,harnessEvent} from './event-inbox.js';
import {createBrowserApplication} from './application.js';
import {node,renderMessage,renderModelBalanceError,toolLabel,projectWork} from './render.js';
import {toolState} from './chat-ui.js';
import {setDisclosure} from './state/transcript-checkpoint.js';
import {legacyWorkspace} from './state/migration.js';
import {applyWorkspaceTranslations,detectLanguage,loadLanguage,populateLanguageSelect,uiText} from './i18n.js';
import {openPluginStore} from './plugins/store.js';
import {inspectPluginPackage} from './plugins/runner.js';
import {mountPluginSettings} from './plugins/ui.js';
import {optionButtons} from './chat-ui.js';
import {composeDraft,mountComposer,stageText} from './composer.js';
import {mountHandoffs} from './handoff-ui.js';
import {mountPrivateMemory} from './private-memory.js';
import {editMessage,removeMessage} from './pending.js';
import {theme} from './theme.js';
import {openEditor} from './improve.js';
import {corsDownloads} from './cors-downloads.js';

const $=id=>document.getElementById(id);
function setText(id,key){const element=$(id);element.dataset.i18n=key;element.textContent=uiText(key);}
const appError=(key,values)=>new Error(uiText(key,values));
let store,controller,workspaces=new Map(),ui={key:'main',openedSessionIds:[],panels:{},scrollPositions:{}},activeId,updateLocked=false,ready=false;
let testController,selectedConnection='',uiQueue=Promise.resolve();
let localPluginController,pairing,pairingError,pendingPluginConnection='',localPluginActive='';
try{pairing=consumePairingFragment(location,history);}catch(error){pairingError=error;}
let preview,composerUi,handoffs,privateMemory;
let pluginUi,pluginBusy=false;
let recoveryBusy=false,recoveryScan=0;
let application;
let shownQuestion,shownApproval;
const questionDrafts=new WeakMap();
const asyncCards=new WeakMap();
const fileRefresh=new FileRefresh();
async function ensurePluginManager(){
    if(!application)throw appError('Application is not ready.');
    return (await application.plugins()).manager;
}
const tasks=new TaskController({
    sessions:()=>controller,blocked:()=>updateLocked||!!testController||!!localPluginController||pluginBusy||recoveryBusy||!ready,
    plugins:()=>application.plugins(),online:()=>navigator.onLine,
    connection:()=>({id:selectedConnection,config:agentConfiguration()}),
    validateConnection:()=>validateConfig(agentConfiguration()),
    changed:()=>{renderTabs();updateControls();if(active())renderStep(active());},append,report,refresh,redact:text=>redact(text),
    skipped:()=>uiLanguage.startsWith('zh')?'已跳过':uiText('Skipped'),
    transcriptChanged:record=>{if(record.id===activeId)renderTerminal(true);},
    focus:record=>{if(record.id===activeId)$('input').focus();},
    draftCleared:record=>{if(record.id===activeId){$('input').value='';composerUi.refresh();commandMenu?.hide();}},
    draftRestored:record=>{if(record.id===activeId){$('input').value=record.draft;composerUi.refresh();}},
    title:(record,title)=>{if(updateTitle(record,'first',redact(title))){controller.later(record);renderTabs();}},
});
let commandCatalog=[],commandMenu;
let viewQueue=Promise.resolve(),listedFiles=[];
const views=new Map();
function fileView(id=active()?.workspaceId){if(!views.has(id))views.set(id,viewState(workspaces.get(id)?.fileView));return views.get(id);}
function saveFileView(id){
    if(isTemporaryWorkspace(id))return Promise.resolve();
    const record=workspaces.get(id);if(!record)return Promise.resolve();
    record.fileView=persistentView(fileView(id));const snapshot=structuredClone(record);
    viewQueue=viewQueue.catch(()=>{}).then(()=>store.commitWorkspace(snapshot));viewQueue.catch(report);return viewQueue;
}
async function showFiles(visible){
    $('file-panel').hidden=!visible;ui.panels.files=visible;$('btn-files').setAttribute('aria-expanded',String(visible));
    await persistUi();
    if(visible)await refresh();
}
function renderFiles(){
    const record=active();if(!record)return;const state=fileView();
    renderFileTree($('file-list'),listedFiles,state,{temporary:isTemporaryWorkspace(record.workspaceId),toggle:(path,open)=>{state.expanded=state.expanded.filter(item=>item!==path);if(open)state.expanded.push(path);saveFileView(record.workspaceId);},select:path=>safe(()=>preview.show(path))()});
    $('recover-workspace-files').hidden=isTemporaryWorkspace(record.workspaceId)||
        listedFiles.some(file=>!file.directory&&!file.path.startsWith('/tmp/'))||
        ![...controller.records.values()].some(session=>session.workspaceId===record.workspaceId&&
            (controller.deferred.has(session)?session.hasWrites:session.history.some(message=>message.role==='tool'&&typeof message.content==='string'&&message.content.startsWith('Wrote '))));
    const selected=listedFiles.find(file=>file.path===state.selected&&!file.directory);
    $('file-details').hidden=!selected;
    if(selected){
        const size=new Intl.NumberFormat(uiLanguage,{style:'unit',unit:'byte',unitDisplay:'long'}).format(selected.size);
        $('file-details').textContent=`${selected.path} · ${size}`;
    }
}
let applied={...DEFAULT_CONFIGURATION},uiLanguage=DEFAULT_CONFIGURATION.language;
const streams=new Map(),downloads=new Map(),saveStates=new Map();
const active=()=>controller?.records.get(activeId);
const secrets=()=>[applied.api_key,applied.relay_token,$('api-key').value,$('relay-token').value].filter(Boolean);
const redact=text=>secrets().reduce((value,key)=>value.split(key).join('[redacted]'),String(text));
function report(error){
    const output=$('global-error'),connection=error?.code==='invalid_api_url';
    output.hidden=false;output.textContent=redact(connection?uiText(error.message):error.message??error);
    if(connection){
        output.dataset.connectionError='true';
        const button=node('button',uiText('Open connection settings'),'copy-btn');
        button.type='button';button.dataset.i18n='Open connection settings';button.addEventListener('click',openConnectionSettings);
        output.append(button);
    }else delete output.dataset.connectionError;
}
function safe(fn){return (...args)=>Promise.resolve().then(()=>fn(...args)).catch(report);}
function persistUi(){
    if(!store)return Promise.resolve();
    ui.activeSessionId=activeId;ui.activeWorkspaceId=active()?.workspaceId ?? ui.activeWorkspaceId;
    if(!isTemporaryWorkspace(ui.activeWorkspaceId))ui.lastPersistentSessionId=activeId;
    const snapshot=structuredClone(ui);
    snapshot.openedSessionIds=snapshot.openedSessionIds.filter(id=>!isTemporaryWorkspace(controller.records.get(id)?.workspaceId));
    if(isTemporaryWorkspace(snapshot.activeWorkspaceId)){snapshot.activeWorkspaceId=controller.records.get(ui.lastPersistentSessionId)?.workspaceId??'default';snapshot.activeSessionId=ui.lastPersistentSessionId;}
    uiQueue=uiQueue.catch(()=>{}).then(()=>store.commitUi(snapshot));
    uiQueue.catch(report);return uiQueue;
}
function append(record,text,type='system',dialogue,meta){
    if(!record)return;
    record.transcript.push({type,text:redact(text),...(dialogue?{dialogue,...meta}:{})});controller.later(record);if(record.id===activeId)renderTerminal(true);
}
async function reviewChanges(record,id,apply=false){
    const check=()=>{
        if(active()!==record||tasks.runningId||record.pendingMessages?.length||record.composerBlocks?.length)
            throw appError('Finish the current task and resolve queued work or attachments first.');
        if(id&&record.journal)throw appError('Resolve the interrupted tool batch first.');
    };
    const load=target=>withWorkspaceLock(record.workspaceId,async()=>{
        check();
        const agent=await controller.agent(record);
        check();
        const rows=JSON.stringify(record.fileChanges??[]);
        const diff=await agent.review_changes(rows,target,false);
        check();
        if(!apply)return diff;
        const question=uiText(id.startsWith('turn-')?'Rewind all recorded changes in this turn?':'Rewind this file?');
        const pages=diff.pages>1?' [1/'+diff.pages+']':'';
        if(!confirm(redact(diff.text)+'\n\n'+question+pages))return;
        check();
        return agent.review_changes(rows,target,true);
    });
    const result=await load(id);
    if(apply){
        if(result)await refresh();
    }else if(active()===record)showReview(id,result,load,redact);
}
let deferredRecord;
const pageStarts=new WeakMap(),renderedLines=new WeakMap();
const pageLength=120;
let displayedRecord;
let historyMove;
function scrollHistory(){
    const record=active(),output=$('output');
    if(!record||record!==displayedRecord)return;
    const lines=record.transcript,range=pageStarts.get(lines);
    if(!range)return;
    const top=output.scrollTop,down=top>range.top;
    record.scroll=top;
    if(top===range.top)return;
    range.top=top;
    clearTimeout(historyMove);
    const distance=()=>down?output.scrollHeight-output.clientHeight-output.scrollTop:output.scrollTop;
    if(!(down?range.paging:range.start>0)||distance()>96)return;
    // Let wheel/touch inertia settle. Streaming may redraw the same page;
    // a page change, a tab change or an active selection cancels navigation.
    historyMove=setTimeout(()=>{
        if(active()!==record||record.transcript!==lines||pageStarts.get(lines)?.start!==range.start||
            distance()>96||!document.getSelection()?.isCollapsed||
            output.contains(document.activeElement))return;
        const next=Math.max(0,range.start+(down?pageLength:-pageLength));
        pageStarts.set(lines,{start:next});
        renderTerminal(false,true);
    },100);
}
document.addEventListener('selectionchange',()=>{
    if(deferredRecord && document.getSelection()?.isCollapsed){
        if(deferredRecord===active())renderTerminal(true);
        deferredRecord=null;
    }
});
function renderTerminal(follow=false,navigate=false){
    const record=active();if(!record)return;
    const output=$('output'),previous=output.scrollTop;
    const selected=document.getSelection();
    if(follow&&!selected?.isCollapsed&&output.contains(selected?.anchorNode)){deferredRecord=record;return;}
    const pinned=output.scrollHeight-output.clientHeight-previous<32;
    const switched=displayedRecord!==record;
    const top=output.getBoundingClientRect().top;
    const anchor=!switched&&(navigate||!pinned)&&Array.from(output.children).find(el=>renderedLines.has(el)&&el.getBoundingClientRect().bottom>top);
    const offset=anchor&&anchor.getBoundingClientRect().top;
    const lines=record.transcript;
    const prior=pageStarts.get(lines);
    let start=Math.min(prior?.start??Infinity,Math.max(0,lines.length-pageLength));
    if(pinned&&follow&&!prior?.paging&&lines.length-start>pageLength*2)start=lines.length-pageLength;
    const end=Math.min(lines.length,start+pageLength*2);
    const range={start,paging:end<lines.length};
    pageStarts.set(lines,range);
    const move=next=>{
        pageStarts.set(lines,{start:next});
        renderTerminal(false,true);
    };
    let replacement;
    const nodes=projectWork(lines.slice(start,end),end===lines.length&&tasks.runningId===record.id).map(line=>{
        const el=renderMessage(line,{onChange:(target,expanded)=>{
            if(target&&Object.isFrozen(target)&&setDisclosure(record,target,expanded)){
                pageStarts.set(record.transcript,pageStarts.get(lines));
                renderTerminal(true);
            }
            controller.later(record);
        },onConfigure:openConnectionSettings});
        if(line.type==='system'&&line.changeTurn)
            changeButtons(el,record,line.changeTurn,redact,safe(id=>reviewChanges(record,id)));
        renderedLines.set(el,line.source??line);
        if(anchor&&renderedLines.get(anchor)===(line.source??line))replacement=el;
        return el;
    });
    if(start){
        const older=node('button','↑ '+start+' · '+uiText('Load earlier messages'),'copy-btn');
        older.type='button';
        older.onclick=()=>move(Math.max(0,start-pageLength));
        nodes.unshift(older);
    }
    if(end<lines.length){
        const newer=node('button','↓ '+(lines.length-end)+' · '+uiText('Load newer messages'),'copy-btn');
        newer.type='button';
        newer.onclick=()=>move(start+pageLength);
        const latest=node('button',uiText('Back to bottom'),'copy-btn');
        latest.type='button';
        latest.onclick=()=>{
            move(Math.max(0,lines.length-pageLength));
            output.scrollTop=output.scrollHeight;
            pageStarts.get(lines).top=record.scroll=output.scrollTop;
        };
        nodes.push(newer,latest);
    }
    output.replaceChildren(...nodes);
    displayedRecord=record;
    if(replacement?.isConnected)output.scrollTop+=replacement.getBoundingClientRect().top-offset;
    else if(navigate)output.scrollTop=0;
    else output.scrollTop=follow?(pinned?output.scrollHeight:previous):record.scroll??(switched&&start?output.scrollHeight:previous);
    range.top=output.scrollTop;
}
function renderTabs(){
    const record=active();if(!record)return;
    $('session-tabs').replaceChildren();
    for(const id of ui.openedSessionIds){
        const item=controller.records.get(id);if(!item || item.workspaceId!==record.workspaceId)continue;
        const group=node('div','','session-tab');group.setAttribute('role','presentation');group.dataset.active=String(id===activeId);
        const tab=node('button','','tab-main');
        if(tasks.pendingQuestion?.id===id||tasks.asyncQuestions(item).length){
            const alert=node('span','!','question-alert');alert.title='Waiting for your answer';tab.append(alert);
        }
        tab.append(node('span',`${item.status==='approval'?'● ':tasks.runningId===id&&tasks.pendingQuestion?.id!==id?'◌ ':''}${item.name}`,'tab-label'));
        tab.type='button';tab.role='tab';tab.dataset.sessionId=id;tab.setAttribute('aria-selected',String(id===activeId));
        tab.title=`${workspaces.get(item.workspaceId)?.name} · ${item.titleText??item.name}. Double-click to rename.`;
        tab.addEventListener('click',safe(()=>selectSession(id)));
        tab.addEventListener('dblclick',safe(async()=>{
            const record=await controller.openRecord(id);
            if(!record||tasks.runningId===id)return;
            const name=prompt(uiText('Conversation name:'),record.name);
            if(name){record.name=displayName(name);record.titleText=record.name;record.titleSource='manual';await controller.save(record);renderTabs();}
        }));
        const close=node('button','','tab-close');close.type='button';close.setAttribute('aria-label',uiText('Close {name}',{name:item.name}));close.title=close.getAttribute('aria-label');close.disabled=tasks.runningId===id;
        const icon=document.createElementNS('http://www.w3.org/2000/svg','svg');
        for(const [name,value]of Object.entries({width:'12',height:'12',viewBox:'0 0 16 16','aria-hidden':'true'}))icon.setAttribute(name,value);
        const path=document.createElementNS('http://www.w3.org/2000/svg','path');
        for(const [name,value]of Object.entries({d:'M4 4l8 8M12 4l-8 8',fill:'none',stroke:'currentColor','stroke-width':'1.5','stroke-linecap':'round'}))path.setAttribute(name,value);
        icon.append(path);close.append(icon);
        close.addEventListener('click',safe(()=>closeSession(id)));
        group.append(tab,close);$('session-tabs').append(group);
    }
    $('conversation-title').textContent=record.name;
    const workspaceName=workspaces.get(record.workspaceId)?.name??record.workspaceId;
    $('current-path').textContent=isTemporaryWorkspace(record.workspaceId)?uiText('{workspace} (temporary: reload discards all data) · /workspace',{workspace:workspaceName}):`${workspaceName} · /workspace`;
    $('workspace-select').value=record.workspaceId;
    renderStep(record);
    updateControls();
}
function renderStep(record){
    $('step-counter').textContent=Number.isSafeInteger(record.step)?
        uiText('Step {count}',{count:new Intl.NumberFormat(document.documentElement.lang).format(record.step)}):'';
    const meter=record.resourceMeter;
    const summary=deliverySummary(record),labels=summary?[summary]:[];
    if(Number.isSafeInteger(meter?.data?.requests)&&meter.data.requests>0){
        labels.push(`Req ${meter.data.requests}${Number.isSafeInteger(meter.data.request_limit)?'/'+meter.data.request_limit:''}`);
        if(!summary)labels.push(referenceCost(meter.data));
        if(meter.data.priced_responses<meter.data.requests)labels.push(`Priced ${meter.data.priced_responses}/${meter.data.requests}`);
        if(Number.isFinite(meter.data.price_limit_usd))labels.push(`Soft cap $${meter.data.price_limit_usd.toFixed(4)}`);
    }
    if(Number.isSafeInteger(meter?.context?.capacity)&&meter.context.capacity>0&&Number.isSafeInteger(meter.context.estimated_input_tokens))
        labels.push(`Ctx ~${Math.round(100*meter.context.estimated_input_tokens/meter.context.capacity)}%${meter.context.state==='hard_limit'?' (hard limit)':meter.context.state==='fold_threshold'?' (fold threshold)':''}`);
    else if(meter?.context?.source==='unknown_context_window')labels.push('Ctx unknown');
    const cache=meter?.usage?.cache_hit;
    if(Number.isSafeInteger(cache?.basis_points))labels.push(`Cache ${(cache.basis_points/100).toFixed(1)}%${cache.paired_responses<meter.usage.responses?` (${cache.paired_responses}/${meter.usage.responses})`:''}`);
    else if(meter?.usage?.responses>0)labels.push('Cache unknown');
    const resource=$('resource-meter'),split=meter?.data?.estimated_usd_breakdown;
    resource.textContent=labels.join(' · ');
    resource.title=split?Object.entries(split).map(([key,value])=>`${key.replaceAll('_',' ')} $${value.toFixed(6)}`).join(' · '):'';
}
function updateComposerAction(){
    const running=!!tasks.runningId&&tasks.runningId===activeId;
    const queueDraft=running&&!$('input').disabled&&!!$('input').value.trim();
    $('btn-send').hidden=running&&!queueDraft;
    const queued=(running||active()?.pendingMessages?.length)&&!liveCommand($('input').value)&&!/^\s*\/(goal|jobs|events|questions)(?:\s|$)/u.test($('input').value);
    setText('btn-send',queued?'Queue message':'Send');
    $('btn-cancel').hidden=!running||queueDraft;$('btn-cancel').disabled=!running;
}
function updateUnsentControl(){
    const record=active();
    $('export-unsent').hidden=!record||!controller.failed.has(record.id)||!(record.draft||record.composerBlocks?.length||record.pendingMessages?.length);
}
function updateControls(){
    privateMemory?.render();
    renderStreamStatus();
    const record=active(),blocked=!!tasks.runningId||!!testController||!!localPluginController||pluginBusy||recoveryBusy||updateLocked||!ready;
    const preparing=tasks.composerBlocked(activeId);
    $('plugins-btn').disabled=!ready||!!tasks.runningId||!!testController||!!localPluginController||recoveryBusy||updateLocked;
    $('input').disabled=!record||updateLocked||pluginBusy||recoveryBusy||!!testController||!!localPluginController||!ready||preparing;
    for(const id of ['btn-download','btn-upload','file-input','btn-new-session','btn-reset','btn-clear-tmp','btn-download-tmp','upload-target','btn-preview','refresh-preview','preview-scripts','preview-entry','preview-mode','preview-download-dependencies']){const el=$(id);if(el)el.disabled=blocked;}
    $('execution-mode').value=record?.mode??'ask';$('execution-mode').disabled=!record||updateLocked||pluginBusy||!!testController||!!localPluginController||!ready;
    $('mode-control').dataset.mode=record?.mode??'ask';setText('mode-hint',record?.mode==='auto'?'File changes without asking · Shift+Tab':'Shift+Tab to switch');
    $('btn-clear').disabled=!record||updateLocked||tasks.runningId===activeId;
    $('btn-send').disabled=!record||updateLocked||pluginBusy||recoveryBusy||!!testController||!!localPluginController||!ready||preparing||!!tasks.runningId&&tasks.runningId!==activeId;
    updateComposerAction();
    setText('status',!ready?'Unavailable':tasks.runningId?'Processing...':'Ready');
    setText('save-status',saveStates.get(activeId) ?? (ready?'Saved':'Opening storage…'));
    updateUnsentControl();
    $('model-name').textContent=applied.model||uiText('No model');
    $('running-notice').hidden=!tasks.runningId||tasks.runningId===activeId;
    if(tasks.runningId)$('running-notice').querySelector('span').textContent=uiText('{name} is running.',{name:controller.records.get(tasks.runningId)?.name??''});
    const approval=tasks.pendingApproval,owned=!!approval&&approval.id===activeId;
    $('approval-panel').hidden=!owned;
    if(approval!==shownApproval){
        shownApproval=approval;
        // A delayed click on an old button must still refer to the old request.
        for(const id of ['approve','deny']){
            const old=$(id),button=old.cloneNode(true);
            if(approval)button.addEventListener('click',()=>{
                if(activeId===approval.id)tasks.settleApproval(id==='approve',approval);
            });
            old.replaceWith(button);
        }
    }
    if(owned){$('approval-owner').textContent=`${workspaces.get(record.workspaceId)?.name} · ${record.name}`;$('approval-description').textContent=redact(approval.description);}
    const pendingQuestion=tasks.pendingQuestion;
    renderAsyncQuestions(record);
    const question=pendingQuestion&&pendingQuestion.id===activeId?pendingQuestion.spec:null;
    $('question-panel').hidden=!question;
    if(question!==shownQuestion){
        shownQuestion=question;
        $('question-text').textContent=question?redact(question.question):'';
        $('question-custom').value=questionDrafts.get(question)??'';
        $('question-custom').setCustomValidity('');
        $('question-options').replaceChildren(...optionButtons((question?.options??[]).map(label=>redact(label)),choice=>{
            if(tasks.pendingQuestion?.spec===question)replyToQuestion(choice);
        }));
        if(question){
            $('question-panel').scrollTop=0;
            if(document.activeElement===document.body||document.activeElement===$('input')&&!$('input').value){
                $('question-custom').focus({preventScroll:true});
            }
        }
    }
    for(const el of $('settings-modal').querySelectorAll('input,select,textarea,button')){
        if(!['close-settings','cancel-test','local-plugin-cancel','theme-select'].includes(el.id) && !el.dataset.settingsTab)el.disabled=blocked;
    }
    $('file-recovery').hidden=!record||isTemporaryWorkspace(record.workspaceId);
    $('find-recoverable-files').disabled||=!$('recovery-session').value;
    pluginUi?.updateControls();
    composerUi?.refresh();
    renderPending();
}
function renderAsyncQuestions(record){
    const pending=tasks.asyncQuestions(record),list=$('async-cards');
    const zh=uiLanguage.startsWith('zh');
    $('async-panel').hidden=!pending.length;
    $('async-title').textContent=tasks.waitingForAnswers(record)?
        (zh?'等待你回答或跳过':uiText('Waiting for your answer')):(zh?'待答问题':uiText('Pending questions'))+' ('+pending.length+')';
    const cards=pending.map(spec=>{
        if(asyncCards.has(spec))return asyncCards.get(spec);
        const kind=spec.kind==='optional'?(zh?'可选 · 不阻塞完成':'Optional · can finish without a reply'):
            spec.kind==='blocking'?(zh?'阻塞 · 继续前等待':'Blocking · waits before continuing'):
            (zh?'决策 · 仅继续独立读取':'Decision · independent reads only');
        const form=node('form'),label=node('strong',redact(spec.question));
        label.id='question-'+spec.id;
        const field=node('input'),send=node('button',uiText('Send')),skip=node('button',zh?'跳过':uiText('Skip'));
        field.placeholder=uiText('Reply or add details');
        field.autocomplete='off';field.required=true;field.setAttribute('aria-labelledby',label.id);
        field.oninput=()=>field.setCustomValidity('');
        send.type='submit';skip.type='button';
        const reply=(choice,discard=false)=>{
            if(record!==active())return;
            const text=field.value.trim();
            const response=discard?{skip:true}:{...(choice!==undefined?{choice}:{}),...(text?{text}:{})};
            if(!tasks.answerAsync(record,spec,response)){
                field.setCustomValidity(uiText('Use plain text up to 2048 bytes.'));
                field.reportValidity();
            }
        };
        skip.onclick=()=>reply(undefined,true);
        form.onsubmit=event=>{event.preventDefault();reply();};
        form.append(node('small',kind),label,...optionButtons(spec.options.map(option=>redact(option)),choice=>reply(choice)),field,send,skip);
        asyncCards.set(spec,form);
        return form;
    });
    // Keep existing controls mounted: tool activity must not steal focus or reset a draft.
    for(const card of Array.from(list.children))if(!cards.includes(card))card.remove();
    for(const card of cards)if(card.parentNode!==list)list.append(card);
}
function replyToQuestion(choice){
    const pending=tasks.pendingQuestion;
    if(!pending||pending.id!==activeId||pending.spec!==shownQuestion)return;
    const field=$('question-custom'),text=field.value.trim();
    if(text && (new TextEncoder().encode(text).length>2048 || /\p{Cc}/u.test(text))){
        field.setCustomValidity(uiText('Use plain text up to 2048 bytes.'));
        field.reportValidity();return;
    }
    if(choice===undefined&&!text)return;
    questionDrafts.delete(pending.spec);
    tasks.settleQuestion(activeId,{...(choice!==undefined?{choice}:{}),...(text?{text}:{})});
}
function renderPending(){
    const record=active(),entries=record?.pendingMessages??[];
    $('pending-messages').hidden=!entries.length;
    if(!entries.length){$('queue-list').replaceChildren();return;}
    $('queue-title').textContent=uiText('Pending messages ({count})',{count:entries.length});
    const failed=controller.failed.has(record.id);
    setText('queue-state',failed?'Queue not saved — copy messages before reloading.':record.queuePaused?'Queue paused':'Sends after the current task');
    const blocked=updateLocked||pluginBusy||!!testController||!!localPluginController||!ready;
    $('queue-resume').hidden=!record.queuePaused;$('queue-pause').hidden=!!record.queuePaused;
    $('queue-resume').disabled=controller.conflicts.has(record.id)||blocked||!!tasks.runningId&&tasks.runningId!==record.id||entries.some(entry=>entry.editDraft!=null);
    $('queue-pause').disabled=blocked;
    const rows=entries.map(entry=>{
        const row=node('div','','pending-message');row.dataset.pendingId=entry.id;
        const sending=tasks.queueSending?.id===record.id&&tasks.queueSending.messageId===entry.id;
        const button=(label,fn)=>{const el=node('button',uiText(label));el.type='button';el.disabled=blocked||sending;el.addEventListener('click',safe(async()=>{try{await fn();await controller.save(record);}finally{updateControls();}}));return el;};
        const actions=node('div','','pending-actions');
        if(entry.editDraft!=null){
            const editor=node('textarea');editor.value=entry.editDraft;editor.setAttribute('aria-label',uiText('Edit queued message'));
            editor.disabled=blocked||sending;
            editor.addEventListener('input',()=>{entry.editDraft=editor.value;controller.later(record);});row.append(editor);
            actions.append(button('Save',()=>{
                if(goalPromotion(entry.editDraft)!==undefined)
                    throw appError('Commands cannot be queued. Send a message instead.');
                editMessage(record,entry.id,entry.editDraft);
                harnessEvent(record,entry.id,'user_follow_up_edited');
            }),button('Discard edits',()=>{delete entry.editDraft;}));
        }else{
            row.append(node('p',redact(entry.visible).slice(0,500)));
            actions.append(button('Edit',()=>{record.queuePaused=true;entry.editDraft=entry.visible;}));
        }
        actions.append(button('Cancel message',()=>{
            if(removeMessage(record,entry.id))harnessEvent(record,entry.id,'user_follow_up_dropped');
        }));
        if(sending)actions.append(node('span',uiText('Sending…')));
        row.append(actions);return row;
    });
    $('queue-list').replaceChildren(...rows);
}
let streamFrame;
function scheduleStreamDraw(){
    if(streamFrame!=null)return;
    streamFrame=requestAnimationFrame(()=>{
        streamFrame=undefined;
        if(!streams.get(activeId)?.requestId)return;
        renderTerminal(true);
        renderStreamStatus();
    });
}
function renderStreamStatus(){
    const stream=streams.get(activeId),element=$('stream-status');
    element.hidden=!stream?.requestId;
    if(element.hidden){element.textContent='';return;}
    const count=stream.characters??0;
    const key=stream.phase==='reasoning'?'Model is reasoning… ({count} characters received)':stream.phase==='tool'?'Preparing tool: {name} ({count} characters received; not executed)':stream.phase==='text'?'Receiving response…':'Waiting for model…';
    element.textContent=uiText(key,{count,name:redact((stream.name||'…').slice(0,80))});
}
async function refresh(signal){
    const record=active();if(!record)return;
    return fileRefresh.run(async requestSignal=>{
        const agent=await controller.agent(record);requestSignal.throwIfAborted();
        return agent.list_files(requestSignal);
    },files=>{
    if(record.id!==activeId)return;
    listedFiles=files;renderFiles();
    $('workspace-note').textContent=workspaces.get(record.workspaceId)?.name ?? record.workspaceId;
    $('storage-origin').textContent=uiText(isTemporaryWorkspace(record.workspaceId)?'Site: {origin}. Temporary workspace: all files, including /workspace, are lost on reload.':'Site: {origin}. Workspace: {workspace}. /workspace files remain after reload; only /tmp files are temporary.',{origin:location.origin,workspace:workspaces.get(record.workspaceId)?.name??record.workspaceId});
    $('downloads').replaceChildren(...[...(downloads.get(record.id)?.values() ?? [])].map(artifact=>artifact.link));
    $('download-list').hidden=!downloads.get(record.id)?.size;
    },signal);
}
let selection=0;
async function selectSession(id){
    const request=++selection;
    const next=await controller.openRecord(id);
    if(request!==selection)return;
    if(!next)throw appError('Conversation not found.');
    const previous=active();if(previous){previous.draft=$('input').value;previous.scroll=$('output').scrollTop;await controller.flush(previous.id);}
    if(request!==selection)return;
    activeId=id;if(!ui.openedSessionIds.includes(id))ui.openedSessionIds.push(id);
    preview?.selectWorkspace(next.workspaceId);
    $('input').value=next.draft;composerUi?.refresh();renderTerminal();renderTabs();await persistUi();await refresh();updateControls();
    if(previous?.workspaceId!==next.workspaceId)await preview.restore(fileView(next.workspaceId));
}
async function newSession(workspaceId=active()?.workspaceId ?? 'default'){
    const record=await controller.create(workspaceId,uiText('New conversation'),selectedConnection);
    await selectSession(record.id);return record;
}
async function closeSession(id){
    if(tasks.runningId===id)throw appError('Stop the running task before closing its tab.');
    await controller.flush(id);ui.openedSessionIds=ui.openedSessionIds.filter(item=>item!==id);
    if(activeId===id){const old=active();const next=ui.openedSessionIds.find(key=>controller.records.get(key)?.workspaceId===old.workspaceId);if(next)await selectSession(next);else await newSession(old.workspaceId);}
    renderTabs();await persistUi();
}
function publish(id,archive){
    const record=controller.records.get(id);let list=downloads.get(id);if(!list){list=new Map();downloads.set(id,list);}
    list.get(archive.filename)?.dispose();
    const host=id===activeId?$('downloads'):document.createElement('div');const artifact=publishArchive(archive,host);
    list.set(archive.filename,artifact);artifact.link.textContent=`${workspaces.get(record.workspaceId)?.name} · ${record.name} · ${archive.filename}`;
    append(record,`ZIP ready: ${archive.filename}. Use its save link.`,'success');
    if(id===activeId){$('file-panel').hidden=false;ui.panels.files=true;persistUi();}
    if(id===activeId){$('download-list').hidden=false;$('download-list').open=true;}
    return artifact;
}
function onEvent(id,event){
    const record=controller.records.get(id);if(!record)return;
    tasks.activity(id,event.type==='tool'?{...event,arguments:redact(event.arguments)}:event);
    if(event.type==='live_input'||event.type==='await_answers'||event.type==='harness_tool')return;
    if(event.type==='lifecycle'){
        if(id===activeId)$('step-counter').dataset.lifecycle=event.phase;
        return;
    }
    if(event.type==='stream_start'){streams.set(id,{requestId:event.request_id,text:'',line:null});if(id===activeId)renderStreamStatus();return;}
    if(event.type==='stream_progress'){
        const stream=streams.get(id);if(stream?.requestId!==event.request_id)return;
        stream.phase=event.phase;stream.name=event.name;stream.characters=event.characters;
        if(id===activeId)renderStreamStatus();return;
    }
    if(['assistant_delta','reasoning_delta','stream_end','stream_error'].includes(event.type)){
        const stream=streams.get(id);if(stream?.requestId!==event.request_id)return;
        if(event.type==='reasoning_delta'){
            if(!stream.reasoningLine){stream.reasoningLine={type:'reasoning',text:'',pending:true,expanded:false};record.transcript.push(stream.reasoningLine);}
            stream.reasoning=(stream.reasoning??'')+event.text;stream.reasoningLine.text=redact(stream.reasoning);
        }else if(event.type==='assistant_delta'){
            if(!stream.line){stream.line={type:'assistant',text:'',pending:true};record.transcript.push(stream.line);}
            stream.text+=event.text;stream.line.text=redact(stream.text);
        }else{
            if(stream.line){delete stream.line.pending;if(event.type==='stream_error')stream.line.text+=' [incomplete]';}
            if(stream.reasoningLine){delete stream.reasoningLine.pending;if(event.type==='stream_error')stream.reasoningLine.text+=' [incomplete]';}
            stream.requestId=null;if(event.type==='stream_error')stream.text=null;
        }
        // Checkpoint the first visible text before reporting "Saved". A slow
        // stream must not turn a debounce into a write per token.
        const now=performance.now();
        if(event.type==='stream_end'||event.type==='stream_error'||
            (stream.line && (stream.savedAt==null || now-stream.savedAt>=15000))){
            stream.savedAt=now;
            controller.later(record);
        }
        if(id===activeId){
            if(stream.requestId)scheduleStreamDraw();
            else {
                if(streamFrame!=null)cancelAnimationFrame(streamFrame);
                streamFrame=undefined;
                renderTerminal(true);
                renderStreamStatus();
            }
        }
        return;
    }
    if(event.type==='reasoning_summary'){
        if(!streams.get(id)?.reasoningLine&&event.text){
            record.transcript.push({type:'reasoning',text:redact(event.text),expanded:false});
            controller.later(record);
            if(id===activeId)renderTerminal(true);
        }
        return;
    }
    if(event.type==='assistant'&&streams.get(id)?.text===event.text){streams.delete(id);return;}
    if(event.type==='step'){record.step=event.step;if(event.step===1)delete record.resourceMeter;if(id===activeId)renderStep(record);return;}
    if(event.type==='resources'){if(!event.internal&&event.data?.requests>0)tasks.requestStarted(id);record.resourceMeter={data:event.data,context:event.context,usage:event.usage};if(id===activeId)renderStep(record);return;}
    if(event.type==='request_audit')return;
    if(event.type==='draft_context_limit'){tasks.draftContextLimit(id);return;}
    if(event.type==='task_outcome'){
        const {host={},model={},terminal}=event.blockers??{};
        const categories=entries=>Object.entries(entries).map(([kind,count])=>`${kind.replaceAll('_',' ')} ×${count}`).join(', ');
        const parts=[terminal&&`Stopped: ${terminal.replaceAll('_',' ')}`,
            Object.keys(host).length>0&&`Host observed: ${categories(host)}`,
            Object.keys(model).length>0&&`Model reported: ${categories(model)}`].filter(Boolean);
        if(parts.length)append(record,parts.join(' · '),'system');
        return;
    }
    if(event.type==='verification'){
        append(record,event.passed?'Completion checks passed.':'Completion check failed.','tool');return;
    }
    if(event.type==='cancelled'){tasks.adapterCancelled(id);return;}
    if(questionToolEvent(event)){
        if(event.type==='tool_result'&&/^(?:ERROR|SKIPPED|INTERRUPTED):/u.test(event.text??''))
            append(record,event.text,'tool');
        return;
    }
    if(event.type==='tool'&&event.id!=null){
        const args=redact(event.arguments),label=toolLabel(redact(event.name),redact(event.subject??''),args);
        let group=record.transcript.at(-1);
        if(!group?.calls||Object.isFrozen(group)||group.calls.length>=64||record.step===1&&group.step!==1){
            group={type:'tool',step:record.step,text:label,calls:[]};record.transcript.push(group);
        }
        group.calls.push({id:event.id,label,step:record.step,arguments:args,pending:true,started:Date.now()});
        group.text=label;controller.later(record);if(id===activeId)renderTerminal(true);return;
    }
    if(event.type==='tool_result'&&event.id!=null){
        const group=record.transcript.findLast(line=>line.calls?.some(call=>call.pending&&call.id===event.id));
        const call=group?.calls.findLast(call=>call.pending&&call.id===event.id);
        if(call){
            const display=event.display??{};
            if(Number.isFinite(call.started)) call.elapsed_ms=Math.max(0,Date.now()-call.started);
            delete call.started;
            call.output=redact(display.output??event.text??'');call.pending=false;
            call.outcome=toolState({display,failed:event.failed,text:event.text,interrupted:event.interrupted});
            call.failed=call.outcome==='Failed';call.truncated=display.truncated===true;
            if(call.outcome==='Interrupted')call.interrupted=true;
            if(Number.isInteger(display.exit_code))call.exit_code=display.exit_code;
            if(Number.isFinite(display.elapsed_ms))call.elapsed_ms=display.elapsed_ms;
            if(call.truncated){
                const archive=/\[Tool output ([a-z\d-]{1,96}):/iu.exec(event.text??'')?.[1];
                if(archive)call.retained=`Continue with /outputs ${archive}`;
            }
            if(Array.isArray(display.diff?.rows)){
                const {path,rows,...flags}=display.diff;
                call.diff={...flags,path:redact(path),rows:rows.map(row=>row.text==null?row:{...row,text:redact(row.text)})};
            }
            controller.later(record);if(id===activeId)renderTerminal(true);return;
        }
    }
    append(record,event.text ?? '',event.type==='assistant'?'assistant':'tool');
}
function goalPromotion(text){
    return text.includes('/goal')?controller.Agent.goal_promotion(text):undefined;
}
async function submit(text){
    const record=active();if(!record||!text.trim())return;
    if(liveCommand(text)){
        await tasks.submit(record,text,privateMemory?.attachment(record));
        return;
    }
    const candidate=/^[!/]/u.test(text.trimStart())?'':record.composerBlocks?.length?composeDraft(record,text).text:text;
    if(amendmentIntent(candidate)){
        const zh=uiLanguage.startsWith('zh');
        if(!record.goal||record.goal.done)throw new Error(zh?'没有可追加的目标，原文未发送。':'No open goal to extend. Nothing sent.');
        if(record.composerBlocks?.some(block=>block.kind!=='text')||privateMemory?.attachment(record))
            throw new Error(zh?'请先移除附件，原文未发送。':'Remove attachments first. Nothing sent.');
        const command=record.goal.webDocument?'/goal append-doc':'/goal append';
        const original=candidate.trim(),body=record.goal.webDocument?taskDraft(original,record.goal.webDocument.count):original;
        const notice=body===original?'':body.includes('\n- [ ] after:#')?
            (zh?'将按顺序建立任务依赖，前一项验收后才解锁下一项，不自动执行。':'Prepare sequential tasks. Each waits for the previous acceptance. No automatic runs. '):
            (zh?'将连续编号项整理为独立任务，不自动执行。':'Numbered items become independent tasks, not automatic runs. ');
        if(confirm(notice+(zh?`将原文整理为 ${command} 草稿？请检查并再次提交才会追加。取消保留原文，不发送。`:
            `Prepare an editable ${command} draft? Review and submit again to apply. Cancel keeps the original unsent.`))){
            const input=$('input'),{goal,revision}=record;
            const pin=goal.webDocument?` --at ${await amendmentPin(record)}`:'';
            if(active()!==record||record.goal!==goal||record.revision!==revision||input.value!==text||
                (record.composerBlocks?.length?composeDraft(record,text).text:text)!==candidate)
                throw appError(zh?'草稿或目标已变化，请重新检查。':'Draft or goal changed. Review again.');
            record.composerBlocks=[];
            input.value=command+pin+' '+body;input.dispatchEvent(new Event('input',{bubbles:true}));
            commandMenu?.hide();input.focus();
        }
        return;
    }
    const promotion=goalPromotion(text);
    if(promotion!==undefined||/^\/goal(?:\s|$)/u.test(text.trim())){
        if(record.composerBlocks?.length||promotion!==undefined&&privateMemory?.attachment(record))
            throw appError('Remove attachments before using /goal.');
        const message=await goalCommand(record,promotion??text.trim().slice(5).trim(),{
            promote:promotion!==undefined,
            isCurrent:()=>activeId===record.id&&controller.records.get(record.id)===record&&!updateLocked,
            confirmFork:message=>$('input').value===text&&confirm(message),
            openFork:async id=>{if($('input').value===text){$('input').value='';await selectSession(id);}},
            pickVolumes:()=>new Promise(resolve=>{
                const input=document.createElement('input');
                input.type='file';input.multiple=true;input.accept='.json';
                input.onchange=()=>resolve(input.files);
                input.oncancel=()=>resolve([]);
                input.click();
            }),
            download:(blob,name)=>{
                if(activeId!==record.id)throw appError('Session changed during download.');
                downloadBlob(blob,name);
            },
            fileScope:async(id,fn)=>opfsWithTransaction(await opfsOpenWorkspace(id),'shared',lease=>fn(path=>opfsFileVersion(lease,path))),
            tasks,sessions:controller,blocked:updateLocked||testController||localPluginController||pluginBusy,
        });
        if(message){
            if(activeId===record.id&&$('input').value===text){
                $('input').value='';$('input').dispatchEvent(new Event('input',{bubbles:true}));commandMenu?.hide();
            }
            append(record,redact(message),'system');
        }
        return;
    }
    if(/^\/(jobs|events|questions|export)(?:\s|$)/u.test(text.trim())){
        const [name,action,...ids]=text.trim().split(/\s+/u);
        if(record.composerBlocks?.length)throw appError('Remove attachments before using this command.');
        if(name==='/jobs'||name==='/questions'){
            if(action)throw appError('Usage: '+name);
            append(record,name==='/jobs'?tasks.jobs(record):tasks.questions(record),'system');
        }else if(name==='/events'){
            if(ids.length)throw appError('Usage: /events [tool|network|approval|question|goal]');
            append(record,eventSummary(record,action),'system');
        }else{
            if(tasks.runningId===record.id)throw appError('Finish this task before exporting.');
            if(action&&!['preview','save'].includes(action)||ids.length>4)throw appError('Usage: /export preview [OUTPUT_ID ...]');
            const selected=[],privateContext=record.history.some(requiresPrivacy);
            for(const id of (privateContext?[]:ids)){
                const page=await store.outputAction(record.id,{action:'page',id,offset:0,limit:8192});
                if(!page)throw appError('Evidence not found.');
                selected.push([id,page.text+(page.next_offset==null?'':'\n[excerpt: more bytes omitted]')]);
            }
            const history=privateContext?[{_i_private_context_used:true}]:(await originals(record)).history
                .filter(message=>['user','assistant'].includes(message.role)&&!message._i_tool_images)
                .map(({role,content})=>({role,content:Array.isArray(content)?content.map(({type,text})=>({type,text:typeof text==='string'?text:undefined})):content}));
            $('session-export-text').textContent=redact(controller.Agent.session_export(JSON.stringify(history),JSON.stringify(selected)));
            if(!$('session-export').open)$('session-export').showModal();
        }
        if(activeId===record.id){$('input').value='';$('input').dispatchEvent(new Event('input',{bubbles:true}));commandMenu?.hide();}
        return;
    }
    if(/^\/(fork|context|rewind)(?:\s|$)/u.test(text.trim())){
        if(tasks.runningId||record.pendingMessages?.length||record.composerBlocks?.length)
            throw appError('Finish the current task and resolve queued work or attachments first.');
        const [command,...args]=text.trim().split(/\s+/u);
        if(command==='/rewind'){
            const listing=!args.length||args.length===1&&args[0]==='list';
            const apply=args[0]==='apply'&&args.length===2;
            if(!listing&&!apply&&args.length!==1)throw appError('Usage: /rewind [list|ID[@PAGE]|apply ID]');
            const id=listing?'':args[apply?1:0];
            if(apply&&id.includes('@'))throw appError('Page numbers are for preview only.');
            await reviewChanges(record,id,apply);
            if(active()===record&&$('input').value===text){
                $('input').value='';$('input').dispatchEvent(new Event('input',{bubbles:true}));commandMenu?.hide();
            }
            return;
        }
        const result=await withWorkspaceLock(record.workspaceId,async()=>{
            if(command==='/fork'){
                if(args[0]==='--worktree')throw appError('Git worktree forks are available only in the native console.');
                if(args.length>1||args.length&&(!/^\d+$/u.test(args[0])||Number(args[0])>0xffffffff))throw appError('Usage: /fork [USER_MESSAGE_INDEX]');
                return {branch:await controller.fork(await originals(record),args.length?Number(args[0]):undefined,redact)};
            }
            if(command==='/context'){
                const diff=args[0]==='diff';
                if(diff?args.length>2||!(/^[1-4]$/u.test(args[1]??'1')):
                    args.length>1||args.length&&!['show','undo'].includes(args[0]))
                    throw appError('Usage: /context [show|diff [1-4]|undo]');
                if(args[0]==='undo'){
                    if(!record.contextUndo)throw appError('No previous context projection.');
                    if(record.journal)throw appError('Resolve the interrupted tool batch first.');
                    const agent=await controller.configure(record,agentConfiguration(),selectedConnection);
                    const source=await originals(record);
                    const history=JSON.stringify(source.history),candidate=JSON.stringify(record.contextUndo.folds??null);
                    agent.validate_projection(history,candidate);
                    const previous=record.contextFolds,undo=record.contextUndo;
                    popProjection(record);
                    try{await replaceWorking(record,source,()=>controller.save(record));}catch(error){record.contextFolds=previous;record.contextUndo=undo;throw error;}
                    agent.import_context(history,candidate);
                }
                const source=await originals(record);
                return {text:controller.Agent.inspect_versions(JSON.stringify(source.history),
                    JSON.stringify(contextVersions(source)),diff?Number(args[1]??1):undefined)};
            }
        });
        $('input').value='';$('input').dispatchEvent(new Event('input',{bubbles:true}));commandMenu?.hide();
        if(result.branch)await selectSession(result.branch.id);
        else if(result.text&&active()===record)showReview('',result,null,redact,text.trim());
        return;
    }
    if(['/meter','/cache'].includes(text.trim())){
        if(record.composerBlocks?.length)throw appError('Remove attachments before using /meter.');
        $('input').value='';$('input').dispatchEvent(new Event('input',{bubbles:true}));commandMenu?.hide();
        append(record,meterDetails(record.resourceMeter),'system');
        return;
    }
    if(text.trim()==='/memory'){
        if(tasks.runningId||record.pendingMessages?.length)throw appError('Private memory can only be attached while idle with no queued tasks.');
        privateMemory.open();
        $('input').value='';privateMemory.render();composerUi.refresh();commandMenu?.hide();return;
    }
    if(text.trim()==='/handoff'||text.trim()==='/inbox'){
        $('input').value='';$('input').dispatchEvent(new Event('input',{bubbles:true}));commandMenu?.hide();handoffs?.open();return;
    }
    if(/^\/reflect(?:\s|$)/u.test(text.trimStart()))return reflectConversation(record,text.trim());
    if(/^\/verify(?:\s|$)/u.test(text.trimStart())){
        if(tasks.runningId||record.pendingMessages?.length||updateLocked||testController||localPluginController||pluginBusy)
            throw appError('Finish or stop the current task first.');
        const [header,...lines]=text.trim().split(/\r?\n/u),task=lines.join('\n').trim();
        const plan=header.slice('/verify'.length).trim();
        if(!task||!plan.startsWith('{')||new TextEncoder().encode(plan).length>16384)
            throw appError('Usage: /verify JSON_PLAN, then enter the task on a new line.');
        JSON.parse(plan);
        await tasks.send(record,task,structuredClone(record.composerBlocks??[]),null,null,plan);return;
    }
    if(/^\/history(?:\s|$)/u.test(text.trimStart())){
        let query=text.trim().slice('/history'.length).trim(),role='user';
        const roleFlag=query.match(/^--(assistant|tool)(?:\s|$)/u);
        if(roleFlag){query=query.slice(roleFlag[0].length).trim();role=roleFlag[1];}
        if(/[\r\n]/u.test(text.trim())||new TextEncoder().encode(query).length>256)
            throw appError('Usage: /history [QUERY]');
        if(record.composerBlocks?.length)throw appError('Remove attachments before using /history.');
        $('input').value='';$('input').dispatchEvent(new Event('input',{bubbles:true}));commandMenu?.hide();
        const matches=searchUserInputs((await originals(record)).history,query,role);
        append(record,matches.length?['History (up to 20 results, newest first):',...matches.map((line,i)=>`  ${i+1}. ${line}`)].join('\n'):
            'No matching messages in this session.');
        return;
    }
    if(/^\/outputs(?:\s|$)/u.test(text.trimStart())){
        const parts=text.trim().split(/\s+/u).slice(1);
        const search=parts[0]==='--find';
        if((search?parts.length<4:parts.length>2)||/[\r\n]/u.test(text.trim()))throw appError('Usage: /outputs [ID [OFFSET] | --start N | --find ID OFFSET QUERY]');
        if(record.composerBlocks?.length)throw appError('Remove attachments before using /outputs.');
        $('input').value='';$('input').dispatchEvent(new Event('input',{bubbles:true}));commandMenu?.hide();
        let output;
        if(search){
            const [,id,offset,...terms]=parts,query=terms.join(' ');
            const matches=await store.outputAction(record.id,{action:'search_outputs',id,query,offset:Number(offset)});
            if(!matches)throw appError('Archived output not found.');
            output=['Archive matches:',...(matches.matches.length?matches.matches.map(row=>`  /outputs ${id} ${row.offset}  ${row.preview}`):['  (none in this window)']),
                ...(matches.next_offset==null?[]:[`More: /outputs --find ${id} ${matches.next_offset} ${query}`])].join('\n');
        }else if(parts.length&&parts[0]!=='--start'){
            const page=await store.outputAction(record.id,{action:'page',id:parts[0],offset:Number(parts[1]??0)});
            if(!page)throw appError('Archived output not found.');
            output=page.text+(page.next_offset==null?'\n[end of archived output]':`\nNext: /outputs ${parts[0]} ${page.next_offset}`);
        }else{
            const {outputs,next_start}=await store.outputAction(record.id,{action:'list',start:Number(parts[1]??0)});
            output=['Archived tool text (newest first):',...(outputs.length?outputs.map(row=>`  ${row.id}  ${row.tool}  ${row.bytes}/${row.original_bytes} bytes`):['  (none)']),
                ...(next_start==null?[]:[`More: /outputs --start ${next_start}`])].join('\n');
        }
        if(activeId===record.id){
            const terminal=$('output');
            terminal.append(renderMessage({type:'system',text:redact(output)}));
            terminal.scrollTop=terminal.scrollHeight;
        }
        return;
    }
    if(await tasks.submit(record,text,/^[\/!]/u.test(text.trimStart())?null:privateMemory?.attachment(record)))return;
    text=text.trim();record.draft='';$('input').value='';append(record,`> ${text}`,'user');
    commandMenu?.hide();
    if(text.startsWith('!')){append(record,uiText('Shell commands are disabled in browser mode.'),'error');return;}
    if(text==='/help'){append(record,commandCatalog.filter(command=>command.platforms.includes('web')).map(command=>`${command.name}${command.arguments.length?' '+command.arguments.join('|'):''} — ${uiText(command.description)}`).join('\n'));return;}
    if(/^\/mode(?:\s|$)/u.test(text)){const value=text.split(/\s+/u);if(value.length===1||value[1]==='status'&&value.length===2)append(record,uiText('Mode: {mode}',{mode:record.mode??'ask'}));else if(value.length===2&&['ask','auto'].includes(value[1]))await changeMode(value[1]);else append(record,uiText('Usage: /mode [ask|auto|status]'),'error');return;}
    if(text==='/clear'){record.transcript=[];renderTerminal();await controller.save(record);return;}
    if(text==='/new'){await newSession();return;}
    if(text==='/files'){await showFiles(true);return;}
    if(text==='/download'){await tasks.run(record,async(agent,signal)=>{const zip=await agent.export_zip('{}',signal);signal.throwIfAborted();publish(record.id,zip);},{readOnly:true});return;}
    if(text.startsWith('/download ')){await tasks.run(record,async(agent,signal)=>{const zip=await agent.export_zip(JSON.stringify({paths:[text.slice(10).trim()]}),signal);signal.throwIfAborted();publish(record.id,zip);},{readOnly:true});return;}
    if(text==='/resume'){showHistory();return;}
    if(text.startsWith('/resume ')){const value=text.slice(8).trim(),matches=[...controller.records.values()].filter(item=>item.workspaceId===record.workspaceId&&(item.id===value||item.name===value));if(matches.length!==1)throw new Error(uiText('Choose a unique conversation from /resume.'));await selectSession(matches[0].id);return;}
    if(text==='/config'){openSettings();return;}
    if(text.startsWith('/')){append(record,uiText('Unknown command. Use /help.'),'error');return;}
}
async function reflectConversation(record,text){
    const parts=text.split(/\s+/u),scope=parts[1]??'all';
    if(parts.length>2||!['all','user','assistant'].includes(scope))throw appError('Usage: /reflect [all|user|assistant]');
    if(tasks.runningId||record.pendingMessages?.length||updateLocked||testController||localPluginController||pluginBusy)throw appError('Finish or stop the current task first.');
    if(record.composerBlocks?.length)throw appError('Remove attachments before using /reflect.');
    if(!navigator.onLine)throw appError('Reflection requires a model connection.');
    const config=agentConfiguration(),connection=selectedConnection;validateConfig(config);
    if(!confirm(uiText('Reflection sends selected conversation text to the current model in one extra request. It does not change history, instructions or files. Continue?')))return;
    record.draft='';$('input').value='';composerUi.refresh();commandMenu?.hide();
    await tasks.run(record,async(_agent,signal)=>{
        const agent=await controller.configure(record,config,connection);
        signal.throwIfAborted();
        const cancel=()=>agent.cancel();signal.addEventListener('abort',cancel,{once:true});
        try{const result=await agent.reflect(scope);signal.throwIfAborted();append(record,result,'analysis');}
        catch(error){if(signal.aborted){append(record,uiText('Reflection cancelled.'));return;}throw error;}
        finally{signal.removeEventListener('abort',cancel);}
    },{readOnly:true});
}
async function changeMode(mode){
    if(!['ask','auto'].includes(mode)||updateLocked||testController)throw appError('Cannot change execution mode now.');
    const record=active();if(!record)return;
    tasks.setMode(record,mode);
    try{await controller.save(record);}
    catch(error){tasks.setMode(record,'ask');throw error;}
    finally{updateControls();}
    append(record,uiText('Mode: {mode}',{mode}));
}
async function upload(files){
    const record=active();if(!record)return;
    await tasks.run(record,async(agent,signal)=>{
        for(const file of files){
            signal.throwIfAborted();
            if(file.size>8*1024*1024)throw appError('{name} exceeds 8 MiB.',{name:file.name});
            const path=$('upload-target').value+(file.webkitRelativePath||file.name);
            const expected=await opfsFileVersion(await opfsOpenWorkspace(record.workspaceId),path,signal);
            signal.throwIfAborted();
            if(expected!==null&&!await tasks.approve(record.id,uiText('Overwrite uploaded file {path}?',{path}))){append(record,uiText('Skipped {path}',{path}));continue;}
            const bytes=new Uint8Array(await file.arrayBuffer());signal.throwIfAborted();
            await agent.upload(path,bytes,signal,expected);append(record,uiText('Uploaded: {path} ({count} bytes)',{path,count:new Intl.NumberFormat(uiLanguage).format(file.size)}),'success');
        }
    });
}
function currentConfiguration(){
    return {base_url:$('base-url').value.trim(),model:$('model').value.trim(),api_key:$('api-key').value,protocol:$('protocol').value,max_tokens:Number($('max-tokens').value),reasoning_effort:$('reasoning-effort').value,use_max_tokens:$('use-max-tokens').checked,language:uiLanguage,transport:$('transport').value,stream:$('stream').checked,relay_token:$('relay-token').value,custom_headers:$('custom-headers').value.trim()};
}
function agentConfiguration(){const {language,...config}=bindContextBudget(applied);return config;}
function clearLocalPluginForm(){
    localPluginActive='';
    for(const id of ['local-plugin-identity','local-plugin-status','local-plugin-account','local-plugin-model']){
        const field=$(id);delete field.dataset.i18n;field.replaceChildren();
    }
}
function restoreConfiguration(config){
    if(localPluginController)throw appError('Finish the active request first.');
    pendingPluginConnection='';clearLocalPluginForm();
    for(const [id,key]of [['base-url','base_url'],['model','model'],['api-key','api_key'],['protocol','protocol'],['relay-token','relay_token'],['custom-headers','custom_headers'],['reasoning-effort','reasoning_effort'],['max-tokens','max_tokens'],['transport','transport']])$(id).value=config[key] ?? DEFAULT_CONFIGURATION[key];
    const controls=harnessControls(bindContextBudget(config));$('harness-controls').value=Object.keys(controls).length?JSON.stringify(controls,null,2):'';
    $('stream').checked=config.stream;$('use-max-tokens').checked=config.use_max_tokens;updateTransport();updateEndpoint();
}
function setUiLanguage(language){
    uiLanguage=language;$('lang-select').value=language;applyWorkspaceTranslations(language);
    cachePwaLocale(language);
}
function openPluginPairing(pair){
    restoreConfiguration(connectionPluginDraft(DEFAULT_CONFIGURATION,pair));
    pendingPluginConnection=crypto.randomUUID();$('profile-select').value='';$('remember-config').checked=false;
    openSettings();document.querySelector('[data-settings-tab=connection]').click();setText('config-status','New plugin connection (unsaved).');
}
function updateTransport(){
    const relay=$('transport').value==='relay',local=$('transport').value==='plugin';
    $('relay-options').hidden=!relay;
    $('local-plugin-options').hidden=!local;
    $('local-plugin-command').textContent=`i plugins serve chatgpt --origin ${location.origin}`;
    $('connection-extra').hidden=relay||local;$('cors-help').hidden=relay||local;
    for(const id of ['base-url','api-key','protocol','model'])$(id).closest('.form-field').hidden=local;
    $('stream').closest('label').hidden=local;
    if(local){if(!['responses','anthropic'].includes($('protocol').value))$('protocol').value='responses';$('stream').checked=true;}
}
function changeTransport(){
    const wasLocal=!$('local-plugin-options').hidden,isLocal=$('transport').value==='plugin';
    if(wasLocal!==isLocal){
        pendingPluginConnection='';
        for(const id of ['base-url','api-key','model','custom-headers','relay-token'])$(id).value='';
        clearLocalPluginForm();
    }
    updateTransport();updateEndpoint();
}
function pluginAccounts(status){
    const accounts=Array.isArray(status?.accounts)?status.accounts:[];
    const options=accounts.filter(account=>typeof account?.id==='string'&&account.id.length>0&&account.id.length<=256&&typeof account.label==='string'&&account.label.length<=256).map(account=>{
        const option=node('option',account.label);option.value=account.id;option.dataset.signedIn=String(account.signed_in===true);return option;
    });
    const add=node('option',uiText('Add provider account'));add.value='__new__';
    $('local-plugin-account').replaceChildren(...options,add);
    localPluginActive=typeof status?.active==='string'?status.active:'';
    $('local-plugin-account').value=loginAccount(status)??'__new__';
}
async function localPluginAction(action){
    if(localPluginController||tasks.runningId||testController||pluginBusy||updateLocked||!ready)return;
    let config=currentConfiguration();
    try{validateConnectionPlugin(config);}catch{setText('local-plugin-status','Pair this browser using the link printed by the local plugin.');return;}
    localPluginController=new AbortController();const {signal}=localPluginController;
    $('local-plugin-cancel').hidden=action!=='login';updateControls();
    try{
        const manifest=validateConnectionManifest(await localHelperRequest(config,'manifest',{signal}));
        config=configurationForManifest(config,manifest,{draft:!!pendingPluginConnection});
        $('protocol').value=config.protocol;$('base-url').value=config.base_url;updateEndpoint();
        $('local-plugin-identity').textContent=`${manifest.name} (${manifest.id})`;
        let logout;
        if(action==='login'){
            const status=await localHelperRequest(config,'status',{signal});
            const account=loginAccount(status,$('local-plugin-account').value||undefined);
            if(status?.accounts?.length&&(config.protocol==='anthropic'||!account||status.active&&status.active!==account)
                &&!confirm(uiText('Changing this account or tenant may send existing conversation history to a different recipient. Apply this credential change?'))){pluginAccounts(status);return;}
            setText('local-plugin-status','Waiting for provider login…');
            await localHelperRequest(config,'login',{body:account?{account}:{},signal});
        }
        if(action==='logout'){
            const account=$('local-plugin-account').value;logout=await localHelperRequest(config,'logout',{body:account&&account!=='__new__'?{account}:{},signal});
        }
        if(action==='select')await localHelperRequest(config,'select',{body:{account:$('local-plugin-account').value},signal});
        const status=await localHelperRequest(config,'status',{signal});signal.throwIfAborted();pluginAccounts(status);
        const models=visiblePluginModels(status?.active?await localHelperRequest(config,'models',{signal}):null);
        signal.throwIfAborted();
        const none=node('option',uiText('Select a model returned by your local plugin.'));none.value='';
        $('local-plugin-model').replaceChildren(none,...models.map(({slug,display_name})=>{const option=node('option',display_name);option.value=slug;return option;}));
        if(pendingPluginConnection&&!$('model').value&&models.length)$('model').value=models[0].slug;
        $('local-plugin-model').value=$('model').value;
        setText('local-plugin-status',action==='select'?'Plugin account selected.':action==='logout'
            ?logout?.remote_revocation_confirmed===false?'Signed out locally; remote revocation was not confirmed.':'Plugin account signed out.'
            :status?.active?'Plugin accounts and models refreshed.':'No signed-in plugin account.');
    }catch{
        setText('local-plugin-status',signal.aborted?'Provider login cancelled.':'Local helper request failed.');
    }finally{localPluginController=null;$('local-plugin-cancel').hidden=true;updateControls();}
}
function updateEndpoint(){
    const anthropic=$('protocol').value==='anthropic';
    const responses=$('protocol').value==='responses';
    $('base-url').placeholder=anthropic?'https://api.anthropic.com':responses?'https://api.openai.com/v1':'https://api.deepseek.com';
    setText('endpoint-help',anthropic?'Enter the API root URL, /v1, or full /v1/messages URL.':responses?'Enter the API root URL, /v1, or full /v1/responses URL.':'Enter the API root URL or full /chat/completions URL. The endpoint is appended only once.');
    const maximum=modelMaximum(currentConfiguration());
    const suggestions=modelSuggestions(currentConfiguration());
    $('model-options').replaceChildren(...suggestions.map(name=>{const option=node('option');option.value=name;return option;}));
    setText('model-help',suggestions.length?'Reference models from provider documentation, not your account permissions. Select a suggestion or enter a model ID manually.':'Enter the model ID supplied by your API provider. No verified model catalog or thinking capabilities are available for this endpoint.');
    $('use-model-max').hidden=!maximum;$('reasoning-options').hidden=!maximum&&!responses;
    setText('reasoning-label',responses?'Thinking effort (Responses)':'Thinking mode (DeepSeek)');
    for(const option of $('reasoning-effort').options){
        option.hidden=option.disabled=(option.value==='max'&&responses)||(['medium','xhigh'].includes(option.value)&&!responses);
    }
    if($('reasoning-effort').selectedOptions[0]?.disabled)$('reasoning-effort').value='default';
    if(maximum){$('max-tokens').max=maximum;$('use-max-tokens').checked=true;}else $('max-tokens').removeAttribute('max');
    $('token-parameter-option').hidden=anthropic||responses||!!maximum;
    $('anthropic-tokens-note').hidden=!anthropic;$('responses-tokens-note').hidden=!responses;
    try{$('resolved-endpoint').textContent=uiText('Request URL: {url}',{url:normalizeEndpoint($('base-url').value.trim(),$('protocol').value)});}catch{$('resolved-endpoint').textContent=uiText('The request URL appears after a valid API URL is entered.');}
}
function validateConfig(config){
    if(config.transport==='plugin')validateConnectionPlugin(config);
    normalizeEndpoint(config.base_url,config.protocol);
    try{validateCustomHeaders(config.custom_headers);}catch(error){throw appError(error.message);}
    if(!config.model.trim()||!Number.isSafeInteger(config.max_tokens)||config.max_tokens<1)throw appError('Model and a positive output token limit are required.');
    const maximum=modelMaximum(config);
    if(maximum&&config.max_tokens>maximum)throw appError('DeepSeek maximum output tokens: {count}.',{count:new Intl.NumberFormat(uiLanguage).format(maximum)});
    if(config.transport==='relay'&&!config.relay_token)throw appError('Relay access token is required.');
}
function updateProfiles(){
    const connections=loadConnections(localStorage);let names={};try{names=JSON.parse(localStorage.getItem('i_harness_connection_names')??'{}');}catch{}
    const memory=node('option',uiText('This session only'));memory.dataset.i18n='This session only';$('profile-select').replaceChildren(memory);
    $('profile-select').firstChild.value='';
    for(const item of connections.records){const option=node('option',names[item.id] ?? item.name);option.value=item.id;$('profile-select').append(option);}
    $('profile-select').value=selectedConnection;
}
function saveConfig(){
    if(tasks.runningId||testController||localPluginController||updateLocked)throw appError('Finish the active request first.');
    const config=bindContextBudget({...currentConfiguration(),...parseHarnessControls($('harness-controls').value)});validateConfig(config);
    if(!pendingPluginConnection&&(config.api_key!==applied.api_key||config.custom_headers!==applied.custom_headers) && [...controller.records.values()].some(record=>record.connectionId===selectedConnection&&(controller.deferred.has(record)||record.history.some(message=>message.role==='user'))) && !confirm(uiText('Changing this account or tenant may send existing conversation history to a different recipient. Apply this credential change?')))return;
    const remember=$('remember-config').checked;
    const nextId=pendingPluginConnection||(remember
        ? (selectedConnection&&getProfileNames(localStorage).includes(selectedConnection)?selectedConnection:crypto.randomUUID())
        : selectedConnection);
    if(remember){
        saveConnection(localStorage,nextId,config);
        setText('config-status','Configuration saved in this browser.');
    }else setText('config-status','Applied for this session only.');
    selectedConnection=nextId;pendingPluginConnection='';updateProfiles();
    applied={...config};const controls=harnessControls(config);$('harness-controls').value=Object.keys(controls).length?JSON.stringify(controls,null,2):'';
    $('model-name').textContent=config.model;updateEndpoint();updateControls();
    $('base-url').removeAttribute('aria-invalid');
    if($('global-error').dataset.connectionError){$('global-error').hidden=true;delete $('global-error').dataset.connectionError;}
}
function clearFileRecovery(){
    recoveryScan++;
    $('file-recovery-list').replaceChildren();
    const status=$('file-recovery-status');delete status.dataset.i18n;status.textContent='';
}
function populateRecoverySessions(){
    clearFileRecovery();const select=$('recovery-session');
    const records=[...(controller?.records.values()??[])].filter(record=>record.workspaceId===active()?.workspaceId&&!isTemporaryWorkspace(record.workspaceId));
    records.sort((a,b)=>b.updatedAt-a.updatedAt);
    select.replaceChildren(...records.map(record=>{const option=node('option',record.name);option.value=record.id;return option;}));
    if(activeId&&records.some(record=>record.id===activeId))select.value=activeId;
}
async function restoreRecoveredFile(workspaceId,path,bytes){
    if(recoveryBusy||tasks.runningId||updateLocked||pluginBusy||testController||localPluginController||active()?.workspaceId!==workspaceId)return;
    recoveryBusy=true;updateControls();
    try{
        const restored=await withWorkspaceLock(workspaceId,async()=>{
            const root=await opfsOpenWorkspace(workspaceId);
            return opfsWithTransaction(root,'exclusive',async lease=>{
                if(await opfsMetadata(lease,path))return false;
                await opfsWrite(lease,path,bytes);return true;
            });
        });
        setText('file-recovery-status',restored?'File restored.':'This path already exists. Download the recovered copy instead.');
        if(restored)await refresh();
    }catch(error){
        const status=$('file-recovery-status');delete status.dataset.i18n;status.textContent=redact(error.message??error);
    }finally{recoveryBusy=false;updateControls();}
}
async function findRecoverableFiles(){
    clearFileRecovery();
    const scan=recoveryScan,id=$('recovery-session').value,workspaceId=active()?.workspaceId;
    const session=id&&await store.readSession(id);
    if(scan!==recoveryScan||workspaceId!==active()?.workspaceId)return;
    const files=session?.workspaceId===workspaceId&&!isTemporaryWorkspace(workspaceId)?recoverableFiles(session.history):[];
    if(!files.length){setText('file-recovery-status','No recoverable files in this conversation.');return;}
    const button=(key,action)=>{const el=node('button',uiText(key));el.type='button';el.dataset.i18n=key;el.addEventListener('click',action);return el;};
    for(const {path,content,size} of files){
        const row=node('li'),label=node('code',`/workspace/${path}`);label.dir='ltr';
        const actions=node('div','','actions');
        actions.append(button('Download recovered copy',()=>downloadBlob(new Blob([content],{type:'application/octet-stream'}),path.split('/').at(-1))),
            button('Restore missing file',()=>restoreRecoveredFile(workspaceId,path,new TextEncoder().encode(content))));
        row.append(label,' · ',new Intl.NumberFormat(uiLanguage,{style:'unit',unit:'byte'}).format(size),actions);
        $('file-recovery-list').append(row);
    }
    updateControls();
}
function openSettings(){if(!$('settings-modal').open){populateRecoverySessions();$('settings-modal').showModal();}updateControls();}
function openPlugins(){
    const dialog=$('plugins-modal');
    if(dialog.open)return;
    $('plugin-panel').scrollTop=0;
    dialog.showModal();
    pluginUi.refresh();
}
function openConnectionSettings(){
    openSettings();document.querySelector('[data-settings-tab=connection]').click();
    $('base-url').setAttribute('aria-invalid','true');$('base-url').focus();
}
function showHistory(){
    const record=active();$('history-list').replaceChildren();
    const statuses={running:'In progress',approval:'Awaiting approval',interrupted:'Interrupted'};
    for(const item of [...controller.records.values()].filter(item=>item.workspaceId===record.workspaceId).sort((a,b)=>b.updatedAt-a.updatedAt)){
        const date=new Date(item.updatedAt).toLocaleString(uiLanguage,{dateStyle:'medium',timeStyle:'short'});
        const label=[item.name,date];
        if(Object.hasOwn(statuses,item.status))label.push(uiText(statuses[item.status]));
        const row=node('button',label.join(' · '));
        row.addEventListener('click',safe(async()=>{await selectSession(item.id);$('history-modal').close();}));$('history-list').append(row);
    }
    $('history-modal').showModal();
}
function bind(){
    window.addEventListener('offline',()=>tasks.network(false));
    window.addEventListener('online',()=>tasks.network(true));
    theme.subscribe(mode=>{$('theme-select').value=mode;});
    $('theme-select').addEventListener('change',()=>{const saved=theme.setMode($('theme-select').value);setText('config-status',saved?'Theme saved locally; connection changes still require Save.':'Theme applied for this page; browser storage is unavailable.');});
    composerUi=mountComposer({input:$('input'),list:$('composer-attachments'),getRecord:active,isDisabled:()=>tasks.composerBlocked(activeId)||!!testController||!!localPluginController||pluginBusy||updateLocked||!ready,onError:report,onChange:(record,value)=>{record.draft=value;controller.later(record);commandMenu?.hide();updateComposerAction();}});
    privateMemory=mountPrivateMemory({owner:()=>ready?active():null,connection:()=>({id:selectedConnection,config:agentConfiguration()}),onError:report});
    handoffs=mountHandoffs({owner:()=>ready?active():null,targets:()=>store.listSessionTargets(),
        workspaceName:id=>workspaces.get(id)?.name??id,redact,prepare:text=>{
            const input=$('input'),record=active();
            if(tasks.runningId||input.disabled)return 'Finish or stop the current task first.';
            if(input.value||record.composerBlocks?.length)return 'Keep or clear your draft before loading this task.';
            input.value=stageText(record,text);input.dispatchEvent(new Event('input',{bubbles:true}));
        }});
    $('history-handoffs').addEventListener('click',()=>{$('history-modal').close();handoffs.open();});
    pluginUi=mountPluginSettings({manager:ensurePluginManager,promptStore:async()=>(await application.plugins()).store,defaultPrompt:async()=>(await import('./pkg/i.js')).BrowserAgent.default_system_prompt(),currentWorkspace:()=>active()?.workspaceId,isBusy:()=>!!tasks.runningId||!!testController||!!localPluginController||updateLocked||!ready,onError:report,onBusy:value=>{pluginBusy=value;updateControls();}});
    preview=mountPreview({owner:active,isBusy:()=>!!tasks.runningId||!!testController||!!localPluginController||pluginBusy||recoveryBusy||updateLocked,onError:report,onChange:patch=>{const record=active();if(!record)return;Object.assign(fileView(),patch);saveFileView(record.workspaceId);renderFiles();if(patch.open&&matchMedia('(max-width:700px)').matches)showFiles(false);},onBack:()=>showFiles(true),onDependenciesSaved:()=>refresh()});
    mountScratchControls({
        create:safe(async()=>{if(tasks.runningId||updateLocked)return;const name=prompt(uiText('Temporary workspace name (all files are lost on reload; download first):'));if(!name)return;const id=`temp-${crypto.randomUUID()}`;await opfsOpenWorkspace(id);workspaces.set(id,{id,name:displayName(name),storageKind:'temporary'});renderWorkspaces();await newSession(id);}),
        clear:safe(async()=>{if(!confirm(uiText('Clear /tmp in this workspace? Normal workspace files and conversations are retained.')))return;const record=active();await tasks.run(record,async(_agent,signal)=>{await opfsClearTmp(record.workspaceId,signal);append(record,uiText('Cleared /tmp. Workspace files retained.'));});}),
        download:safe(()=>{const record=active();return tasks.run(record,async(agent,signal)=>{const zip=await agent.export_zip('{"paths":["/tmp"],"filename":"tmp.zip"}',signal);signal.throwIfAborted();publish(record.id,zip).link.click();},{readOnly:true});}),
    });
    const attach=node('button','Attach selected connection to this conversation…');attach.id='attach-connection';attach.dataset.i18n='Attach selected connection to this conversation…';
    $('settings').append(attach);
    attach.addEventListener('click',safe(async()=>{
        const record=active();if(!record||tasks.runningId)return;
        validateConfig(applied);
        if(!confirm(uiText('Attach the selected connection? Future requests will send this conversation history to its API account and tenant. No request is sent now.')))return;
        record.connectionId=selectedConnection;record.connectionIdentity='';await controller.save(record);
        setText('config-status','Connection attached. No request was sent.');
    }));
    const improve=safe(()=>openEditor($('input'),active(),active,applied,uiLanguage,selectedConnection));
    $('btn-improve').addEventListener('click',improve);
    $('input').addEventListener('keydown',event=>{if(!event.isComposing&&event.ctrlKey&&event.key==='p'){event.preventDefault();improve();}});
    $('input-line').addEventListener('submit',event=>{event.preventDefault();if(!event.isComposing)safe(()=>submit($('input').value))();});
    $('input').addEventListener('keydown',event=>{if(event.key==='Tab'&&event.shiftKey&&!event.isComposing&&!event.repeat&&$('command-menu')?.hidden){event.preventDefault();if($('execution-mode').disabled)return;safe(async()=>{const mode=active().mode==='auto'?'ask':'auto';if(mode==='auto'&&!confirm(uiText('Automatically approve file changes in this conversation? Shell remains disabled. Pending approvals still require your decision.')))return;await changeMode(mode);})();}});
    $('input').addEventListener('input',()=>{const record=active();if(record){record.draft=$('input').value;controller.later(record);}updateComposerAction();});
    $('output').addEventListener('scroll',scrollHistory,{passive:true});
    $('btn-new-session').addEventListener('click',safe(()=>newSession()));
    $('btn-clear').addEventListener('click',safe(async()=>{if(tasks.runningId===activeId)return;const record=active();record.transcript=[];await controller.save(record);renderTerminal();}));
    $('btn-reset').addEventListener('click',safe(async()=>{if(tasks.runningId)return;if(!confirm(uiText('Reset this conversation context and clear archived tool output? Workspace files are retained.')))return;const record=active(),agent=await controller.agent(record);agent.new_session();record.history=JSON.parse(agent.export_history());record.connectionIdentity='';record.journal=null;record.contextFolds=null;await controller.save(record,{clearOutputs:true});append(record,uiText('Conversation context reset. Workspace files retained.'));}));
    $('btn-cancel').addEventListener('click',()=>{if(tasks.runningId===activeId){fileRefresh.cancel();tasks.cancel(activeId,{pause:true});}});
    $('queue-pause').addEventListener('click',safe(()=>tasks.pause(active())));
    $('queue-resume').addEventListener('click',safe(()=>tasks.resume(active())));
    $('jump-running').addEventListener('click',safe(()=>selectSession(tasks.runningId)));
    $('question-custom').addEventListener('input',event=>{
        event.target.setCustomValidity('');
        if(shownQuestion)questionDrafts.set(shownQuestion,event.target.value);
    });
    $('question-panel').addEventListener('keydown',event=>{
        if(event.isComposing||event.keyCode===229||event.altKey||event.metaKey||event.ctrlKey||!shownQuestion)return;
        if(event.key==='Escape'){
            event.preventDefault();event.stopPropagation();tasks.cancel(activeId,{pause:true});return;
        }
        const options=Array.from($('question-options').children);
        if(!options.length||event.target===$('question-stop'))return;
        const index=options.indexOf(event.target);
        const key=event.key.toUpperCase();
        let next;
        if(key==='ARROWUP')next=index<=0?options.length-1:index-1;
        else if(key==='ARROWDOWN')next=(index+1)%options.length;
        else if(index>=0&&/^[A-F1-6]$/.test(key))next=Number(key)?Number(key)-1:key.charCodeAt(0)-65;
        if(options[next]){event.preventDefault();options[next].focus();}
    });
    $('question-answer').addEventListener('submit',event=>{event.preventDefault();replyToQuestion();});
    $('question-stop').addEventListener('click',()=>tasks.cancel(activeId,{pause:true}));
    $('async-stop').addEventListener('click',()=>tasks.cancel(activeId,{pause:true}));
    $('session-export-save').addEventListener('click',()=>downloadBlob(new Blob([$('session-export-text').textContent],{type:'text/markdown;charset=utf-8'}),'session.md'));
    $('session-export').addEventListener('close',()=>{$('session-export-text').textContent='';});
    $('btn-download').addEventListener('click',safe(()=>{const record=active();return tasks.run(record,async(agent,signal)=>{const zip=await agent.export_zip('{}',signal);signal.throwIfAborted();publish(record.id,zip).link.click();},{readOnly:true});}));
    $('export-unsent').addEventListener('click',safe(async()=>{
        const record=active();if(!record)return;
        downloadBlob(await draftBackup(record,redact),'i-unsent-messages.json');
    }));
    $('btn-upload').addEventListener('click',()=>$('file-input').click());
    $('file-input').addEventListener('change',safe(async()=>{const files=[...$('file-input').files];$('file-input').value='';await upload(files);}));
    $('btn-files').addEventListener('click',safe(()=>showFiles($('file-panel').hidden)));
    $('close-files').addEventListener('click',safe(()=>showFiles(false)));
    $('execution-mode').addEventListener('change',safe(async()=>{const mode=$('execution-mode').value;if(mode==='auto'&&!confirm(uiText('Automatically approve file changes in this conversation? Shell remains disabled. Pending approvals still require your decision.'))){updateControls();return;}await changeMode(mode);}));
    $('output').addEventListener('dragover',event=>event.preventDefault());$('output').addEventListener('drop',event=>{event.preventDefault();if(!tasks.runningId)safe(()=>upload([...event.dataTransfer.files]))();});
    $('workspace-select').addEventListener('change',safe(async()=>{const value=$('workspace-select').value;if(value==='__new__'){const name=prompt(uiText('New workspace name:'));if(!name)return;$('workspace-select').value='';const record={id:crypto.randomUUID(),name:displayName(name),createdAt:Date.now(),storageKind:'persistent'};await opfsOpenWorkspace(record.id);await store.createWorkspace(record);workspaces.set(record.id,record);renderWorkspaces();await newSession(record.id);return;}if(value==='__scratch__'){$('workspace-select').value='';if(tasks.runningId||updateLocked)return;const name=prompt(uiText('Temporary workspace name (all files are lost on reload; download first):'));if(!name)return;const id=`temp-${crypto.randomUUID()}`;await opfsOpenWorkspace(id);workspaces.set(id,{id,name:displayName(name),storageKind:'temporary'});renderWorkspaces();await newSession(id);return;}const found=ui.openedSessionIds.map(id=>controller.records.get(id)).find(record=>record?.workspaceId===value)??[...controller.records.values()].find(record=>record.workspaceId===value);if(found)await selectSession(found.id);else await newSession(value);}));
    $('btn-history').addEventListener('click',showHistory);$('close-history').addEventListener('click',()=>$('history-modal').close());
    $('settings-btn').addEventListener('click',openSettings);$('plugins-btn').addEventListener('click',openPlugins);
    $('recovery-session').addEventListener('change',clearFileRecovery);
    $('find-recoverable-files').addEventListener('click',safe(findRecoverableFiles));
    $('recover-workspace-files').addEventListener('click',()=>{
        openSettings();document.querySelector('[data-settings-tab=recovery]').click();$('file-recovery').open=true;
    });
    for(const name of ['settings','plugins']){
        const dialog=$(`${name}-modal`);
        $(`close-${name}`).addEventListener('click',()=>dialog.close());
        dialog.addEventListener('close',()=>{if(name==='settings')clearFileRecovery();const focused=document.activeElement;if(!dialog.open&&(focused===document.body||dialog.contains(focused)))$(`${name}-btn`).focus();});
    }
    for(const button of document.querySelectorAll('[data-settings-tab]'))button.addEventListener('click',()=>{for(const panel of document.querySelectorAll('[data-settings-panel]'))panel.hidden=panel.dataset.settingsPanel!==button.dataset.settingsTab;for(const item of document.querySelectorAll('[data-settings-tab]'))item.setAttribute('aria-selected',String(item===button));});
    $('transport').addEventListener('change',changeTransport);
    for(const action of ['check','login','logout'])$('local-plugin-'+action).addEventListener('click',safe(()=>localPluginAction(action)));
    $('local-plugin-cancel').addEventListener('click',safe(async()=>{
        const current=localPluginController;if(!current)return;
        try{await localHelperRequest(currentConfiguration(),'cancel',{body:{},signal:AbortSignal.timeout(2000)});}catch{}finally{current.abort();}
    }));
    $('local-plugin-account').addEventListener('change',safe(async()=>{
        const select=$('local-plugin-account');if(select.value==='__new__'||select.selectedOptions[0]?.dataset.signedIn!=='true')return;
        if(!confirm(uiText('Changing this account or tenant may send existing conversation history to a different recipient. Apply this credential change?'))){select.value=localPluginActive;return;}
        await localPluginAction('select');
    }));
    $('local-plugin-model').addEventListener('change',()=>{$('model').value=$('local-plugin-model').value;setText('config-status','Unsaved changes');});
    window.addEventListener('hashchange',()=>{try{
        const pair=consumePairingFragment(location,history);if(!pair)return;
        if(ready)openPluginPairing(pair);else pairing=pair;
    }catch(error){if(ready)report(error);else pairingError=error;}});
    $('toggle-key').addEventListener('click',()=>{$('api-key').type=$('api-key').type==='password'?'text':'password';setText('toggle-key',$('api-key').type==='password'?'Show':'Hide');});
    $('settings-modal').addEventListener('input',()=>{setText('config-status','Unsaved changes');});
    $('base-url').addEventListener('input',updateEndpoint);$('model').addEventListener('input',updateEndpoint);$('protocol').addEventListener('change',updateEndpoint);
    $('use-model-max').addEventListener('click',()=>{const maximum=modelMaximum(currentConfiguration());if(maximum){$('max-tokens').value=maximum;$('use-max-tokens').checked=true;setText('config-status','Unsaved changes');}});
    $('lang-select').addEventListener('change',safe(async()=>{
        const select=$('lang-select'),language=select.value;
        select.disabled=true;
        try{await loadLanguage(language);}
        catch{select.value=uiLanguage;setText('config-status','This language is unavailable.');return;}
        finally{select.disabled=false;}
        setUiLanguage(language);renderWorkspaces();if(active())renderTabs();updateControls();updateEndpoint();
        localStorage.setItem('i_lang',uiLanguage);await refresh();setText('config-status','Language updated; connection changes still require Save.');
    }));
    $('save-config').addEventListener('click',safe(saveConfig));
    $('remember-config').addEventListener('change',safe(()=>{if(pendingPluginConnection){setText('config-status','New plugin connection (unsaved).');return;}if($('remember-config').checked)saveConfig();else{clearConfiguration(localStorage);selectedConnection='';updateProfiles();setText('config-status','Saved credentials removed; current values are memory-only.');}}));
    $('save-as-profile').addEventListener('click',safe(()=>{const name=prompt(uiText('Connection name:'));if(!name)return;const config=currentConfiguration();validateConfig(config);pendingPluginConnection||=crypto.randomUUID();let names={};try{names=JSON.parse(localStorage.getItem('i_harness_connection_names')??'{}');}catch{}names[pendingPluginConnection]=displayName(name);localStorage.setItem('i_harness_connection_names',JSON.stringify(names));$('remember-config').checked=true;saveConfig();updateProfiles();}));
    $('profile-select').addEventListener('change',safe(()=>{const found=loadConnections(localStorage).records.find(item=>item.id===$('profile-select').value);selectedConnection=found?.id??'';if(found){restoreConfiguration(found.settings);applied={...found.settings};$('remember-config').checked=true;$('model-name').textContent=applied.model;setText('config-status','Saved connection selected. Existing conversations keep their context.');updateControls();}}));
    $('delete-profile').addEventListener('click',safe(()=>{if(pendingPluginConnection||!selectedConnection||!confirm(uiText('Delete this saved connection? Files and conversation history are retained.')))return;const removed=selectedConnection;deleteProfile(localStorage,removed);selectedConnection='';if(applied.transport==='plugin'){for(const record of controller.records.values())if(record.connectionId===removed)controller.agents.get(record.id)?.forget_credentials();applied={...DEFAULT_CONFIGURATION};restoreConfiguration(applied);$('remember-config').checked=false;updateControls();}updateProfiles();setText('config-status','Connection deleted; current values remain in memory.');}));
    $('clear-config').addEventListener('click',safe(()=>{if(tasks.runningId||!confirm(uiText('Clear ALL saved model and relay credentials? Files and conversations will remain.')))return;clearConfiguration(localStorage);for(const agent of controller.agents.values())agent.forget_credentials();applied={...DEFAULT_CONFIGURATION};restoreConfiguration(applied);selectedConnection='';$('remember-config').checked=false;updateProfiles();$('model-name').textContent=uiText('No model');setText('config-status','Saved and active credentials cleared; files and conversations retained.');}));
    $('btn-clear-history').addEventListener('click',safe(async()=>{
        if(tasks.runningId||!confirm(uiText('Delete ALL saved conversations on this device? Workspace files and credentials are retained.')))return;
        const records=[...controller.records.values()];
        const ids=new Set([...controller.records.keys(),...controller.agents.keys(),...controller.agentStarts.keys()]);
        const reports=await Promise.all([...ids].map(id=>controller.close(id)));
        if(reports.some(report=>!report.closed||report.errors.length))throw appError('Conversation cleanup failed; saved conversations were retained.');
        try{await store.deleteSessions(records.filter(record=>!isTemporaryWorkspace(record.workspaceId)));}
        catch(error){$('settings-modal').close();throw error;}
        for(const record of records)controller.records.delete(record.id);
        ui.openedSessionIds=ui.openedSessionIds.filter(id=>!ids.has(id));
        if(!activeId||ids.has(activeId)){activeId=null;await newSession(ui.activeWorkspaceId??'default');}
    }));
    $('test-connection').addEventListener('click',safe(async()=>{
        if(tasks.runningId||testController||localPluginController)return;const config=currentConfiguration();validateConfig(config);testController=new AbortController();$('cancel-test').hidden=false;updateControls();setText('test-result','Testing…');
        const responses=config.protocol==='responses';
        const body=responses?{model:config.model,input:[{role:'user',content:'Hi'}],stream:false,store:false,max_output_tokens:16}:{model:config.model,messages:[{role:'user',content:'Hi'}],stream:false,[config.protocol==='anthropic'||config.use_max_tokens?'max_tokens':'max_completion_tokens']:5};
        if(config.protocol==='anthropic'){body.system=[];body.messages[0].content=[{type:'text',text:'Hi'}];}
        if(config.transport==='plugin'){body.stream=true;if(responses)body.max_output_tokens=64;}
        try{const result=JSON.parse(await requestCompletion({endpoint:config.base_url,protocol:config.protocol,body,apiKey:config.api_key,transport:config.transport,relayToken:config.relay_token,customHeaders:config.custom_headers,controller:testController}));if(responses?result.object!=='response'||!['completed','incomplete'].includes(result.status)||!Array.isArray(result.output):config.protocol==='anthropic'?result.type!=='message'||result.role!=='assistant'||!Array.isArray(result.content):!result.choices?.[0]?.message)throw new Error(uiText('Unexpected response; model connection not verified.'));setText('test-result','Connection verified.');}
        catch(error){
            const result=$('test-result'),detail=redact(error.message??error);delete result.dataset.i18n;
            result.replaceChildren(renderModelBalanceError(detail)??detail);
        }finally{testController=null;$('cancel-test').hidden=true;updateControls();}
    }));
    $('cancel-test').addEventListener('click',()=>testController?.abort());
    window.addEventListener('pagehide',event=>{tasks.cancel(tasks.runningId);controller?.cancelAll();testController?.abort();localPluginController?.abort();for(const map of downloads.values())for(const artifact of map.values())artifact.dispose();if(!event.persisted)application?.requestShutdown();});
}
function renderWorkspaces(){
    const options=[...workspaces.values()].map(record=>{const option=node('option',isTemporaryWorkspace(record.id)?uiText('{name} (temporary)',{name:record.name}):record.name);option.value=record.id;return option;});
    const divider=node('option','────────────────');divider.disabled=true;options.push(divider);
    const newOption=node('option',uiText('New workspace…'));newOption.value='__new__';options.push(newOption);
    const scratchOption=node('option',uiText('Temporary workspace…'));scratchOption.value='__scratch__';options.push(scratchOption);
    $('workspace-select').replaceChildren(...options);
    if(active()?.workspaceId)$('workspace-select').value=active().workspaceId;
}
async function main(){
    for(const link of document.querySelectorAll('[data-cors-download]')){
        const path=corsDownloads[link.dataset.corsDownload];
        if(path)link.href=new URL(path,import.meta.url);
    }
    populateLanguageSelect($('lang-select'));bind();
    const languages=[...$('lang-select').options].map(option=>option.value);
    let savedLanguage;try{savedLanguage=localStorage.getItem('i_lang');}catch{}
    const requestedLanguage=new URLSearchParams(location.search).get('lang');
    const preference=[savedLanguage,requestedLanguage].find(code=>languages.includes(code));
    const browserLanguage=detectLanguage(navigator.languages?.length?navigator.languages:[navigator.language],languages);
    try{
        const connections=loadConnections(localStorage);
        const selected=connections.records.find(record=>record.id===connections.current);
        const language=preference??selected?.settings.language??browserLanguage;
        const runtime=import('./pkg/i.js').then(async({default:init,BrowserAgent})=>{await init();return BrowserAgent;});
        runtime.catch(()=>{}); // Startup reports this error when it reaches the runtime.
        await loadLanguage(language).then(()=>setUiLanguage(language),()=>setUiLanguage('en'));
        restoreConfiguration(DEFAULT_CONFIGURATION);
        await opfsOpenWorkspace('default');store=await openStateStore();const saved=await store.load({lazy:true});workspaces=new Map(saved.workspaces.map(record=>[record.id,record]));
        if(!workspaces.has('default')){const record={id:'default',name:'Default',createdAt:Date.now(),storageKind:'persistent'};await store.createWorkspace(record);workspaces.set('default',record);}
        if(!saved.ui?.legacyMigration){
            try{const migration=legacyWorkspace(localStorage);if(migration){
                const record={...workspaces.get('default'),name:migration.name};await store.commitWorkspace(record);workspaces.set('default',record);
                saved.ui={...(saved.ui??{}),key:'main',legacyMigration:migration};await store.commitUi(saved.ui);
                report(new Error(uiText('Legacy workspace labels shared one directory. Files and labels were kept; create separate workspaces to isolate files.')));
            }}catch{report(new Error(uiText('Could not migrate legacy workspace labels. Existing data and files were kept.')));}
        }
        for(const id of await listWorkspaceDirectories())if(!workspaces.has(id)){
            const shortId=id.slice(0,8);
            if(confirm(uiText('Found an unlisted workspace ({id}). Restore it without changing its files?',{id:shortId}))){
                const record={id,name:uiText('Recovered {id}',{id:shortId}),createdAt:Date.now(),storageKind:'persistent'};
                await store.createWorkspace(record);workspaces.set(id,record);
            }
        }
        const response=await fetch(new URL('./commands.json',import.meta.url),{credentials:'omit'});if(!response.ok)throw appError('Cannot load command catalog.');commandCatalog=await response.json();
        commandMenu=mountCommands($('input'),commandCatalog,()=>({files:listedFiles,sessions:[...controller.records.values()].filter(item=>item.workspaceId===active()?.workspaceId)}));
        const BrowserAgent=await runtime;
        application=createBrowserApplication({Agent:BrowserAgent,store,openPluginStore,inspectPackage:inspectPluginPackage,hooks:{event:onEvent,approve:(id,description,options)=>tasks.approve(id,description,options),question:(id,spec)=>tasks.ask(id,spec),download:publish,error:report,committed:record=>{if(updateTitle(record,'compact',redact(compactTitleFromHistory(record.history))))renderTabs();},saving:(id,state)=>{saveStates.set(id,state);if(id===activeId){setText('save-status',state);updateUnsentControl();}}}});
        controller=application.controller;
        controller.observeCommits(record=>{
            if(!ready)return;
            if(record.id===activeId){
                $('input').value=record.draft;composerUi?.refresh();renderTerminal();updateControls();
            }
            renderTabs();renderWorkspaces();
        },id=>ready&&tasks.runningId!==id&&(id!==activeId||!$('input').value));
        for(const warning of connections.warnings)report(appError(warning));
        if(selected){selectedConnection=selected.id;applied={...selected.settings};restoreConfiguration(applied);$('remember-config').checked=true;$('model-name').textContent=applied.model;}
        await controller.restore(saved.sessions.filter(record=>workspaces.has(record.workspaceId)),(text,record)=>{
            const bound=connections.records.find(connection=>connection.id===record.connectionId)?.settings;
            return [bound?.api_key,bound?.relay_token].filter(Boolean).reduce((text,key)=>text.split(key).join('[redacted]'),redact(text));
        },saved.deferred.filter(record=>workspaces.has(record.workspaceId)));
        updateProfiles();if(saved.ui)ui={...ui,...saved.ui,panels:{...ui.panels,...saved.ui.panels}};
        ui.openedSessionIds=(ui.openedSessionIds??[]).filter(id=>controller.records.has(id));renderWorkspaces();
        const chosen=controller.records.get(ui.activeSessionId)??[...controller.records.values()].find(record=>!controller.deferred.has(record));
        if(chosen){await selectSession(chosen.id);}else{await newSession('default');append(active(),uiText('Welcome to the browser workspace. Files and conversations are saved locally. Shell is disabled. Type /help for commands.'));}
        await controller.flush();ready=true;
        if(saved.invalidImages)report(appError('Saved sessions with missing or invalid images: {count}. Kept in storage, not opened.',{count:new Intl.NumberFormat(uiLanguage).format(saved.invalidImages)}));
        if(saved.invalidPages)report(appError('Sessions with missing or damaged history: {count}. Kept in storage, not opened.',{count:new Intl.NumberFormat(uiLanguage).format(saved.invalidPages)}));
        $('file-panel').hidden=!ui.panels.files;$('btn-files').setAttribute('aria-expanded',String(!!ui.panels.files));updateControls();
        const params=new URLSearchParams(location.search);
        if(pairing){openPluginPairing(pairing);pairing=null;}
        else if(params.get('view')==='plugins'||params.get('settings')==='plugins')openPlugins();
        if(pairingError){report(pairingError);pairingError=null;}
        registerPwa({language:()=>uiLanguage,isBusy:()=>!!tasks.runningId||!!testController||!!localPluginController||pluginBusy||recoveryBusy||preview?.downloading(),onLock:value=>{updateLocked=value;updateControls();},onStatus:key=>setText('pwa-status',key),beforeUpdate:async()=>{await controller.flush();await uiQueue;await viewQueue;}}).catch(error=>{setText('pwa-status','PWA registration unavailable; local workspace remains usable.');report(error);});
    }catch(error){
        ready=false;updateControls();report(error);setText('status','Unavailable');
        $('output').append(node('div',uiText('Workspace did not start: {reason}. Build with scripts/build_web.sh and serve over localhost or HTTPS.',{reason:redact(error.message??error)}),'line error'));
    }
}
main();
