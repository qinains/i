import {test} from 'node:test';
import assert from 'node:assert/strict';
import {recoverableFiles} from '../file-recovery.js';

function write(id,path,content,result){
    return [{role:'assistant',tool_calls:[{id,function:{name:'write',arguments:JSON.stringify({path,content})}}]},
        {role:'tool',tool_call_id:id,content:result}];
}
test('only the last verified complete write for each persistent path is offered',()=>{
    const history=[
        ...write('a','/workspace/site/index.html','old','Wrote 3 bytes to site/index.html'),
        ...write('b','site/./index.html','新','Wrote 3 bytes to site/index.html'),
        ...write('c','site/index.html','lost','ERROR: outcome unknown'),
        ...write('d','/tmp/scratch.txt','tmp','Wrote 3 bytes to /tmp/scratch.txt'),
        ...write('e','../outside','abc','Wrote 3 bytes to ../outside'),
        ...write('f','size.txt','你好','Wrote 2 bytes to size.txt'),
        ...write('g','wrong.txt','yes','Wrote 3 bytes to other.txt'),
        ...write('h','/workspace/tmp/valid.txt','ok','Wrote 2 bytes to tmp/valid.txt'),
    ];
    assert.deepEqual(recoverableFiles(history),[
        {path:'site/index.html',content:'新',size:3},{path:'tmp/valid.txt',content:'ok',size:2},
    ]);
});
test('a later result cannot confirm a write from a different assistant batch',()=>{
    const [call,result]=write('reused','test.txt','ok','Wrote 2 bytes to test.txt');
    assert.deepEqual(recoverableFiles([call,{role:'assistant',content:'next batch'},result]),[]);
});
