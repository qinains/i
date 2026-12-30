import test from 'node:test';
import assert from 'node:assert/strict';
import {deliverySummary,meterDetails,referenceCost} from '../meter.js';

test('a reopened turn is evidence, not proof of acceptance or a live process',()=>{
    const data={requests:2,priced_responses:1,estimated_usd:0};
    const lastDelivery={status:'unverified',model:'fixture',tools:2};
    const record={status:'idle',lastDelivery,resourceMeter:{data}};
    assert.equal(deliverySummary({}),'');
    assert.equal(deliverySummary({...record,status:'running'}),'');
    assert.match(deliverySummary(record),/fixture.*unverified.*2 tools.*cost unknown/);
    data.priced_responses=2;
    assert.equal(referenceCost(data),'Est. $0.0000');
    assert.match(deliverySummary(record),/Est\. \$0\.0000/);
    assert.match(deliverySummary({...record,status:'interrupted'}),/unknown/);
    assert.match(deliverySummary({...record,journal:{}}),/unknown/);
    assert.equal(referenceCost({requests:1,estimated_usd:2}),'cost unknown');
    assert.equal(referenceCost({requests:1,priced_responses:1,estimated_usd:-1}),'cost unknown');
    assert.equal(deliverySummary({...record,lastDelivery:{...lastDelivery,status:'verified'}}),'');
});

test('paired tokens use only paired responses; prefix is not a cache hit',()=>{
    const text=meterDetails({data:{requests:2,priced_responses:1,cache_read_discount_usd:-.01,
        model:{requests:2,responses:2,cache_paired_responses:1,cache_basis_points:2500,paired_cached:10,paired_input:40},
        prefix:{compared_prefix_items:0,input_items:6,first_changed_item:0,system_unchanged:true,tool_schema_unchanged:false,first_change:'tools',first_changed_tool:{index:1,kind:'name_or_order'}}}});
    assert.match(text,/25.0% \(1\/2 responses\)/);
    assert.match(text,/10 cached \/ 40 input; 30 not read/);
    assert.ok(text.includes('$-0.01000000 (already included; priced 1/2)'));
    assert.match(text,/system unchanged; tools changed/);
    assert.match(text,/first differing tool index 1: name or order/);
    assert.match(text,/first differing index 0/);
});

test('zero, missing and unsafe integers are distinct',()=>{
    const task={requests:1,responses:1};
    assert.match(meterDetails({data:{model:task}}),/provider cache not reported/);
    const data={model:{...task,cache_zero_reads:1,cache_zero_after_append:1,cache_paired_responses:1,cache_basis_points:0,paired_input:2**54,paired_cached:0}};
    assert.match(meterDetails({data}),/1 after append-only/);
    assert.doesNotMatch(meterDetails({data}),/paired tokens|discount/);
});

test('body audit coverage, signed deltas and stable-only hit rate are separate',()=>{
    const data={model:{requests:3,responses:3}};
    assert.match(meterDetails({data}),/HTTP body audit: not reported\nLast model JSON body: unavailable/);
    data.prefix_stats={http_body_samples:0,stable:0,system:0,tools:0,history:0,images:0,unknown:0,paired:0,basis_points:null};
    assert.match(meterDetails({data}),/0\/3 model responses sampled/);
    assert.doesNotMatch(meterDetails({data}),/stable/);
    data.prefix={body_bytes:128};
    data.prefix_stats.http_body_samples=1;
    assert.match(meterDetails({data}),/128 B \(delta unavailable\)/);
    Object.assign(data.prefix_stats,{http_body_samples:3,stable:1,history:1});
    data.prefix.body_bytes_delta=-80;
    assert.match(meterDetails({data}),/delta -80 B\)\nTurn prefix: 1\/2 stable/);
    assert.match(meterDetails({data}),/stable prefixes: not reported/);
    Object.assign(data.prefix_stats,{basis_points:0,paired:1});
    data.prefix.body_bytes_delta=0;
    assert.match(meterDetails({data}),/delta \+0 B/);
    assert.match(meterDetails({data}),/stable prefixes: 0.0% \(1\/1 responses\)/);
});
