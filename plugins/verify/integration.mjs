import {test} from 'node:test';
import assert from 'node:assert/strict';
import {createServer} from 'node:http';
import {once} from 'node:events';
import {mkdtemp,writeFile,rm,symlink,mkdir} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {execFileSync,spawn} from 'node:child_process';

const binary=resolve(process.env.I_TEST_BINARY || '../../target/release/i');
test('real CLI: scoped search proxy and stateful browser via a synthetic provider',async t=>{
  const root=await mkdtemp(join(tmpdir(),'i-plugin-check-'));
  t.after(()=>rm(root,{recursive:true,force:true}));
  const cache=process.platform==='darwin'?'Library/Caches':'.cache';
  await mkdir(join(root,cache),{recursive:true});
  await symlink(process.env.PLAYWRIGHT_BROWSERS_PATH || join(process.env.HOME,cache,'ms-playwright'),join(root,cache,'ms-playwright'),'dir');
  const env={HOME:root,I_CONFIG_DIR:root,PATH:process.env.PATH,I_TEST_KEY:'fixture'};
  async function run(args,input=''){
    const child=spawn(binary,args,{cwd:root,env,timeout:25000});
    let out='',err='';
    child.stdout.on('data',b=>out+=b);
    child.stderr.on('data',b=>err+=b);
    child.stdin.end(input);
    const [code]=await once(child,'close');
    assert.equal(code,0,err);
    return out;
  }
  const requests=[],connects=[];
  const server=createServer(async(req,res)=>{
    if(req.method==='GET'){
      res.setHeader('content-type','text/html');
      return res.end('<button>Verify fixture</button>');
    }
    let body='';
    for await(const chunk of req) body+=chunk;
    requests.push(JSON.parse(body));
    const step=requests.length;
    const action=step===1?{optional_tools:true}:step===2?{action:'open'}:{action:'assert',text:'Verify fixture'};
    const message={role:'assistant',content:'done'};
    if(step<=3) Object.assign(message,{content:null,tool_calls:[{id:'call'+step,type:'function',
      function:{name:step===1?'runtime_status':'browser_verify',arguments:JSON.stringify(action)}}]});
    res.setHeader('content-type','application/json');
    res.end(JSON.stringify({choices:[{message,finish_reason:step<=3?'tool_calls':'stop'}]}));
  });
  server.on('connect',(req,socket)=>{connects.push(req.url);socket.end('HTTP/1.1 403 Forbidden\r\n\r\n');});
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  t.after(()=>server.close());
  const origin='http://127.0.0.1:'+server.address().port;
  await writeFile(join(root,'proxy.json'),JSON.stringify({search:origin}));
  const frame={id:1,event:'tool',workspace:root,data:{name:'web_search',arguments:{query:'fixture',source:'github'}}};
  await run(['--runtime','web'],JSON.stringify(frame)+'\n');
  assert.deepEqual(connects,['api.github.com:443']);
  const manifest=execFileSync(process.execPath,['manifest.mjs','--binary',binary,'--search','--origin',origin],{env});
  await writeFile(join(root,'verify.json'),manifest);
  const config=join(root,'config.json');
  await writeFile(config,JSON.stringify({protocol:'openai',base_url:origin,model:'fixture',
    api_key_env:'I_TEST_KEY',plugins:'verify.json',budget:{context_window:32768}}));
  await run(['--config',config,'--max-steps','4','--dangerously-skip-permissions','Verify the fixture']);
  assert.equal(requests.length,4);
  assert.match(requests[2].messages.filter(x=>x.role==='tool').at(-1).content,/Verify fixture/);
  for(const name of ['web_search','browser_verify']){
    assert.ok(!requests[0].tools.some(x=>x.function.name===name));
    assert.ok(requests[1].tools.some(x=>x.function.name===name));
  }
  const last=requests[3].messages.filter(x=>x.role==='tool').at(-1).content;
  assert.match(last,/visible.*Verify fixture/);
});
