import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

function report(events) {
  const result=spawnSync(process.execPath,[fileURLToPath(new URL('./debug_trace.mjs',import.meta.url))],{
    input:events.map(event=>JSON.stringify(event)).join('\n'),encoding:'utf8'
  });
  assert.equal(result.status,0,result.stderr);
  assert.ok(!result.stdout.includes('private fixture'));
  return result.stdout.trim().split('\n').map(line=>JSON.parse(line));
}

test('trace separates raw prefixes from token-weighted cache and avoids double counting',()=>{
  const request={stage:'wire.request',raw_body:'{"input":"private fixture"}'};
  const turn=(input,cached)=>({stage:'metrics.turn',body:{responses:1,reference_usd:0.25,unpriced:0,
    cache:{input_tokens:input,cached_input_tokens:cached,paired_responses:1}}});
  const events=report([request,request,{stage:'metrics.usage',body:{reference_usd:0.25}},
    {stage:'metrics.compaction',body:{event:'summary',before:100,after:40,summary_cost_usd:0.1}},
    turn(100,0),turn(900,900)]);
  assert.equal(events[1].commonPrefixBytes,request.raw_body.length);
  const summary=events.at(-1);
  assert.equal(summary.cacheHitPercent,90);
  assert.equal(summary.knownReferenceUSD,0.5);
  assert.equal(summary.reductions,1);
  assert.equal(summary.attempts,2);
});

test('absent observations are not zero cost or zero hits',()=>{
  const summary=report([{stage:'metrics.turn',body:{}}]).at(-1);
  assert.equal(summary.cacheHitPercent,null);
  assert.equal(summary.knownReferenceUSD,null);
  assert.equal(summary.partialOrUnknownTurns,1);
});
