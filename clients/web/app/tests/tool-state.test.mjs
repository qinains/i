import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {toolState,renderDiff} from '../chat-ui.js';

test('Terminal, Share and Web agree on active tool phases and localized names',async()=>{
    const read=async path=>JSON.parse(await readFile(new URL(path,import.meta.url)));
    const contract=await read('../../../terminal/src/tool-phases.json');
    const phases=await read('../../../terminal/src/phase-labels.json');
    for(const [name,state] of Object.entries(contract)){
        assert.equal(toolState({name,pending:true}),state);
    }
    for(const [code,labels] of Object.entries(phases)){
        const catalog=await read('../../../../locales/web/'+code+'.json');
        for(const state of new Set(Object.values(contract)))assert.equal(catalog[state],labels[phases.en.indexOf(state)]);
    }
    assert.equal(toolState({text:'ERROR: test'}),'Failed');
    assert.equal(toolState({display:{failed:true}}),'Failed');
    assert.equal(toolState({interrupted:true,pending:true}),'Interrupted');
    assert.equal(toolState({text:'ok'}),'Done');
});

test('live Share and saved Web calls honor the protocol outcome over raw exit flags',async()=>{
    const contract=JSON.parse(await readFile(new URL('../../../../crates/protocol/src/tool-outcomes.json',import.meta.url)));
    for(const {expected,text} of contract){
        const display={outcome:expected,failed:expected!=='Done'};
        assert.equal(toolState({display,text}),expected);
        assert.equal(toolState(JSON.parse(JSON.stringify({outcome:display.outcome}))),expected);
    }
    assert.equal(toolState({display:{exit_code:2}}),'Failed');
    assert.equal(toolState({display:{output:'INTERRUPTED: execution outcome unknown.'}}),'Interrupted');
    assert.equal(toolState({display:{output:'normal'},text:'ERROR: denied'}),'Failed');
});

test('diff paging creates only the selected rows and preserves position across redraws',t=>{
    const old=globalThis.document;
    t.after(()=>{if(old===undefined)delete globalThis.document;else globalThis.document=old;});
    let panel;
    globalThis.document={createElement:tag=>({
        tag,children:[],append(...items){this.children.push(...items);},
        replaceWith(next){panel=next;},querySelector(){return null;}
    })};
    const diff={rows:Array.from({length:101},(_,i)=>({kind:'add',new:i+1,text:'line '+i}))};
    panel=renderDiff(diff);
    const buttons=()=>panel.children[0].children.filter(x=>x.tag==='button');
    assert.equal(panel.children.length,49);
    assert.equal(buttons()[0].disabled,true);
    buttons()[1].onclick();
    buttons()[1].onclick();
    panel=renderDiff(diff);
    assert.equal(panel.children.length,6);
    assert.equal(panel.children[1].children.at(-1).textContent,'line 96');
    assert.equal(buttons()[1].disabled,true);
    buttons()[0].onclick();
    assert.equal(panel.children[1].children.at(-1).textContent,'line 48');
});
