import {test} from 'node:test';
import assert from 'node:assert/strict';
import {modelBalanceError} from '../model-errors.js';

const requestId='65c2229e-6e85-401a-aae0-a5ab374121bb';
const code='insufficient_balance_error';
test('model balance errors use HTTP status and allow only a UUID for diagnostics',()=>{
    const body=JSON.stringify({error:{code,message:`Insufficient Balance (request_id: ${requestId})`}});
    assert.deepEqual(modelBalanceError('Error: API 402: '+body),{requestId});
    assert.deepEqual(modelBalanceError('Error: provider_http_error: API 402: '+body),{requestId});
    assert.deepEqual(modelBalanceError('API 402: Insufficient Balance'),{requestId:undefined});
    assert.deepEqual(modelBalanceError('API 402: '+JSON.stringify({error:{type:code,request_id:'not a request ID'}})),{requestId:undefined});
    assert.equal(modelBalanceError('API 401: '+body),null);
    assert.equal(modelBalanceError('API 402: '+JSON.stringify({error:{code:'other',message:'Unrelated error'}})),null);
});
