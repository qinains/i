import assert from 'node:assert/strict';
import {execFile} from 'node:child_process';
import {mkdtemp,readFile,rm,writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {test} from 'node:test';
import {promisify} from 'node:util';
import {readBrowserUsage} from './eval_lean_summary.mjs';

// Stand in for the native connection helper. There is no upstream transport.
async function fixture(){
    const {createServer}=await import('node:http');
    const origin=process.argv.at(-1),token='local-fixture-'.repeat(3);
    let count=0;
    const server=createServer((req,res)=>{
        if(req.headers.origin!==origin||req.url!=='/v1/responses')return res.writeHead(403).end();
        res.setHeader('Access-Control-Allow-Origin',origin);
        res.setHeader('Access-Control-Allow-Methods','POST,OPTIONS');
        res.setHeader('Access-Control-Allow-Headers','Content-Type,X-I-Local-Token');
        if(req.method==='OPTIONS')return res.writeHead(204).end();
        if(req.headers['x-i-local-token']!==token||++count>Number(process.env.FIXTURE_LIMIT))return res.writeHead(403).end();
        req.resume();
        const output=count===2?[
            {name:'write',arguments:JSON.stringify({path:'artifact.json',content:'{"total":42,"currency":"USD"}'})},
            {name:'runtime_status',arguments:'{}'},
        ].map(tool=>({...tool,type:'function_call',id:'fc_'+tool.name,call_id:'call_'+tool.name,status:'completed'}))
            :[{type:'message',role:'assistant',id:'msg_'+count,status:'completed',content:[{type:'output_text',text:'Done.',annotations:[]}]}];
        const response={id:'resp_'+count,object:'response',status:'completed',output,
            usage:{input_tokens:100,input_tokens_details:{cached_tokens:25},output_tokens:5}};
        res.writeHead(200,{'Content-Type':'text/event-stream'});
        const send=event=>res.write('data: '+JSON.stringify(event)+'\n\n');
        send({type:'response.created',response:{...response,output:[],status:'in_progress'}});
        output.forEach((item,output_index)=>{
            const initial=item.type==='function_call'?{...item,arguments:''}:{...item,content:[]};
            send({type:'response.output_item.added',item:{...initial,status:'in_progress'},output_index});
            if(item.type==='function_call'){
                send({type:'response.function_call_arguments.delta',item_id:item.id,output_index,delta:item.arguments});
            }else{
                send({type:'response.content_part.added',item_id:item.id,output_index,content_index:0,part:{type:'output_text',text:'',annotations:[]}});
                send({type:'response.output_text.delta',item_id:item.id,output_index,content_index:0,delta:item.content[0].text});
            }
            send({type:'response.output_item.done',item,output_index});
        });
        send({type:'response.completed',response});
        res.end();
    });
    server.listen(0,'127.0.0.1',()=>{
        const url='http://127.0.0.1:'+server.address().port;
        console.log('#connection-plugin='+Buffer.from(JSON.stringify({url,token})).toString('base64url'));
    });
}

for(const limit of [1,3])test('isolated Web evaluator confirms cache-adjusted pricing at limit '+limit,{skip:process.platform==='win32'},async t=>{
    const root=await mkdtemp(join(tmpdir(),'i-web-meter-'));
    t.after(()=>rm(root,{recursive:true,force:true}));
    const binary=join(root,'helper.mjs');
    await writeFile(binary,'#!/usr/bin/env node\n('+fixture.toString()+')();\n',{mode:0o700});
    const {stdout}=await promisify(execFile)(process.execPath,
        ['scripts/eval_web_harness.mjs',...limit===1?['--expect-limit-stop']:[],binary,String(limit),'gpt-6.2-sol'],
        {env:{...process.env,TMPDIR:root,FIXTURE_LIMIT:String(limit)},timeout:60000}).catch(async error=>{
            if(error.stdout?.startsWith('Evidence: ')){
                const report=JSON.parse(await readFile(error.stdout.trim().slice('Evidence: '.length),'utf8'));
                t.diagnostic(JSON.stringify(report.runs.map(({error,verification,forwarded})=>({error,verification,forwarded}))));
            }
            throw error;
        });
    const report=JSON.parse(await readFile(stdout.trim().slice('Evidence: '.length),'utf8'));
    assert.equal(report.passed,true);
    assert.equal(report.summary.observed_requests,limit);
    assert.deepEqual(report.runs[0].verification,limit===1?[false]:[false,true]);
    assert.equal(report.summary.cache_hit_ratio,.25);
    assert.ok(Math.abs(report.summary.total_api_equivalent_usd-limit*202.5/1e6)<1e-12);
    assert.ok(Math.abs(report.summary.total_cache_read_discount_usd-limit*47.5/1e6)<1e-12);
    assert.equal(readBrowserUsage(report.runs[0].usage,2),null);
    assert.equal(readBrowserUsage(null,1),null);
});
