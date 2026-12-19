// Presentation only. Each client owns permissions, draft persistence and transport.
export function node(tag,text='',className='') {
    const el=document.createElement(tag);el.textContent=text;el.className=className;return el;
}

export function resolveTheme(mode,dark){
    return mode==='auto'?(dark?'dark':'light'):mode;
}

export function bindComposer(input,button){
    let composing=false,width,resizePending=false;
    function resize(){
        const scroll=input.scrollTop;
        input.style.height='auto';
        input.style.height=(input.scrollHeight+input.offsetHeight-input.clientHeight)+'px';
        if(scroll)input.scrollTop=scroll;
    }
    input.addEventListener('compositionstart',()=>{composing=true;});
    input.addEventListener('compositionend',()=>{composing=false;});
    input.addEventListener('keydown',event=>{
        if(event.defaultPrevented||event.key!=='Enter'||event.shiftKey||composing||event.isComposing||event.keyCode===229)return;
        event.preventDefault();
        if(!event.repeat&&!input.disabled&&!button.disabled)input.form.requestSubmit();
    });
    input.addEventListener('input',resize);
    input.form.addEventListener('submit',()=>requestAnimationFrame(resize));
    new ResizeObserver(()=>{
        const nextWidth=input.offsetWidth;
        if(width===nextWidth)return;
        width=nextWidth;
        if(resizePending)return;
        // Do not change the observed element's size during observer delivery.
        resizePending=true;
        requestAnimationFrame(()=>{
            resizePending=false;
            resize();
        });
    }).observe(input);
    return resize;
}

export function pastedImages({clipboardData:data}){
    const files=[...(data?.files??[])].filter(file=>file.type.startsWith('image/'));
    return files.length?files:[...(data?.items??[])].filter(item=>item.type.startsWith('image/')).map(item=>item.getAsFile()).filter(Boolean);
}
// Keep the stream in the originating tab. Only a user-selected still or
// chronological contact sheet enters the existing image attachment pipeline.
export function mountCamera(input, owner, stage, permissionButton) {
    const trigger=document.createElement('button');
    trigger.type='button';
    trigger.id='live-camera';
    trigger.textContent='📹';
    const label=(en,zh)=>document.documentElement.lang.startsWith('zh')?zh:en;
    trigger.title=label('Live camera','实时摄像头');
    trigger.setAttribute('aria-label',trigger.title);
    input.before(trigger);
    let close;
    const sync=()=>{
        trigger.hidden=!!permissionButton?.hidden;
        trigger.disabled=input.disabled;
        if(trigger.hidden||trigger.disabled)close?.();
    };
    const observer=new MutationObserver(sync);
    observer.observe(input,{attributes:true,attributeFilter:['disabled']});
    if(permissionButton)observer.observe(permissionButton,{attributes:true,attributeFilter:['hidden']});
    sync();
    trigger.onclick=async()=>{
        const origin=owner();
        if(!origin||close||document.hidden||trigger.hidden||trigger.disabled)return;
        const dialog=document.createElement('dialog');
        dialog.style.cssText='max-width:min(90vw,560px);border:1px solid #8886;border-radius:16px;background:Canvas;color:CanvasText';
        const video=document.createElement('video');
        video.playsInline=true;
        video.muted=true;
        video.style.cssText='display:block;width:min(78vw,500px);max-height:55dvh;background:#111;border-radius:10px;margin:auto';
        const hint=document.createElement('p');
        hint.role='status';
        hint.textContent=label('Waiting for camera permission…','正在等待摄像头授权…');
        dialog.append(video,hint);
        let stream,timer,done=false;
        const frames=[];
        const stop=()=>{
            clearInterval(timer);
            stream?.getTracks().forEach(track=>track.stop());
            video.srcObject=null;
            frames.length=0;
        };
        function finish(){
            if(done)return;
            done=true;
            close=null;
            document.removeEventListener('visibilitychange',hide);
            window.removeEventListener('pagehide',finish);
            stop();
            dialog.close();
            dialog.remove();
        }
        function hide(){if(document.hidden)finish();}
        function button(text,action){
            const b=document.createElement('button');
            b.type='button';
            b.textContent=text;
            b.style.margin='4px';
            b.onclick=action;
            dialog.append(b);
            return b;
        }
        function frame(limit){
            const canvas=document.createElement('canvas');
            const ratio=Math.min(1,limit/Math.max(video.videoWidth,video.videoHeight));
            canvas.width=Math.max(1,Math.round(video.videoWidth*ratio));
            canvas.height=Math.max(1,Math.round(video.videoHeight*ratio));
            canvas.getContext('2d').drawImage(video,0,0,canvas.width,canvas.height);
            return canvas;
        }
        function capture(multiple){
            if(done||!stream?.active||video.readyState<2||owner()!==origin)return finish();
            const canvas=frame(960);
            if(multiple){
                if(frames.length!==4)return;
                const {width,height}=frames[0];
                canvas.width=2*width;
                canvas.height=2*height;
                frames.forEach((f,i)=>canvas.getContext('2d').drawImage(f,i%2*width,Math.floor(i/2)*height));
            }
            stop();
            single.disabled=sheet.disabled=true;
            canvas.toBlob(blob=>{
                if(done)return;
                finish();
                if(blob&&owner()===origin)stage(blob,origin);
            },'image/png');
        }
        const single=button(label('Snapshot','拍一张'),()=>capture(false));
        const sheet=button(label('Last 4 frames','最近四帧'),()=>capture(true));
        single.disabled=sheet.disabled=true;
        button(label('Stop','关闭'),finish);
        close=finish;
        dialog.oncancel=finish;
        document.addEventListener('visibilitychange',hide);
        window.addEventListener('pagehide',finish);
        document.body.append(dialog);
        dialog.showModal();
        try{
            stream=await navigator.mediaDevices.getUserMedia({audio:false,video:{facingMode:{ideal:'environment'},width:{ideal:1280}}});
            if(done||owner()!==origin){stop();finish();return;}
            stream.getVideoTracks()[0].onended=finish;
            video.srcObject=stream;
            await video.play();
            if(done)return;
            hint.textContent=label('Local only · No audio · 1 frame/s, left to right · Send manually','仅本机预览 · 无声音 · 每秒一帧，从左到右 · 手动发送');
            single.disabled=false;
            const sample=()=>{
                if(owner()!==origin||!stream.active)return finish();
                if(video.readyState<2)return;
                const next=frame(480);
                if(frames[0]&&(frames[0].width!==next.width||frames[0].height!==next.height))frames.length=0;
                frames.push(next);
                if(frames.length>4)frames.shift();
                sheet.disabled=frames.length<4;
            };
            timer=setInterval(sample,1000);
            sample();
        }catch{
            stop();
            hint.textContent=label('Camera unavailable. Check HTTPS and camera permission.','无法使用摄像头，请检查 HTTPS 和相机权限。');
        }
    };
}

export function imageScale(width,height,original=false){
    return original||Math.max(width,height)<=1024?1:.75;
}
export function drawThumbnail(canvas,source){
    const scale=Math.min(1,96/Math.max(source.width,source.height));
    canvas.width=Math.max(1,Math.round(source.width*scale));
    canvas.height=Math.max(1,Math.round(source.height*scale));
    canvas.getContext('2d').drawImage(source,0,0,canvas.width,canvas.height);
}

export function optionButtons(options,choose,disabled=false){
    return options.map((label,index)=>{
        const key=String.fromCharCode(65+index);
        const button=node('button',key+'. '+label);
        button.type='button';
        button.disabled=disabled;
        button.onclick=()=>choose(index,key);
        return button;
    });
}
export function toolArguments(box,name,raw,tr=key=>key){
    let args=raw;
    if(typeof raw==='string')try{args=JSON.parse(raw);}catch{}
    if(name==='shell' && typeof args?.command==='string'){
        const {command,description,...rest}=args;
        if(typeof description==='string' && description.trim())box.append(node('p',description.trim()));
        const heading=node('h5','Shell');
        const copy=node('button',tr('Copy'),'copy-btn');
        copy.type='button';
        copy.onclick=async()=>{
            try {await navigator.clipboard.writeText(command);copy.textContent=tr('Copied');}
            catch {copy.textContent=tr('Failed');}
        };
        heading.append(' ',copy);
        box.append(heading,node('pre',command));
        if(!Object.keys(rest).length)return;
        args=rest;
    }
    box.append(node('h5',tr('Arguments')),node('pre',typeof args==='string'?args:JSON.stringify(args,null,2)));
}
export function toolResult(box,output,display={},tr=key=>key){
    const meta=[];
    if(Number.isFinite(display.elapsed_ms))meta.push(display.elapsed_ms+' ms');
    if(Number.isInteger(display.exit_code))meta.push('Exit '+display.exit_code);
    const state=toolState({display,text:output,interrupted:display.interrupted});
    if(state!=='Done')meta.push(tr(state));
    box.append(node('h5',[tr('Result'),...meta].join(' · ')),node('pre',output));
}
export function toolState({name,pending,interrupted,failed,display,text,outcome=display?.outcome}){
    if(interrupted)return 'Interrupted';
    if(!pending){
        if(['Done','Failed','Interrupted','NoMatch'].includes(outcome))return outcome;
        const output=String(display?.output??text??'');
        if(output==='ERROR: cancelled'||output.startsWith('INTERRUPTED:')||output.startsWith('SKIPPED: New user instructions arrived before this tool started.'))return 'Interrupted';
        return failed||display?.failed||output.startsWith('ERROR:')||String(text??'').startsWith('ERROR:')||
            (Number.isInteger(display?.exit_code)&&display.exit_code!==0)?'Failed':'Done';
    }
    if(['read','list','glob','search','view_image','read_tool_output'].includes(name))return 'Reading';
    if(name==='write'||name==='edit')return 'Editing';
    return 'Running';
}

export function revealTool(name,args,pending,failed){
    if(failed)return true;
    if(pending&&name==='edit')return true;
    if(!pending||name!=='shell')return false;
    if(typeof args==='string'){
        try{args=JSON.parse(args);}catch{return false;}
    }
    return typeof args?.command==='string'&&!String(args.description??'').trim();
}

export function toolGroup(){
    const group=node('details','','line tool tool-group');
    const summary=node('summary'),contents=node('div','','tool-entries');
    group.append(summary,contents);
    return {group,summary,contents};
}

export function toolLabel(name,subject,args){
    if(typeof args==='string'){
        try{args=JSON.parse(args);}catch{args=null;}
    }
    const clean=value=>typeof value==='string'?value.replace(/\s+/gu,' ').trim().replace(/\p{Cc}/gu,''):'';
    const target=[name==='shell'?args?.description:null,subject,args?.command,args?.path,args?.files?.[0]?.path,args?.query].map(clean).find(Boolean);
    if(!target)return clean(name)||'tool';
    let bytes=0,preview='';
    for(const ch of target){
        const n=ch.codePointAt(0);
        bytes+=n<128?1:n<2048?2:n<65536?3:4;
        if(bytes>110){preview+='...';break;}
        preview+=ch;
    }
    return (clean(name)||'tool')+' · '+preview;
}

export function toolGroupTitle(count,label,tr=key=>key){
    const key=count===1?'{count} tool call':'{count} tool calls';
    return tr(key).replace('{count}',String(count))+' · '+label;
}

export function toolEntry(title){
    const details=node('details','','tool-entry');
    details.append(node('summary',title));
    return details;
}
export function editPreview(raw){
    let args=raw;
    if(typeof args==='string')try{args=JSON.parse(args);}catch{return null;}
    if(!Array.isArray(args?.edits))return null;
    const rows=[];
    for(const edit of args.edits.slice(0,64)){
        for(const [key,kind] of [['old','remove'],['new','add']]){
            if(typeof edit?.[key]!=='string'||!edit[key])continue;
            for(const text of edit[key].replace(/\r?\n$/u,'').split(/\r?\n/u,65)){
                if(rows.length===64)return {path:'[preview]',rows,truncated:true};
                rows.push({kind,text});
            }
        }
    }
    return rows.length?{path:'[preview]',rows}:null;
}
const diffPages=new WeakMap();
export function renderDiff(diff,tr=value=>value){
    const panel=node('div','','tool-diff');
    const heading=node('h5',`${tr('Changes')} · ${diff.path??''}`);
    panel.append(heading);
    const rows=Array.isArray(diff.rows)?diff.rows:[];
    const size=48,pages=Math.ceil(rows.length/size);
    const page=Math.min(diffPages.get(diff)??0,Math.max(0,pages-1));
    if(pages>1){
        const move=delta=>{
            diffPages.set(diff,page+delta);
            const replacement=renderDiff(diff,tr);
            panel.replaceWith(replacement);
            replacement.querySelector('button:not(:disabled)')?.focus({preventScroll:true});
        };
        const arrow=(delta,label)=>{
            const button=node('button',label,'copy-btn');
            button.type='button';
            button.disabled=page+delta<0||page+delta>=pages;
            button.onclick=()=>move(delta);
            return button;
        };
        heading.append(' ',arrow(-1,'‹'),` ${page+1}/${pages} `,arrow(1,'›'));
    }
    for(const row of rows.slice(page*size,(page+1)*size)){
        if(row.kind==='gap'){panel.append(node('div','…','tool-diff-gap'));continue;}
        const change=node('div','',`tool-diff-row diff-${row.kind}`);
        change.append(node('span',String(row.old??''),'tool-diff-line'),node('span',String(row.new??''),'tool-diff-line'),
            node('span',row.kind==='add'?'+':row.kind==='remove'?'-':' '),node('code',row.text??''));
        panel.append(change);
        if(row.no_newline)panel.append(node('div',tr('No newline at end of file'),'tool-diff-gap'));
    }
    if(diff.omitted)panel.append(node('p',tr('Diff unavailable for this file size or format.')));
    else if(diff.truncated)panel.append(node('p',tr('… More changes omitted from this preview.')));
    else if(!diff.rows?.length)panel.append(node('p',diff.new_file?tr('Created an empty file.'):tr('No text changes.')));
    return panel;
}

export function mountCommandMenu(input,candidates,uiText){
    const menu=node('div','','command-menu');menu.id='command-menu';menu.role='listbox';menu.hidden=true;menu.setAttribute('aria-label',uiText('Available commands'));input.form.prepend(menu);
    input.setAttribute('role','combobox');input.setAttribute('aria-autocomplete','list');input.setAttribute('aria-controls',menu.id);input.setAttribute('aria-expanded','false');
    let choices=[],selected=0,composing=false,dismissed=null;
    function hide(){menu.hidden=true;input.setAttribute('aria-expanded','false');input.removeAttribute('aria-activedescendant');}
    function choose(index){const value=choices[index]?.value;if(!value)return;input.value=value;dismissed=null;input.focus();input.dispatchEvent(new Event('input',{bubbles:true}));}
    function paint(){
        menu.replaceChildren(...choices.map((item,index)=>{const button=node('button');button.type='button';button.role='option';button.id=`command-option-${index}`;button.setAttribute('aria-selected',String(index===selected));button.append(node('strong',item.value),node('span',uiText(item.description)));button.addEventListener('mousedown',event=>event.preventDefault());button.addEventListener('click',()=>choose(index));return button;}));
        menu.hidden=false;input.setAttribute('aria-expanded','true');input.setAttribute('aria-activedescendant',`command-option-${selected}`);menu.children[selected]?.scrollIntoView({block:'nearest'});
    }
    function refresh(){selected=0;menu.setAttribute("aria-label",uiText("Available commands"));if(input.disabled||composing||document.activeElement!==input||dismissed===input.value){hide();return;}choices=candidates(input.value);if(!choices.length){hide();return;}paint();}
    input.addEventListener('input',()=>{if(dismissed!==input.value)dismissed=null;refresh();});input.addEventListener('focus',refresh);input.addEventListener('blur',()=>setTimeout(()=>{if(!menu.contains(document.activeElement))hide();},0));
    input.addEventListener('compositionstart',()=>{composing=true;hide();});input.addEventListener('compositionend',()=>{composing=false;refresh();});
    input.addEventListener('keydown',event=>{
        if(composing||event.isComposing||event.keyCode===229||menu.hidden)return;
        if(event.key==='Escape'){event.preventDefault();event.stopImmediatePropagation();dismissed=input.value;hide();return;}
        if(['ArrowDown','ArrowUp'].includes(event.key)){event.preventDefault();event.stopImmediatePropagation();selected=(selected+(event.key==='ArrowDown'?1:-1)+choices.length)%choices.length;paint();}
        else if(!event.shiftKey && (event.key==='Enter'||event.key==='Tab')){
            if(event.key==='Enter'&&choices[selected]?.value===input.value){hide();return;}
            event.preventDefault();event.stopImmediatePropagation();choose(selected);
        }
    },true);
    return {hide,refresh};
}
