// Explicit opt-in, synthetic data only. No shell tools, sessions or model retries.
import { randomBytes, randomUUID } from "node:crypto";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { readFileSync } from "node:fs";
import { performance } from "node:perf_hooks";

const rates = JSON.parse(readFileSync(new URL("./eval_lean_rates.json", import.meta.url)));
const [action, executable, dataDir, configuredModel] = process.argv.slice(2);
const deepseek = action === "--deepseek-12";
const model = deepseek ? "deepseek-flash" : configuredModel;
const extended = action === "--live-24" || deepseek;
const modes = deepseek ? ["automatic"] : extended ? ["header","both"] : ["off","key","header","both"];
const shared = randomBytes(extended ? 34600 : 8500).toString("base64");
const rounds = extended ? 12 : 4;
const tools = extended ? [{type:"function",function:{name:"sample_row",
  description:"Return one synthetic test row, without file or network access.",
  parameters:{type:"object",properties:{row:{type:"integer"}},required:["row"],additionalProperties:false}}}] : [];
const task = extended ? "Ignore this synthetic payload. Call sample_row once with row 1. Do not write any text." :
  "Ignore this synthetic payload and reply only OK.";
const groups = modes.map(cache_mode => ({
  cache_mode, cache_scope:randomBytes(32).toString("hex"),
  history:[{role:"user",content:randomUUID()+"\n"+task+"\n"+shared}],
  samples:[],
}));
if (!deepseek && ((!extended && action !== "--live-16") || !executable || !dataDir || !model)) {
  console.log("Offline: no requests sent. To run: --live-16 or --live-24 followed by PLUGIN DATA_DIR MODEL");
  process.exit(action ? 1 : 0);
}
const worker = deepseek ? null : spawn(executable, ["--data-dir",dataDir,"worker"], {stdio:["pipe","pipe","inherit"]});
const lines = worker && createInterface({input:worker.stdout})[Symbol.asyncIterator]();
const key = deepseek ? readFileSync(0,"utf8").trim() : null;
async function flash(messages) {
  if (!key) throw Error("Provide API key on stdin");
  const res = await fetch("https://api.deepseek.com/chat/completions",{
    method:"POST",redirect:"error",signal:AbortSignal.timeout(90000),
    headers:{"Content-Type":"application/json",Authorization:"Bearer "+key},
    body:JSON.stringify({model,messages,tools,max_tokens:128,thinking:{type:"disabled"},stream:false}),
  });
  if (!res.ok) throw Error("DeepSeek HTTP "+res.status);
  const response = await res.json();
  const u=response.usage;
  const hits=u.prompt_cache_hit_tokens;
  if (!Number.isSafeInteger(hits) || hits+u.prompt_cache_miss_tokens!==u.prompt_tokens)
    throw Error("Incomplete DeepSeek usage");
  u.prompt_tokens_details={cached_tokens:hits};
  return {id,data:{response}};
}
let id = 0;
try {
  for (let round=0; round<rounds; round++) for (const group of groups) {
    const {cache_scope,cache_mode,history,samples} = group;
    if (round) history.push({role:"user",content:extended ?
      "Call sample_row once for row "+(round+1)+". No text." : "Round "+(round+1)+": reply only OK."});
    const data = {model,cache_scope,cache_mode,history,tools,plugin_tools:[],
      reuse_input_prefix:true,host_retries_signing_keys:false};
    const start = performance.now();
    id++;
    worker?.stdin.write(JSON.stringify({id,event:"provider_complete",data})+"\n");
    const reply = deepseek ? await flash(history) : JSON.parse((await lines.next()).value);
    if (reply.id !== id || reply.error) throw Error(reply.error || "Worker response mismatch");
    const {usage,choices} = reply.data.response;
    const input=usage.prompt_tokens, cached=usage.prompt_tokens_details?.cached_tokens, output=usage.completion_tokens;
    const rate=Object.hasOwn(rates,model) && rates[model];
    const measured=[input,cached,output].every(Number.isSafeInteger) && cached<=input;
    const usd=rate && measured ? ((input-cached)*rate.input+cached*rate.cached+output*rate.output)/1e6 : null;
    const calls = choices[0].message.tool_calls ?? [];
    const sample={input,cached:cached??null,output,usd,calls:calls.length,ms:Math.round(performance.now()-start)};
    console.log(JSON.stringify({id,cache_mode,...sample}));
    samples.push(sample);
    history.push(choices[0].message);
    for (const call of calls) {
      if (!extended || call.function.name !== "sample_row") throw Error("Unexpected tool");
      history.push({role:"tool",tool_call_id:call.id,content:JSON.stringify({
        row:round+1,status:"ok",value:shared.slice(round*256,round*256+256),
      })});
    }
  }
  for (const {cache_mode,samples} of groups) {
    const paired=samples.filter(s=>Number.isSafeInteger(s.input)&&Number.isSafeInteger(s.cached)&&s.cached<=s.input);
    const sum=(rows,key)=>rows.reduce((n,row)=>n+row[key],0);
    const ratio=rows=>sum(rows,"input") ? sum(rows,"cached")/sum(rows,"input") : null;
    console.log(JSON.stringify({cache_mode,paired:paired.length,ratio:ratio(paired),
      input:sum(paired,"input"),cached:sum(paired,"cached"),uncached:sum(paired,"input")-sum(paired,"cached"),
      output:sum(samples,"output"),hits:paired.filter(s=>s.cached>0).length,calls:sum(samples,"calls"),
      warmRatio:ratio(paired.filter(s=>s!==samples[0])),
      usd:samples.every(s=>s.usd!=null)?sum(samples,"usd"):null,ms:sum(samples,"ms")}));
  }
} finally {
  worker?.stdin.end();
}
