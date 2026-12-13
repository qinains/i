import {test} from 'node:test';
import assert from 'node:assert/strict';
import {compareRecordedAudits} from './compare_request_audit.mjs';

test('compares native and browser shape evidence without echoing inputs',()=>{
    const sample={kind:'model',data:{input_items:3,body_bytes:80,first_change:'history',prompt:'SECRET'}};
    const usage={resources:{requests:2,summary:{requests:0}}};
    const before={usage,timing:{request_composition:{http_body_samples:[sample]},tool:{calls:3}}};
    const after={usage,audit:[{...sample,data:{...sample.data,body_bytes:60}}],tool_calls:1};
    const result=compareRecordedAudits(before,after);
    assert.equal(result.first_different_sample,1);
    assert.deepEqual(result.delta,{requests:0,summary:0,tools:-2});
    assert.ok(!JSON.stringify(result).includes('SECRET'));
    assert.throws(()=>compareRecordedAudits({},after));
});
