import http from 'node:http';
import {readFile} from 'node:fs/promises';
import path from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {inventory} from '../../../../scripts/pwa_inventory.mjs';
import {createRelayServer} from '../../../../server/relay.mjs';
const root = fileURLToPath(new URL('../', import.meta.url));
const overrides = new Map();
if (process.env.I_TEST_WEB_PACKAGE) {
    const pkg = pathToFileURL(path.resolve(process.env.I_TEST_WEB_PACKAGE)+path.sep);
    const {precache,lazy} = JSON.parse(await readFile(path.join(root,'assets.json'),'utf8'));
    const build = await inventory(pathToFileURL(root),pkg,
        precache.map(a=>a.url).filter(url=>!url.startsWith('pkg/')),new Set(lazy.map(a=>a.url)));
    overrides.set('/service-worker.js',build.worker);
    overrides.set('/assets.json',build.manifest);
}
const call = (name, args, id) => ({choices: [{finish_reason: 'tool_calls', message: {role: 'assistant', content: null,
    tool_calls: [{id, type: 'function', function: {name, arguments: JSON.stringify(args)}}]}}]});
const final = content => ({choices: [{finish_reason: 'stop', message: {role: 'assistant', content}}]});
let releaseStream;
let pwaRevision = '', missingAsset = false;
const relays = new Map();
function anthropicResponse(body) {
    const text=body.messages.filter(message=>message.role==='user').flatMap(message=>message.content).filter(block=>block.type==='text').map(block=>block.text).at(-1) ?? '';
    const results=body.messages.flatMap(message=>message.content).filter(block=>block.type==='tool_result');
    let content,stop_reason='end_turn';
    if(text==='ANTHROPIC_MAKE' && !results.length || text==='ANTHROPIC_TRUNCATE' || text==='ANTHROPIC_BAD_BATCH') {
        content=[{type:'thinking',thinking:'private reasoning',signature:'fixture-signature'}, {type:'tool_use',id:'anthropic_write',name:'write',input:{path:'anthropic.txt',content:'native messages\n'}}];stop_reason='tool_use';
        if(text==='ANTHROPIC_BAD_BATCH')content.push({type:'tool_use',id:'forbidden',name:'shell',input:{command:'touch forbidden'}});
    } else content=[{type:'text',text:results.length?'Anthropic done.':'Anthropic connected.'}];
    return {id:'msg_fixture',type:'message',role:'assistant',model:'fixture',content,stop_reason,stop_sequence:null,usage:{input_tokens:1,output_tokens:2}};
}
function sendAnthropic(res,body) {
    const result=anthropicResponse(body);
    if(!body.stream){res.writeHead(200,{'content-type':'application/json'});res.end(JSON.stringify(result));return;}
    res.writeHead(200,{'content-type':'text/event-stream'});
    const send=(type,rest={})=>res.write(`event: ${type}\ndata: ${JSON.stringify({type,...rest})}\n\n`);
    send('message_start',{message:{...result,content:[],stop_reason:null,usage:{input_tokens:1,output_tokens:0}}});
    for(const [index,block] of result.content.entries()) {
        const start=block.type==='tool_use'?{...block,input:{}}:block.type==='thinking'?{...block,thinking:'',signature:''}:{...block,text:''};
        send('content_block_start',{index,content_block:start});
        if(block.type==='tool_use')send('content_block_delta',{index,delta:{type:'input_json_delta',partial_json:JSON.stringify(block.input)}});
        else if(block.type==='thinking') {
            send('content_block_delta',{index,delta:{type:'thinking_delta',thinking:block.thinking}});
            send('content_block_delta',{index,delta:{type:'signature_delta',signature:block.signature}});
        } else send('content_block_delta',{index,delta:{type:'text_delta',text:block.text}});
        send('content_block_stop',{index});
    }
    const truncate=JSON.stringify(body.messages).includes('ANTHROPIC_TRUNCATE');
    if(!truncate){send('message_delta',{delta:{stop_reason:result.stop_reason,stop_sequence:null},usage:{output_tokens:2}});send('message_stop');}
    res.end();
}
http.createServer(async (req, res) => {
    if (req.url === '/api/chat/completions') {
        if (!/^127\.0\.0\.1:\d+$/u.test(req.headers.host ?? '')) {res.writeHead(403); res.end(); return;}
        const origin = `http://${req.headers.host}`;
        if (!relays.has(origin)) relays.set(origin,await createRelayServer({token:'fixture-relay-token-'.repeat(3),origin,endpoints:['https://api.example/v1/chat/completions','https://api.example/v1/messages'],
            lookup:async () => [{address:'8.8.8.8',family:4}],connect:(url,options,callback) => http.request(`http://127.0.0.1:4174${url.pathname}`,{...options,lookup:undefined},callback)}));
        relays.get(origin).emit('request',req,res); return;
    }
    if (/^http:\/\/127\.0\.0\.1:\d+$/u.test(req.headers.origin ?? '')) {
        res.setHeader('access-control-allow-origin',req.headers.origin);
        res.setHeader('access-control-allow-methods','POST, OPTIONS');
        res.setHeader('access-control-allow-headers','authorization, content-type, x-api-key, anthropic-version, anthropic-dangerous-direct-browser-access');
    }
    if (req.method === 'OPTIONS') {res.writeHead(204); res.end(); return;}
    if (req.url?.startsWith('/test-pwa-state')) {
        const url = new URL(req.url,'http://localhost'); pwaRevision = url.searchParams.get('version') ?? ''; missingAsset = url.searchParams.get('missing') === '1'; res.end('ok'); return;
    }
    if (req.url === '/release-stream') {releaseStream?.(); res.end('released'); return;}
    if(req.url==='/mock/v1/messages') {
        let raw='';for await(const chunk of req)raw+=chunk;
        const body=JSON.parse(raw);
        if(req.headers.authorization || req.headers['x-api-key']!=='TEST_ANTHROPIC_KEY' || req.headers['anthropic-version']!=='2023-06-01' || req.headers['anthropic-dangerous-direct-browser-access']!=='true' || !Array.isArray(body.system) || body.tools && !body.tools.every(tool=>tool.input_schema && !tool.function)) {
            res.writeHead(400);res.end('invalid native Anthropic request');return;
        }
        sendAnthropic(res,body);return;
    }
    if (req.url === '/mock/v1/chat/completions') {
        let raw = ''; for await (const chunk of req) raw += chunk;
        const body = JSON.parse(raw);
        const task = body.messages.findLast(m => m.role === 'user')?.content ?? '';
        const last = body.messages.at(-1);
        if (task === 'STREAM') {
            res.writeHead(200,{'content-type':'text/event-stream'});
            res.write('data: {"choices":[{"index":0,"delta":{"content":"First visible"},"finish_reason":null}]}\n\n');
            await new Promise(resolve => {releaseStream = resolve; res.once('close',resolve);}); releaseStream = null;
            res.end('data: {"choices":[{"index":0,"delta":{"content":" then done"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'); return;
        }
        let result;
        if (task === 'WAIT') { await new Promise(resolve => setTimeout(resolve, 3000)); result = call('write', {path:'late.txt',content:'late'}, 'late'); }
        else if (last.role === 'tool' && last.content.startsWith('ERROR')) result = final('Tool refused as expected.');
        else if (task === 'SHELL' && last.role === 'user') result = call('shell', {command:'touch escape'}, 'shell');
        else if (task === 'TRUNCATE') {
            result = call('write', {path:'bad.txt',content:'bad'}, 'bad'); result.choices[0].finish_reason = 'length';
        } else if (last.role === 'user') result = call('write', {path:'nested/结果.txt',content:'hello\n'}, 'write');
        else if (last.tool_call_id === 'write') result = call('edit', {path:'nested/结果.txt',edits:[{old:'hello',new:'world'}]}, 'edit');
        else if (last.tool_call_id === 'edit') result = call('download', {}, 'download');
        else result = final('All done. ZIP ready.');
        if (body.stream) {
            res.writeHead(200,{'content-type':'text/event-stream'});
            const choice = result.choices[0];
            const delta = {...choice.message};
            if (delta.tool_calls) delta.tool_calls = delta.tool_calls.map((tool,index) => ({...tool,index}));
            res.write(`data: ${JSON.stringify({choices:[{index:0,delta,finish_reason:null}]})}\n\n`);
            res.end(`data: ${JSON.stringify({choices:[{index:0,delta:{},finish_reason:choice.finish_reason}]})}\n\ndata: [DONE]\n\n`);
        } else {res.writeHead(200, {'content-type':'application/json'}); res.end(JSON.stringify(result));}
        return;
    }
    try {
        let requested = decodeURIComponent(new URL(req.url, 'http://localhost').pathname);
        if (requested.startsWith('/sub/')) requested = requested.slice(4);
        if (missingAsset && requested === '/icons/icon-512.png') throw new Error('fixture missing asset');
        const override = requested.startsWith('/pkg/') && process.env.I_TEST_WEB_PACKAGE;
        const base = override ? path.resolve(override) + path.sep : root;
        if (override) requested = requested.slice(4);
        const file = path.resolve(base, `.${requested === '/' ? '/index.html' : requested}`);
        if (!file.startsWith(base)) throw new Error('invalid path');
        const types = {'.html':'text/html','.js':'text/javascript','.css':'text/css','.wasm':'application/wasm','.webmanifest':'application/manifest+json','.svg':'image/svg+xml','.png':'image/png','.json':'application/json'};
        let bytes = overrides.get(requested) ?? await readFile(file);
        if (requested === '/service-worker.js' && pwaRevision) bytes = Buffer.from(bytes.toString().replace(/"version":"[a-f0-9]+"/u,`"version":"fixture-${pwaRevision}"`));
        res.writeHead(200, {'content-type':types[path.extname(file)] ?? 'application/octet-stream'}); res.end(bytes);
    } catch { res.writeHead(404); res.end('Not found'); }
}).listen(4173, '127.0.0.1');
http.createServer(async (req,res) => {
    if (req.method === 'OPTIONS') {res.writeHead(401); res.end(); return;}
    let raw = ''; for await (const chunk of req) raw += chunk;
    if(req.url==='/v1/messages') {
        if(req.headers.authorization || req.headers['x-api-key']!=='TEST_ANTHROPIC_KEY' || req.headers['anthropic-version']!=='2023-06-01' || req.headers['anthropic-dangerous-direct-browser-access']) {res.writeHead(400);res.end('invalid native Anthropic relay request');return;}
        sendAnthropic(res,JSON.parse(raw));return;
    }
    if (req.headers.authorization === 'Bearer RETURN_401') {res.writeHead(401,{'content-type':'application/json'}); res.end('{"error":"unauthorized"}'); return;}
    if (raw && JSON.parse(raw).stream) {
        res.writeHead(200,{'content-type':'text/event-stream'});
        res.write('data: {"choices":[{"index":0,"delta":{"content":"Relay first"},"finish_reason":null}]}\n\n');
        await new Promise(resolve => {releaseStream = resolve; res.once('close',resolve);}); releaseStream = null;
        res.end('data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n');
    } else {res.writeHead(200,{'content-type':'application/json'}); res.end(JSON.stringify(final('no CORS')));}
}).listen(4174,'127.0.0.1');
