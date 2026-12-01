import test from 'node:test';
import assert from 'node:assert/strict';
import {normalizeEndpoint,validateCustomHeaders,requestCompletion} from '../transport.js';
import {sendResponses} from './responses-fixture.mjs';
test('endpoint normalization accepts base and full endpoint identically',()=>{
    assert.equal(normalizeEndpoint('https://api.example/v1/'),'https://api.example/v1/chat/completions');
    assert.equal(normalizeEndpoint('https://api.example/v1/chat/completions'),'https://api.example/v1/chat/completions');
    for(const url of ['http://api.example/v1','https://u:p@api.example','https://api.example/?key=x']) assert.throws(()=>normalizeEndpoint(url));
});
test('custom headers validate and cannot replace credentials or routing',()=>{
    assert.deepEqual(validateCustomHeaders('{"X-Client":"test"}'),{'x-client':'test'});
    for(const raw of ['oops','[]','{"Authorization":"bad"}','{"X-Harness-Upstream":"bad"}','{"Origin":"bad"}','{"x":1}']) assert.throws(()=>validateCustomHeaders(raw));
});
test('malformed custom-header JSON does not expose draft credentials',()=>{
    assert.throws(()=>validateCustomHeaders('{"X-Gateway":"DUMMY_SECRET",oops}'),error=>
        error.message==='Custom headers must be a JSON object.'&&!error.message.includes('DUMMY_SECRET'));
});
test('Anthropic endpoints and auth header reservations',()=>{
    for(const base of ['https://api.example','https://api.example/v1/','https://api.example/v1/messages']) assert.equal(normalizeEndpoint(base,'anthropic'),'https://api.example/v1/messages');
    assert.throws(()=>normalizeEndpoint('https://api.example','unknown'));
    for(const name of ['x-api-key','anthropic-version','anthropic-dangerous-direct-browser-access']) assert.throws(()=>validateCustomHeaders(JSON.stringify({[name]:'bad'})));
});
test('Responses direct completion sends native JSON and reconstructs SSE',async()=>{
    for(const base of ['https://api.example','https://api.example/v1/','https://api.example/v1/responses']){
        assert.equal(normalizeEndpoint(base,'responses'),'https://api.example/v1/responses');
    }
    const original=globalThis.fetch;
    let calls=0;
    try {
        globalThis.fetch=async(url,{body,headers})=>{
            calls++;assert.equal(url,'https://api.example/v1/responses');
            assert.equal(headers.authorization,'Bearer FIXTURE');assert.equal(headers['x-api-key'],undefined);
            const chunks=[];let responseHeaders;
            sendResponses({writeHead(_status,value){responseHeaders=value;},write(value){chunks.push(value);},end(value){if(value)chunks.push(value);}},JSON.parse(body));
            return new Response(chunks.join(''),{headers:responseHeaders});
        };
        for(const stream of [false,true]){
            const result=JSON.parse(await requestCompletion({endpoint:'https://api.example',protocol:'responses',apiKey:'FIXTURE',body:{model:'fixture',input:[{role:'user',content:'Hi'}],stream,store:false}}));
            assert.equal(result.status,'completed');
            assert.equal(result.output[0].content[0].text,'Responses connected.');
        }
        assert.equal(calls,2);
    } finally {globalThis.fetch=original;}
});
test('Anthropic direct completion forwards native JSON and dedicated browser headers without retry',async()=>{
    const original=globalThis.fetch;let requests=0;
    const body={model:'fixture',system:[],messages:[{role:'user',content:[{type:'text',text:'Hi'}]}],max_tokens:5,stream:false};
    try {
        globalThis.fetch=async(url,options)=>{
            requests++;assert.equal(url,'https://api.example/v1/messages');
            assert.deepEqual(JSON.parse(options.body),body);assert.equal(options.headers.authorization,undefined);
            assert.equal(options.headers['x-api-key'],'KEY');assert.equal(options.headers['anthropic-version'],'2023-06-01');assert.equal(options.headers['anthropic-dangerous-direct-browser-access'],'true');
            assert.equal(options.redirect,'error');assert.equal(options.credentials,'omit');
            return new Response(JSON.stringify({type:'message',role:'assistant',content:[{type:'text',text:'Hi'}],stop_reason:'end_turn'}),{headers:{'content-type':'application/json'}});
        };
        const result=JSON.parse(await requestCompletion({endpoint:'https://api.example',protocol:'anthropic',body,apiKey:'KEY'}));
        assert.equal(result.type,'message');assert.equal(result.choices,undefined);assert.equal(requests,1);
        globalThis.fetch=async()=>{requests++;throw new Error('network KEY');};
        await assert.rejects(requestCompletion({endpoint:'https://api.example',protocol:'anthropic',body,apiKey:'KEY'}),error=>error.message==='network [redacted]');
        assert.equal(requests,2);
    } finally {globalThis.fetch=original;}
});
