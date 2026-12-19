// Offline by default. Never reads a workspace, an i profile, or conversation history.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const args = process.argv.slice(2);
const live = args[0] === '--live';
assert(!args.length || (live && args.length === 2 && /^[\w.-]+$/.test(args[1])),
    'Usage: node scripts/eval_anthropic_cache.mjs [--live MODEL]');
const model = live ? args[1] : 'offline';
const rates = live ? JSON.parse(process.env.I_AB_RATES ?? 'null') : null;
if (live) {
    assert(process.env.ANTHROPIC_API_KEY, 'Missing ANTHROPIC_API_KEY');
    assert(['input','cached','cache_write','output'].every(k => Number.isFinite(rates?.[k]) && rates[k]>=0),
        'I_AB_RATES requires input, cached, cache_write and output in USD per million');
} else {
    globalThis.fetch = () => { throw Error('offline'); };
}
const run = randomUUID();
const code = i => String((i*7919+13)%100003);
const table = Array.from({length:640},(_,i)=>'item '+i+' code '+code(i)).join('\n');
const rows = [];
for (const [j,id] of [41,573].entries()) {
    for (const cache of (j ? [true,false] : [false,true])) {
        const system = [{type:'text',text:'Dataset '+run+'\nReturn only the requested numeric code.\n'+table}];
        if (cache) system[0].cache_control = {type:'ephemeral',ttl:'5m'};
        const body = {model,system,max_tokens:64,messages:[{role:'user',content:'Code for item '+id+'?'}]};
        let data;
        if (live) {
            const response = await fetch('https://api.anthropic.com/v1/messages',{
                method:'POST',redirect:'error',signal:AbortSignal.timeout(60000),
                headers:{'anthropic-version':'2023-06-01','content-type':'application/json',
                    'x-api-key':process.env.ANTHROPIC_API_KEY},body:JSON.stringify(body)
            });
            assert(response.ok,'HTTP '+response.status+'; stopped, no retry');
            data = await response.json();
        } else {
            assert.equal(Boolean(body.system[0].cache_control),cache);
            const answer = table.split('\n').find(line=>line.startsWith('item '+id+' ')).split(' ').at(-1);
            data = {content:[{type:'text',text:answer}],usage:{}};
        }
        const u = data.usage;
        const tokens = live ? {input:u.input_tokens,output:u.output_tokens,
            cached:u.cache_read_input_tokens??0,cache_write:u.cache_creation_input_tokens??0} : null;
        if (live) assert(Object.values(tokens).every(n=>Number.isSafeInteger(n)&&n>=0));
        const usd = live ? Object.entries(tokens).reduce((sum,[k,n])=>sum+n*rates[k],0)/1e6 : null;
        const answer = data.content.filter(c=>c.type==='text').map(c=>c.text).join('').trim();
        rows.push({cache,id,correct:answer===code(id),tokens,reference_usd:usd});
    }
}
const arms = [false,true].map(cache=>{
    const subset = rows.filter(r=>r.cache===cache);
    return {cache,correct:subset.filter(r=>r.correct).length,total:subset.length,
        reference_usd:live?subset.reduce((sum,r)=>sum+r.reference_usd,0):null};
});
console.log(JSON.stringify({model,mode:live?'live':'synthetic self-test',requests:live?rows.length:0,arms,rows},null,2));
if(!live)assert(rows.every(r=>r.correct));
