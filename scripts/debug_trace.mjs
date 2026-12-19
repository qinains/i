// Stream a /debug record trace without printing prompts, tool arguments or answers.
import { createReadStream } from 'node:fs';
import { createInterface } from 'node:readline';

const file = process.argv[2];
const input = file && file !== '-' ? createReadStream(file) : process.stdin;
const lines = createInterface({input, crlfDelay: Infinity});
const valid = n => Number.isFinite(n) && n >= 0;
const count = n => Number.isSafeInteger(n) && n >= 0;
const totals = {turns:0, failedTurns:0, attempts:0, responses:0, tools:0, failedTools:0,
  reductions:0, pairedInput:0, cachedInput:0, pairedResponses:0, reportedResponses:0,
  pricedTurns:0, partialOrUnknownTurns:0, knownReferenceUSD:null, missingBodies:0};
let previous, line = 0;
const print = data => console.log(JSON.stringify(data));
for await (const text of lines) {
  line++;
  let row;
  try { row=JSON.parse(text); }
  catch { throw Error('Invalid or incomplete trace at line '+line); }
  const {sequence, turn, request, stage, raw_body:raw} = row;
  const b = row.body ?? {};
  const event = {sequence,turn,request,stage,time_ms:row.time_ms};
  if(row.raw_omitted) totals.missingBodies++;
  if(stage==='wire.request') {
    totals.attempts++;
    const bytes=typeof raw==='string'?Buffer.from(raw):null;
    let prefix=null;
    if(previous && bytes){
      prefix=0;
      while(prefix<bytes.length && bytes[prefix]===previous[prefix]) prefix++;
    }
    previous=bytes;
    let parts;
    if(bytes){
      try {
        const data=JSON.parse(raw);
        parts=Object.fromEntries(['system','instructions','messages','input','contents','tools','reasoning']
          .filter(key=>Object.hasOwn(data,key)).map(key=>[key,Buffer.byteLength(JSON.stringify(data[key]))]));
      } catch { /* Non-JSON payload: byte comparison only. */ }
    }
    print({...event,bytes:bytes?.length??row.raw_omitted,commonPrefixBytes:prefix,componentBytes:parts});
  } else if(stage==='wire.response'){
    totals.responses++;
    print({...event,status:b.status,bytes:b.bytes});
  } else if(stage==='tool.result'||stage==='tool.verification'){
    totals.tools++;
    if(b.failed) totals.failedTools++;
    print({...event,name:b.name,elapsed_ms:b.elapsed_ms,failed:b.failed,output_bytes:b.output_bytes});
  } else if(stage==='metrics.compaction'){
    if(['fold','summary'].includes(b.event) && b.after<b.before) totals.reductions++;
    print({...event,event:b.event,before:b.before,after:b.after,released:b.released,summary_cost_usd:b.summary_cost_usd});
  } else if(stage==='metrics.usage'){
    print({...event,tokens:b.tokens,usage:b.usage,reference_usd:b.reference_usd});
  } else if(stage==='metrics.turn'){
    totals.turns++;
    if(b.failed) totals.failedTurns++;
    const c=b.cache??{};
    if(count(b.responses)) totals.reportedResponses+=b.responses;
    if(count(c.input_tokens)&&count(c.cached_input_tokens)&&c.cached_input_tokens<=c.input_tokens
      &&count(c.paired_responses)&&count(b.responses)&&c.paired_responses<=b.responses
      &&(c.paired_responses>0)===(c.input_tokens>0)){
      totals.pairedInput+=c.input_tokens;
      totals.cachedInput+=c.cached_input_tokens;
      totals.pairedResponses+=c.paired_responses;
    }
    // Turn totals already include summaries and discounts. Never add per-request cost twice.
    if(valid(b.reference_usd)) totals.knownReferenceUSD=(totals.knownReferenceUSD??0)+b.reference_usd;
    if(valid(b.reference_usd)&&b.unpriced===0) totals.pricedTurns++;
    else totals.partialOrUnknownTurns++;
    print({...event,model:b.model,requests:b.requests,cache:c,reference_usd:b.reference_usd,unpriced:b.unpriced});
  }
}
print({stage:'summary',...totals,cacheHitPercent:totals.pairedInput?100*totals.cachedInput/totals.pairedInput:null});
