import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {copyFileSync, linkSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import test from 'node:test';
import {fileURLToPath} from 'node:url';
import {summarize} from './fleet_quality.mjs';

function lane(n, input = null, output = null, estimated_usd = null) {
    return {requests:n, responses:n, priced_responses:n, estimated_usd,
        input:{tokens:input,reported_responses:n}, output:{tokens:output,reported_responses:n}};
}

function report() {
    return {
        version:1, status:'completed', timing:{elapsed_ms:12.5}, agent:{},
        delivery:{status:'verified',verification:'passed',cost_source:'local_estimate',estimated_usd:0.00002},
        usage:{responses:3, input:{tokens:75,reported_responses:3}, output:{tokens:5,reported_responses:3},
            resources:{estimated_usd:0.00002, requests:3, priced_responses:3, unpriced_requests:0,
                model:lane(1,35,1,0.00001), summary:lane(0), cache_refresh:lane(0),
                delegate:{...lane(2,40,4,0.00001), pending:0, reserved_micros:0}}}
    };
}

test('failed work, rejected work, review and repair count once; only verified completion earns credit', () => {
    const [repaired, failed, blocked, unverified, refused, passed] = Array.from({length:6}, report);
    failed.status = 'failed';
    blocked.delivery.status = 'blocked';
    unverified.delivery.verification = 'not_run';
    refused.delivery.verification = 'failed';
    repaired.agent.review_findings = {corroborated:1,not_observed:2,duplicate:1,unverified:0,detail:'private'};
    failed.agent.review_findings = {corroborated:0,not_observed:1,duplicate:0,unverified:3};
    assert.deepEqual(summarize([repaired,failed,blocked,unverified,refused,passed]), {
        attempts:6, unidentifiedAttempts:6, accepted:2, requests:18, children:12, unknownCosts:0, findingReports:2,
        findings:{corroborated:1,not_observed:3,duplicate:1,unverified:3},
        perAccepted:{input:225,output:15,micros:60,ms:37.5}
    });
});

test('attempt identity rejects copies and conflicts without guessing from content', () => {
    const row = {...report(),attempt_id:'a'.repeat(32)};
    row.agent.review_findings = {corroborated:1,not_observed:0,duplicate:0,unverified:0};
    const failed = {...report(),status:'failed',attempt_id:'b'.repeat(32)};
    failed.delivery.status = 'failed';
    failed.delivery.verification = 'failed';
    for (const duplicate of [structuredClone(row),{...failed,attempt_id:row.attempt_id}]) {
        assert.throws(() => summarize([row,failed,duplicate]), /duplicate/);
    }
    for (const attempt_id of [null,42,'','A'.repeat(32),'a'.repeat(31),'a'.repeat(33)]) {
        assert.throws(() => summarize([{...row,attempt_id}]), /invalid/);
    }
    const second = {...row,attempt_id:'0'.repeat(32)};
    const both = summarize([row,failed,second]);
    assert.equal(both.accepted,2);
    assert.equal(both.perAccepted.micros,30);
    assert.equal(both.findings.corroborated,2);
    assert.equal(both.unidentifiedAttempts,0);
    const mixed = summarize([row,report(),report()]);
    assert.equal(mixed.accepted,3);
    assert.equal(mixed.unidentifiedAttempts,2);
});

test('all four lanes reconcile to the task totals; counts and actual holds must be complete', () => {
    const all = report();
    const meter = all.usage.resources;
    meter.summary = lane(1,10,1,0.000003);
    meter.cache_refresh = lane(1,5,0,0.000002);
    meter.model = lane(1,20,0,0.000005);
    meter.requests = meter.priced_responses = all.usage.responses = 5;
    all.usage.input.reported_responses = all.usage.output.reported_responses = 5;
    assert.deepEqual(summarize([all]).perAccepted,{input:75,output:5,micros:20,ms:12.5});
    for (const change of [
        r => r.delegate.requests = 6,
        r => r.model.requests--,
        r => r.summary.responses--,
        r => r.cache_refresh.responses++,
        r => { r.model.responses++; r.delegate.responses--; },
        r => { r.model.requests += 0.5; r.delegate.requests -= 0.5; },
        r => delete r.summary,
        r => delete r.delegate.reserved_micros,
        r => r.delegate.reserved_micros = 10
    ]) {
        const row = structuredClone(all);
        change(row.usage.resources);
        const result = summarize([row,report()]);
        assert.equal(result.unknownCosts,1);
        assert.deepEqual(result.perAccepted,{input:null,output:null,micros:null,ms:12.5});
    }
    meter.delegate.requests = 6;
    assert.equal(summarize([all]).children,null);
});

test('inconsistent lane pricing and token counts invalidate only the affected measures', () => {
    const row = report();
    const r = row.usage.resources;
    r.delegate.priced_responses--;
    assert.deepEqual(summarize([row]).perAccepted,{input:75,output:5,micros:null,ms:12.5});
    r.delegate.priced_responses++;
    r.delegate.estimated_usd = null;
    assert.equal(summarize([row]).perAccepted.micros,null);
    r.delegate.estimated_usd = 0.00001;
    r.model.input.tokens--;
    assert.deepEqual(summarize([row]).perAccepted,{input:null,output:5,micros:20,ms:12.5});
    r.model.input.tokens++;
    r.delegate.output.reported_responses--;
    assert.deepEqual(summarize([row]).perAccepted,{input:75,output:null,micros:20,ms:12.5});
});

test('reconcile costs across lanes without rejecting floating point addition order', () => {
    const row = report(), r = row.usage.resources;
    r.delegate.estimated_usd = 0.1;
    r.model.estimated_usd = 0.2;
    r.estimated_usd = row.delivery.estimated_usd = 0.3;
    assert.equal(summarize([row]).perAccepted.micros,300000);
    r.model.estimated_usd = 0.199999;
    assert.equal(summarize([row]).perAccepted.micros,null);
    r.model.estimated_usd = 0.2;
    r.summary.estimated_usd = 0.01;
    assert.equal(summarize([row]).unknownCosts,1);
});

test('partial or pending receipts cannot dilute estimates; missing tokens stay unknown independently', () => {
    for (const change of [
        r => r.delivery.status = 'unknown',
        r => r.delivery.cost_source = 'unknown',
        r => r.delivery.estimated_usd = 0,
        r => r.usage.resources.estimated_usd = r.delivery.estimated_usd = null,
        r => r.usage.resources.delegate.pending = 1,
        r => r.usage.responses--,
        r => r.usage.resources.unpriced_requests++,
        r => r.usage.resources.priced_responses--,
        r => delete r.usage.resources.delegate
    ]) {
        const row = report();
        change(row);
        const result = summarize([row,report()]);
        assert.equal(result.unknownCosts,1);
        assert.equal(result.perAccepted.micros,null);
    }
    const row = report();
    row.usage.input.reported_responses--;
    delete row.timing;
    assert.deepEqual(summarize([row,report()]).perAccepted,{input:null,output:5,micros:20,ms:null});
    delete row.usage;
    const result = summarize([row,report()]);
    assert.equal(result.children,null);
    assert.equal(result.requests,null);
    assert.deepEqual(result.perAccepted,{input:null,output:null,micros:null,ms:null});
});

test('unknowns differ from explicitly measured zero; no division by zero or rounding per attempt', () => {
    const row = report();
    assert.equal(summarize([row]).findings.duplicate,null);
    row.agent.review_findings = {corroborated:0,not_observed:0,duplicate:0,unverified:0};
    const r = row.usage.resources;
    r.model.estimated_usd = r.delegate.estimated_usd = 0;
    r.estimated_usd = row.delivery.estimated_usd = 0;
    assert.equal(summarize([row]).findings.duplicate,0);
    assert.equal(summarize([row]).perAccepted.micros,0);
    r.model.estimated_usd = r.estimated_usd = row.delivery.estimated_usd = 0.0000004;
    assert.equal(summarize([row,structuredClone(row)]).perAccepted.micros,0.5);
    row.status = 'failed';
    assert.deepEqual(summarize([row]).perAccepted,{input:null,output:null,micros:null,ms:null});
    assert.equal(summarize([]).accepted,0);
    assert.throws(() => summarize(null));
    for (const bad of [null,{version:2},{version:1,status:'invalid'}]) assert.throws(() => summarize([bad]));
});

test('CLI reads only named files and rejects duplicate files, malformed reports and empty input privately', t => {
    const root = mkdtempSync(join(tmpdir(),'fleet-quality-'));
    t.after(() => rmSync(root,{recursive:true,force:true}));
    const script = fileURLToPath(new URL('./fleet_quality.mjs',import.meta.url));
    const run = (...paths) => spawnSync(process.execPath,[script,...paths],{cwd:root,encoding:'utf8'});
    const row = {...report(),model:'private-model'};
    writeFileSync(join(root,'private-file'),JSON.stringify(row));
    linkSync(join(root,'private-file'),join(root,'private-alias'));
    row.attempt_id = 'e'.repeat(32);
    writeFileSync(join(root,'private-id'),JSON.stringify(row));
    copyFileSync(join(root,'private-id'),join(root,'private-copy'));
    writeFileSync(join(root,'private-bad'),'{private-content');
    const result = run('private-file');
    assert.equal(result.status,0);
    assert.deepEqual(JSON.parse(result.stdout),summarize([report()]));
    for (const args of [[],['private-file','private-file'],['private-file','private-alias'],
        ['private-id','private-copy'],['private-bad'],['private-missing'],['.']]) {
        const failure = run(...args);
        assert.equal(failure.status,1);
        assert.equal(failure.stdout,'');
        assert.doesNotMatch(failure.stderr,/private/);
    }
});
