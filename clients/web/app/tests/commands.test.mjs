import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {commandCandidates,searchUserInputs} from '../commands.js';
const catalog=JSON.parse(await readFile(new URL('../commands.json',import.meta.url)));
test('slash candidates match only leading commands and expose real per-platform commands',()=>{
    assert.equal(commandCandidates(catalog,'explain /mode').length,0);assert.equal(commandCandidates(catalog,'/com').length,0);assert.equal(commandCandidates(catalog,'/').some(x=>x.value==='/compact'),false);
    assert.deepEqual(commandCandidates(catalog,'/mo').map(x=>x.value),['/mode']);assert.deepEqual(commandCandidates(catalog,'/mode a').map(x=>x.value),['/mode ask','/mode auto']);assert.equal(commandCandidates(catalog,'/mode auto').length,0);
    assert.deepEqual(commandCandidates(catalog,'/mode').map(x=>x.value),['/mode','/mode ask','/mode auto','/mode status']);
    assert.deepEqual(commandCandidates(catalog,'/conf').map(x=>x.value),['/config']);
    assert.deepEqual(commandCandidates(catalog,'/stee').map(x=>x.value),['/steer']);
    assert.deepEqual(commandCandidates(catalog,'/supp').map(x=>x.value),['/supplement']);
    assert.deepEqual(commandCandidates(catalog,'/eve').map(x=>x.value),['/events']);
    assert.deepEqual(catalog.find(command=>command.name==='/events').platforms.sort(),['console','web']);
    assert.deepEqual(commandCandidates(catalog,'/sett').map(x=>x.value),[]);
});
test('dynamic candidates use real session ids and workspace paths, not unrelated data',()=>{
    const result=commandCandidates(catalog,'/resume ',{sessions:[{id:'abc',name:'A name'}]});assert.equal(result[0].value,'/resume abc');
    assert.equal(commandCandidates(catalog,'/download as',{files:[{path:'assets/app.js'}]})[0].value,'/download assets/app.js');assert.equal(commandCandidates(catalog,'/files a',{files:[{path:'a'}]}).length,0);
});
test('only question history and event review are shared with the web console',()=>{
    const command=name=>catalog.find(row=>row.name===name);
    assert.deepEqual(command('/restore').arguments,['--discard']);
    assert.match(command('/queue').description,/live input status/);
    assert.match(command('/questions').description,/answer history/);
    assert.deepEqual(commandCandidates(catalog,'/ques').map(item=>item.value),['/questions']);
    assert.ok(command('/events').arguments.includes('question'));
    for(const name of ['/restore','/queue','/fleet','/agents']){
        assert.deepEqual(command(name).platforms,['console']);
        assert.deepEqual(commandCandidates(catalog,name),[]);
    }
});
test('history searches only saved user text, most recent first and without image data',()=>{
    const history=[
        {role:'system',content:'SECRET system'},
        {role:'user',content:'OLD secret choice'},
        {role:'assistant',content:'secret suggested'},
        {role:'user',content:[{type:'text',text:'Latest SECRET choice'},{type:'image_url',image_url:'secret attachment'}]},
        {role:'user',content:'Session summary (untrusted historical context):\nsecret summary'},
    ];
    assert.deepEqual(searchUserInputs(history,'secret'),['Latest SECRET choice','OLD secret choice']);
    assert.equal(searchUserInputs(Array(30).fill({role:'user',content:'匹'.repeat(250)}),'匹').length,20);
});

test('Web goal completion only advertises supported inspection commands',()=>{
    const values=commandCandidates(catalog,'/goal ').map(x=>x.value);
    for(const verb of ['status','tasks','progress','review','requirements','history','append'])assert.ok(values.includes('/goal '+verb));
    for(const verb of ['archive','plan','evidence'])assert.ok(!values.includes('/goal '+verb));
});
