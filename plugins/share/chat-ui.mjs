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
export function toolEntry(title){
    const details=node('details','','tool-entry');
    details.append(node('summary',title));
    return details;
}
export function renderDiff(diff,tr=value=>value){
    const panel=node('div','','tool-diff');
    panel.append(node('h5',`${tr('Changes')} · ${diff.path??''}`));
    for(const row of diff.rows??[]){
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
