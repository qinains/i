import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {test} from 'node:test';

const script=fileURLToPath(new URL('./probe.mjs',import.meta.url));
const args=['--model','deepseek-flash'];
const key='synthetic-key-not-for-network';
const ok=(content,extra={})=>({choices:[{finish_reason:'stop',message:{role:'assistant',content,...extra}}]});
const lookup=id=>({id,type:'function',function:{name:'lookup',arguments:JSON.stringify({key:id})}});
const first=ok('{"total":345}');
const second={...ok('{"total":354}'),usage:{prompt_tokens:383,completion_tokens:6,prompt_cache_hit_tokens:128}};
const both=ok(null,{tool_calls:[lookup('B4'),lookup('A7')]});

// Execute exactly the stdin form used by i. No branch falls through to a real transport.
function mock(responses,flags=[...args,'--images','--run'],extra={},status=0,viaProxy=false) {
    // Some Node releases abort before evaluating stdin for unknown proxy protocols.
    // Inject that case after bootstrap to exercise the plugin's own rejection.
    const invalidScheme=viaProxy && extra.HTTPS_PROXY?.startsWith('socks5:');
    const stub=`
        ${invalidScheme ? 'process.env.HTTPS_PROXY='+JSON.stringify(extra.HTTPS_PROXY)+';' : ''}
        const responses=${JSON.stringify(responses)};
        const payloads=[];
        globalThis.fetch=async (url,options)=>{
            const body=JSON.parse(options.body);
            const effort=process.argv.find(arg=>arg.startsWith('--effort='))?.slice(9)??'none';
            const mode=effort==='none'?'disabled':effort==='auto'?undefined:'enabled';
            if(body.thinking?.type!==mode||body.reasoning_effort!==(mode==='enabled'?effort:undefined))process.exit(30);
            if(payloads.length===1&&effort==='high'&&body.messages[1].reasoning_content!=='private fixture')process.exit(35);
            if(url!=='https://api.deepseek.com/chat/completions'||options.redirect!=='error'||
                options.method!=='POST'||!options.signal||body.max_tokens!==(effort==='none'?128:1024)||body.stream||
                options.headers.authorization!=='Bearer '+process.env.API_KEY||
                options.body.includes(process.env.API_KEY)||options.body.length>4096||
                payloads.length>=responses.length)process.exit(31);
            if(payloads.length===1&&body.response_format&&body.messages[0].content!==payloads[0].messages[0].content)process.exit(32);
            if(payloads.length===1&&process.argv.includes('--roundtrip')&&(
                body.messages[0].content!==payloads[0].messages[0].content||
                body.messages[1].role!=='assistant'||
                JSON.stringify(body.messages.slice(2).map(m=>[m.tool_call_id,m.content]))!==JSON.stringify([['B4','59'],['A7','137']])))process.exit(34);
            if(payloads.length===3&&(!Array.isArray(body.messages[0].content)||
                body.messages[0].content.filter(p=>p.image_url?.url.startsWith('data:image/png;base64,')).length!==2))
                process.exit(33);
            const reply=responses[payloads.length];
            payloads.push(body);
            if(reply==='offline')throw Error(process.env.API_KEY);
            return new Response(JSON.stringify(reply),{status:reply.http_status??200});
        };
        process.on('exit',code=>{if(code===0&&payloads.length!==responses.length)process.exitCode=34;});
    `;
    const runtime=viaProxy?['--no-warnings','--use-env-proxy']:[];
    const result=spawnSync(process.execPath,[...runtime,'--input-type=module','-',...flags],{
        input:stub+readFileSync(script,'utf8'),timeout:6000,encoding:'utf8',
        env:{API_KEY:key,API_BASE_URL:'https://example.invalid/',...extra,
            ...(invalidScheme?{HTTPS_PROXY:'http://127.0.0.1:3067/'}:{})}
    });
    assert.ok(!(result.stdout+result.stderr).includes(key));
    assert.equal(result.status,status,result.stderr);
    if(status!==0)return assert.equal(result.stdout,'');
    assert.equal(result.stderr,'');
    const data=JSON.parse(result.stdout);
    assert.equal(data.attempts.length,data.requests);
    assert.equal(data.requests,responses.length);
    assert.ok(data.requests<=data.max_requests);
    return data;
}

test('tool roundtrip verifies the answer and never dispatches invalid calls',()=>{
    const flags=[...args,'--roundtrip','--run'];
    assert.equal(mock([both,ok('196')],flags).capabilities.roundtrip,'pass');
    assert.equal(mock([both,ok('195')],flags).capabilities.roundtrip,'fail');
    assert.equal(mock([ok(null,{tool_calls:[lookup('XX')]})],flags).requests,1);
});

test('thinking level matches the wire and the report omits private replay data',()=>{
    const flags=[...args,'--roundtrip','--run'];
    const calls=ok(null,{tool_calls:[lookup('B4'),lookup('A7')],reasoning_content:'private fixture'});
    for(const level of ['none','auto','high']){
        const report=mock([calls,ok('196')],[...flags,'--effort='+level]);
        assert.equal(report.capabilities.roundtrip,'pass');
        assert.ok(!JSON.stringify(report).includes('private fixture'));
    }
    mock([],[...flags,'--effort=high','--effort=auto'],{},2);
    mock([],[...flags,'--effort=invalid'],{},2);
});

test('model probe is offline by default, embeddable and rejects malformed options before dispatch',()=>{
    const direct=spawnSync(process.execPath,[script,...args],{env:{},encoding:'utf8'});
    assert.equal(direct.status,0,direct.stderr);
    assert.deepEqual(JSON.parse(direct.stdout),mock([],args));
    const report=mock([],args);
    assert.ok(report.dry_run);
    assert.equal(report.max_requests,3);
    assert.equal(report.capabilities.images,'skipped');
    for (const flags of [['--model','a/b'],[...args,'--endpoint','https://example.invalid'],[...args,'--run']])
        mock([],[...flags,'--run'],{},2);
    mock([],[...args,'--run'],{API_KEY:''},2);
    mock([],[...args,'--run'],{NODE_TLS_REJECT_UNAUTHORIZED:'0'},2);
});

test('model probe never drops an explicit proxy or bypasses it via inherited settings',()=>{
    const flags=[...args,'--run'], env={HTTPS_PROXY:'http://127.0.0.1:3067/'};
    mock([],flags,env,2);
    if(!process.allowedNodeEnvironmentFlags.has('--use-env-proxy'))return;
    for(const override of [{HTTPS_PROXY:''},{HTTPS_PROXY:'socks5://127.0.0.1:3067/'},{NO_PROXY:'*'},
        {HTTPS_PROXY:'https://user:pass@127.0.0.1:3067/'}])
        mock([],flags,{...env,...override},2,true);
    assert.equal(mock([first,second,both],flags,env,0,true).capabilities.tools,'pass');
});

test('model probe checks exact structured answers, distinct tool calls and the second cache observation',()=>{
    const result=mock([first,second,both,ok('3, 2')]);
    assert.deepEqual(result.capabilities,{tools:'pass',parallel_tools:'pass',images:'pass',json:'pass',calculation:'pass',cache:'pass'});
    assert.deepEqual(result.attempts[1],{probe:'prefix',http_status:200,status:'ok',input_tokens:383,output_tokens:6,cached_tokens:128});
    assert.equal(result.max_requests,4);
    const wrong=mock([first,ok('{"total":355}'),ok(null,{tool_calls:[lookup('A7')]}),ok('2,3')]);
    assert.deepEqual(wrong.capabilities,{tools:'pass',parallel_tools:'fail',images:'fail',json:'pass',calculation:'fail',cache:'unknown'});
    const malformed=mock([ok('not json'),second,ok(null,{tool_calls:[lookup('A7'),lookup('A7')]})],[...args,'--run']);
    assert.deepEqual(malformed.capabilities,{tools:'fail',parallel_tools:'unknown',images:'skipped',json:'fail',calculation:'unknown',cache:'pass'});
});

test('model probe separates unsupported capabilities from transient errors, truncation and bad answers',()=>{
    const rejected=mock([first,second,both,{http_status:400,error:{message:'This model does not support image_url: '+key}}]);
    assert.equal(rejected.capabilities.images,'unsupported');
    const noJson=mock([{http_status:422,error:{param:'response_format',code:'unsupported_parameter'}},both,ok(key)]);
    assert.equal(noJson.capabilities.json,'unsupported');
    assert.equal(noJson.capabilities.cache,'unknown');
    assert.equal(noJson.capabilities.tools,'pass');
    const unrelated=mock([{http_status:400,error:{param:'model',message:'Model not supported. Use response_format instead.'}}]);
    assert.equal(unrelated.capabilities.json,'unknown');
    const badFormat=mock([first,second,both,{http_status:400,error:{message:'Unsupported image binary format.'}}]);
    assert.equal(badFormat.capabilities.images,'unknown');
    for(const reply of ['offline',{http_status:429,error:{message:key}},{http_status:401,error:{message:key}},
        {http_status:503,error:{message:key}},ok('x'.repeat(65536)),{choices:[{finish_reason:'length'}]}]){
        const report=mock([reply]);
        assert.ok(Object.values(report.capabilities).every(value=>value==='unknown'));
    }
});
