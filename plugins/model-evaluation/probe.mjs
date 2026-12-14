// Standalone and embeddable on stdin. Only synthetic requests; no tool execution.
import {fileURLToPath} from 'node:url';
import {crc32,deflateSync} from 'node:zlib';

const endpoint='https://api.deepseek.com/chat/completions';
const responseLimit=64*1024;
const parse=text=>{try{return JSON.parse(text);}catch{return null;}};
const count=value=>Number.isSafeInteger(value)&&value>=0?value:null;

// Shared with Lean ABC. No metadata or image library is needed.
export function dots(count) {
    const size=128;
    const word=n=>{const b=Buffer.alloc(4);b.writeUInt32BE(n);return b;};
    const chunk=(type,bytes)=>{
        const data=Buffer.concat([Buffer.from(type),bytes]);
        return Buffer.concat([word(bytes.length),data,word(crc32(data))]);
    };
    const pixels=Buffer.alloc(size*(size+1),255);
    for(let y=0;y<size;y++){
        pixels[y*(size+1)]=0;
        for(let x=0;x<size;x++)for(let n=0;n<count;n++)
            if((x-32-64*(n%2))**2+(y-32-64*Math.floor(n/2))**2<17**2)pixels[y*(size+1)+1+x]=0;
    }
    return Buffer.concat([Buffer.from('89504e470d0a1a0a','hex'),
        chunk('IHDR',Buffer.concat([word(size),word(size),Buffer.from([8,0,0,0,0])])),
        chunk('IDAT',deflateSync(pixels)),chunk('IEND',Buffer.alloc(0))]);
}

function fixture(probe) {
    if(probe==='images')return {messages:[{role:'user',content:[
        {type:'text',text:'Count black disks on each white background. Reply only with the two integers, in order, separated by a comma.'},
        ...[3,2].map(n=>({type:'image_url',image_url:{url:'data:image/png;base64,'+dots(n).toString('base64')}}))
    ]}]};
    if(probe==='tools')return {
        messages:[{role:'user',content:'Call lookup for A7 and B4 independently. Return both calls in this response, one per key, without text.'}],
        tools:[{type:'function',function:{name:'lookup',description:'Look up one synthetic record.',
            parameters:{type:'object',properties:{key:{type:'string',enum:['A7','B4']}},required:['key'],additionalProperties:false}}}]
    };
    // Keep an identical prefix and change the final question. Cache reuse is observed, not assumed.
    const rows=Array.from({length:48},(_,i)=>'id='+i+' cents='+(100+3*i));
    return {response_format:{type:'json_object'},messages:[
        {role:'system',content:'Return only a JSON object with the integer field total. Sum only the requested rows in this synthetic ledger.\n'+rows.join('\n')},
        {role:'user',content:'Sum cents for IDs '+(probe==='json'?'1, 5, 9':'2, 6, 10')+'.'}
    ]};
}

function toolEvidence(caps,calls) {
    if(!Array.isArray(calls)||!calls.length){caps.tools='fail';return;}
    const ids=new Set(),keys=new Set();
    for(const call of calls) {
        const f=call?.function;
        const args=typeof f?.arguments==='string'?parse(f.arguments):null;
        if(call?.type!=='function'||typeof call.id!=='string'||!call.id.trim()||ids.has(call.id)||
            f?.name!=='lookup'||!['A7','B4'].includes(args?.key)||Object.keys(args).length!==1){
            caps.tools='fail';return;
        }
        ids.add(call.id);
        keys.add(args.key);
    }
    caps.tools='pass';
    caps.parallel_tools=calls.length===2&&keys.size===2?'pass':'fail';
}

// A bad answer is not an unsupported API. Require an explicit, field-specific rejection.
function unsupported(probe,status,error) {
    if(![400,422].includes(status))return false;
    const field=probe==='tools'?'tools':probe==='images'?'image_url':'response_format';
    if(error?.param===field&&['unsupported_parameter','unsupported_value','not_supported'].includes(error?.code))return true;
    const message=typeof error?.message==='string'?error.message.toLowerCase():'';
    if(error?.param&&error.param!==field)return false;
    const feature=probe==='images'?'(?:images?|image_url)':probe==='tools'?'tools?':'(?:response_format|json_object)';
    const normalized=message.replace(/[`'"]/gu,'');
    return new RegExp('\\b(?:does not support '+feature+'|'+feature+' (?:is |are )?not supported)\\b','u').test(normalized);
}

function roundtripPayload(calls,reasoning) {
    const body=fixture('tools');
    body.messages[0].content+=' After lookup return only the sum of the two integer values.';
    if(!calls)return body;
    body.messages.push({role:'assistant',content:null,tool_calls:calls,...(reasoning?{reasoning_content:reasoning}:{})});
    for(const call of calls){
        const key=parse(call.function.arguments).key;
        body.messages.push({role:'tool',tool_call_id:call.id,content:key==='A7'?'137':'59'});
    }
    return body;
}

async function request(model,key,probe,attempt,payload,effort) {
    const signal=AbortSignal.timeout(15000);
    try {
        const response=await fetch(endpoint,{method:'POST',redirect:'error',signal,
            headers:{'content-type':'application/json',authorization:'Bearer '+key},
            body:JSON.stringify({model,stream:false,max_tokens:effort==='none'?128:1024,
                ...(effort==='none'?{thinking:{type:'disabled'}}:effort==='auto'?{}:
                    {thinking:{type:'enabled'},reasoning_effort:effort}),...payload})});
        attempt.http_status=response.status;
        attempt.status=response.ok?'invalid_response':'http_error';
        const chunks=[];
        let length=0;
        for await(const chunk of response.body) {
            if((length+=chunk.length)>responseLimit)return null;
            chunks.push(chunk);
        }
        const data=parse(Buffer.concat(chunks).toString('utf8'));
        if(!response.ok)return {unsupported:unsupported(probe,response.status,data?.error)};
        if(data?.error||!Array.isArray(data?.choices)||data.choices.length!==1)return null;
        const {message,finish_reason:finish}=data.choices[0]??{};
        if(message?.role!=='assistant'||!['stop','tool_calls'].includes(finish))return null;
        const usage=data.usage;
        attempt.input_tokens=count(usage?.prompt_tokens);
        attempt.output_tokens=count(usage?.completion_tokens);
        const cached=count(usage?.prompt_cache_hit_tokens??usage?.prompt_tokens_details?.cached_tokens);
        if(attempt.input_tokens!==null&&cached<=attempt.input_tokens)attempt.cached_tokens=cached;
        attempt.status='ok';
        return {message};
    } catch {
        attempt.status=signal.aborted?'timeout':'network_error';
        return null;
    }
}

async function main(argv) {
    const flags=new Set(argv.slice(2));
    const [arg,model]=argv;
    if(arg!=='--model'||!model||!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/u.test(model)||
        flags.size!==argv.length-2)throw Error();
    const levels=[...flags].filter(flag=>flag.startsWith('--effort='));
    if(levels.length>1)throw Error();
    const effort=levels[0]?.slice(9)??'none';
    if(!['none','auto','low','medium','high','max','xhigh','minimal'].includes(effort)||
        [...flags].some(flag=>!['--images','--run','--roundtrip',levels[0]].includes(flag)))throw Error();
    const run=flags.has('--run'), images=flags.has('--images');
    const caps={tools:'unknown',parallel_tools:'unknown',json:'unknown',calculation:'unknown',images:images?'unknown':'skipped',cache:'unknown'};
    const roundtrip=flags.has('--roundtrip');
    if(roundtrip&&images)throw Error();
    if(roundtrip)Object.assign(caps,{roundtrip:'unknown',json:'skipped',calculation:'skipped',cache:'skipped'});
    const probes=roundtrip?['tools','roundtrip']:['json','prefix','tools',...(images?['images']:[])];
    const result={version:1,provider:'deepseek',model,dry_run:!run,max_requests:probes.length,requests:0,capabilities:caps,attempts:[]};
    if(!run)return result;
    const key=process.env.API_KEY;
    if(!key||!(/^[!-~]{1,2048}$/u.test(key))||model===key||process.env.NODE_TLS_REJECT_UNAUTHORIZED==='0'||
        process.env.NODE_USE_ENV_PROXY==='1')throw Error();
    const proxied=process.execArgv.includes('--use-env-proxy');
    if(proxied!==!!process.env.HTTPS_PROXY)throw Error();
    if(proxied){
        const proxy=new URL(process.env.HTTPS_PROXY);
        if(!process.allowedNodeEnvironmentFlags.has('--use-env-proxy')||
            !['http:','https:'].includes(proxy.protocol)||proxy.port==='0'||proxy.username||proxy.password||
            proxy.search||proxy.hash||proxy.pathname!=='/'||
            Object.keys(process.env).some(k=>['NO_PROXY','no_proxy','https_proxy'].includes(k)))throw Error();
    }
    const answers=[];
    let calls,reasoning;
    for(const probe of probes) {
        if(probe==='prefix'&&!answers.length)continue;
        if(probe==='roundtrip'&&!calls)break;
        const attempt={probe,status:'network_error',http_status:null,input_tokens:null,output_tokens:null,cached_tokens:null};
        result.attempts.push(attempt);
        result.requests++;
        const payload=roundtrip?roundtripPayload(calls,reasoning):fixture(probe);
        const response=await request(model,key,probe,attempt,payload,effort);
        if(!response?.message){
            if(response?.unsupported&&probe!=='prefix'&&probe!=='roundtrip')caps[probe]='unsupported';
            if(response?.unsupported)continue;
            break;
        }
        const message=response.message;
        const text=typeof message.content==='string'?message.content.trim():'';
        if(probe==='tools'){
            toolEvidence(caps,message.tool_calls);
            if(roundtrip&&caps.parallel_tools==='pass'&&message.tool_calls.every(c=>c.id.length<=128&&c.function.arguments.length<=256)){
                calls=message.tool_calls.map(c=>({id:c.id,type:'function',function:{name:'lookup',arguments:c.function.arguments}}));
                if(effort!=='none'&&typeof message.reasoning_content==='string')reasoning=message.reasoning_content;
            }
        }
        else if(probe==='roundtrip')caps.roundtrip=text==='196'&&!message.tool_calls?.length?'pass':'fail';
        else if(probe==='images')caps.images=/^3\s*,\s*2$/u.test(text)?'pass':'fail';
        else {
            const value=parse(text);
            const valid=Number.isSafeInteger(value?.total)&&Object.keys(value).length===1;
            answers.push({json:valid,calculation:valid&&value.total===(probe==='json'?345:354)});
            if(probe==='prefix'&&attempt.cached_tokens>0)caps.cache='pass';
        }
    }
    if(answers.length===2){
        caps.json=answers.every(answer=>answer.json)?'pass':'fail';
        if(caps.json==='pass')caps.calculation=answers.every(answer=>answer.calculation)?'pass':'fail';
    }
    return result;
}

if(import.meta.main??(process.argv[1]==='-'?import.meta.url.endsWith('/[eval1]'):process.argv[1]===fileURLToPath(import.meta.url))){
    try {console.log(JSON.stringify(await main(process.argv.slice(2))));}
    catch {console.error('Model probe configuration or runtime error.');process.exitCode=2;}
}
