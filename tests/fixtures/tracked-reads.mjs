import assert from 'node:assert/strict';

export function trackedReads() {
    const path='sample.txt', original='stable\nold\nremoved\n', changed='stable\nnew\n';
    const task={text:'inspect the sample',files:{[path]:original},steps:8};
    const read=(since,id)=>call('read',{files:[{path,since}]},id);
    let baseline;
    const call=(name,args,id)=>({choices:[{finish_reason:'tool_calls',message:{role:'assistant',tool_calls:[
        {id,type:'function',function:{name,arguments:JSON.stringify(args)}},
    ]}}]});
    const finish=content=>({choices:[{finish_reason:'stop',message:{role:'assistant',content}}]});
    function reply(body,i) {
        const row=()=>JSON.parse(body.messages.at(-1).content).results[0];
        switch(i){
            case 0: return read('track','initial');
            case 1:
                baseline=row().version;
                assert.ok(baseline);
                assert.equal(row().content,'1: stable\n2: old\n3: removed\n');
                return read(baseline,'same');
            case 2:
                assert.equal(row().unchanged,true);
                assert.equal(row().content,'');
                return call('write',{path,content:changed},'replace');
            case 3: return read(baseline,'changed');
            case 4:
                assert.equal(row().delta,true);
                assert.equal(row().range_lines,2);
                assert.equal(row().content,'2: new\n');
                return finish('done');
            case 5: return read(baseline,'resumed');
            case 6:
                assert.equal(row().delta,undefined);
                assert.equal(row().content,'1: stable\n2: new\n');
                return finish('done');
            default: assert.fail('unexpected model request');
        }
    }
    return {task,reply};
}
