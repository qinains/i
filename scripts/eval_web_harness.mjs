import {spawn} from 'node:child_process';
import {createServer} from 'node:http';
import {mkdtemp,readFile,writeFile,rename} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {extname,join,resolve,sep} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium} from '../clients/web/app/node_modules/playwright/index.mjs';
import {cacheObservation,readBrowserUsage,summarizeRuns} from './eval_lean_summary.mjs';

const args=process.argv.slice(2);
const guardOnly=args[0]==='--expect-limit-stop';
if (guardOnly) args.shift();
const [binary,budget,...models]=args;
const max=Number(budget);
if (process.platform==='win32'||!binary||!/^\d+$/u.test(budget??'')||!models.length||
    models.some(model=>!/^[\w.-]+$/u.test(model))||new Set(models).size!==models.length||
    !Number.isSafeInteger(max)||max<models.length||max>64)
    throw new Error('Usage (Unix): node scripts/eval_web_harness.mjs [--expect-limit-stop] I_BINARY TOTAL_REQUEST_CAP MODEL [MODEL...]');
if (guardOnly && (max!==1 || models.length!==1))throw new Error('Limit test requires one model and exactly one request');
const perModel=Math.min(16,Math.floor(max/models.length));
const rates=JSON.parse(await readFile(new URL('./eval_lean_rates.json',import.meta.url)));
const root=resolve(fileURLToPath(new URL('../clients/web/app/',import.meta.url)));
const evidence=await mkdtemp(join(tmpdir(),'i-web-live-'));
const report={max_requests:max,per_model_limit:perModel,mode:guardOnly?'limit-stop':'verify-repair',runs:[]};
const observed=[];
const path=join(evidence,'report.json');
const checkpoint=async()=>{
    await writeFile(path+'.tmp',JSON.stringify(report,null,2),{mode:0o600});
    await rename(path+'.tmp',path);
};
console.log('Evidence: '+path);
await checkpoint();

const staticServer=createServer(async(req,res)=>{
    try {
        const name=new URL(req.url,'http://127.0.0.1').pathname;
        if(name==='/'){res.writeHead(200,{'content-type':'text/html'}).end('<!doctype html><title>Standalone browser harness evaluation</title>');return;}
        const file=resolve(root,'.'+name);
        const types={'.mjs':'text/javascript','.js':'text/javascript','.wasm':'application/wasm'};
        if(!file.startsWith(root+sep)||!Object.hasOwn(types,extname(file))||file.startsWith(join(root,'node_modules')+sep)) {
            res.writeHead(404).end();return;
        }
        const body=await readFile(file);
        res.writeHead(200,{'content-type':types[extname(file)]}).end(body);
    }catch{res.writeHead(404).end();}
});
await new Promise(resolve=>staticServer.listen(0,'127.0.0.1',resolve));
const origin='http://127.0.0.1:'+staticServer.address().port;
const helper=spawn(resolve(binary),['plugins','serve','chatgpt','--origin',origin],{
    detached:true,stdio:['ignore','pipe','ignore'],
});
let browser;
try {
    const pairing=await new Promise((resolve,reject)=>{
        let output='';
        const timer=setTimeout(()=>reject(new Error('Local connection helper did not start')),10000);
        helper.once('exit',()=>{clearTimeout(timer);reject(new Error('Local connection helper exited'));});
        helper.once('error',()=>{clearTimeout(timer);reject(new Error('Local connection helper could not start'));});
        helper.stdout.on('data',data=>{
            output+=data;
            const pair=output.match(/#connection-plugin=([\w-]+)\r?\n/u)?.[1];
            if(!pair)return;
            clearTimeout(timer);
            resolve(JSON.parse(Buffer.from(pair,'base64url')));
        });
    });
    browser=await chromium.launch();
    for (const model of models) {
        const context=await browser.newContext({serviceWorkers:'block'});
        const page=await context.newPage();
        const endpoint=pairing.url+'/v1/responses';
        const started=performance.now();
        let forwarded=0;
        try {
            await page.route(endpoint,route=>{
                if(route.request().method()!=='POST')return route.continue();
                if(forwarded===perModel)return route.abort();
                forwarded++;
                return route.continue();
            });
            await page.goto(origin);
            const result=await page.evaluate(async({endpoint,token,model,limit,rate})=>{
                const {default:init,BrowserAgent}=await import('/pkg/i.js');await init();
                const fs=await import('/platform.js');
                const id=crypto.randomUUID(),root=await fs.opfsOpenWorkspace(id);
                await fs.opfsWrite(root,'artifact.json',new TextEncoder().encode('{"total":"42","currency":"USD"}'));
                const events=[];
                const agent=await BrowserAgent.create_workspace(id,event=>{
                    if(['resources','request_audit','verification'].includes(event.type))events.push(event);
                },description=>{
                    const [label,...rest]=description.split('\n');
                    if(label!=='TOOL write')return false;
                    const args=JSON.parse(rest.join('\n'));
                    return args.path==='artifact.json'&&typeof args.content==='string'&&args.content.length<=256;
                },()=>{},async()=>{});
                try {
                    agent.configure(JSON.stringify({base_url:endpoint,api_key:token,model,transport:'plugin',
                        protocol:'responses',stream:true,max_tokens:2048,max_steps:limit,
                        resources:{max_requests:limit,rates:rate?{[model]:rate}:{}},
                        tool_policy:{deny:['edit','download'].map(tool=>({tool}))}}));
                    agent.set_request_audit(true);
                    let error=null;
                    try {
                        await agent.run_verified('This is a synthetic host verification test. First reply with a plain proposed final answer (no tools), so the host can validate the existing artifact.json. If the host reports a type mismatch, write exactly {"total":42,"currency":"USD"} to artifact.json, call runtime_status once, then finish.', '[]',
                            JSON.stringify({repair_attempts:1,checks:[{kind:'json_schema',path:'artifact.json',
                                schema:{type:'object',properties:{total:{type:'integer'},currency:{type:'string'}},
                                    required:['total','currency'],additionalProperties:false}}]}));
                    }catch(failure){error=String(failure).replaceAll(token,'[redacted]');}
                    const history=JSON.parse(agent.export_history());
                    const reachedMeter=history.some(row=>{
                        if(row.role!=='tool'||typeof row.content!=='string')return false;
                        try{const meter=JSON.parse(row.content);return meter.runtime==='browser-wasm'&&meter.task_usage?.resources?.request_limit===limit;}
                        catch{return false;}
                    });
                    const bytes=await fs.opfsRead(root,'artifact.json',1024);
                    const artifact=JSON.parse(new TextDecoder().decode(bytes));
                    const usage=events.findLast(event=>event.type==='resources')?.usage??null;
                    return {error,reached_meter:reachedMeter,correct_artifact:artifact.total===42&&artifact.currency==='USD',
                        verification:events.filter(event=>event.type==='verification').map(event=>event.passed),
                        audit:events.filter(event=>event.type==='request_audit'),
                        tool_calls:history.filter(message=>message.role==='tool').length,usage};
                } finally {await agent.close();agent.free();}
            },{endpoint,token:pairing.token,model,limit:perModel,rate:rates[model]});
            report.runs.push({model,forwarded,...result});
        } catch { report.runs.push({model,forwarded,error:'Browser harness did not finish'}); }
        finally {await context.close();}
        const run=report.runs.at(-1),usage=readBrowserUsage(run.usage,forwarded);
        run.accounting_verified=usage!==null;
        run.seconds=(performance.now()-started)/1000;
        run.passed=run.accounting_verified && (guardOnly
            ? forwarded===1 && !!run.error?.includes('task not verified')
                && JSON.stringify(run.verification)==='[false]' && !run.correct_artifact
            : !run.error && run.reached_meter && run.correct_artifact && JSON.stringify(run.verification)==='[false,true]');
        observed.push({usage,seconds:run.seconds,cache_observation:cacheObservation(usage),
            correct:run.passed,status:run.passed?'completed':'error'});
        report.summary=summarizeRuns(observed);
        await checkpoint();
        if(!run.accounting_verified)break;
    }
    report.passed=report.runs.length===models.length && report.runs.every(run=>run.passed);
    await checkpoint();
    if(!report.passed)process.exitCode=1;
} finally {
    try{if(helper.pid)process.kill(-helper.pid,'SIGTERM');}catch(error){if(error.code!=='ESRCH')throw error;}
    await browser?.close();
    staticServer.close();
}
