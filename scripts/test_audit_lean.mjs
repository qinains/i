import test from 'node:test';
import assert from 'node:assert/strict';
import {auditResults} from './audit_lean.mjs';

const row=(request,body_bytes,kind='model',stage='chatgpt_worker_http_body')=>({
    request,kind,stage,data:{body_bytes,section_json_bytes_delta:{tool_output:-20,PRIVATE_FIELD:123}},
});

function audit(http,host=[]){
    const empty={tokens:null,reported_responses:0};
    const report={version:1,model:'fixture',status:'failed',usage:{responses:0,input:empty,cached_input:empty,
        output:empty,cache_hit:{paired_responses:0},resources:{requests:8,priced_responses:0}},
        timing:{request_composition:{http_body_samples:http,host_projection_samples:host}}};
    return auditResults({results:[{model:'fixture',profile:'a',task:'case'}]},()=>report).groups[0];
}

test('body delta is signed and cannot bridge summary, source change or missing request',()=>{
    const stage='host_before_plugin';
    const result=audit([row(1,180),row(2,100),row(3,120,'summary'),row(4,240),row(6,140),row(8,160)],
        [row(5,140,'model',stage)]);
    const delta=result.request_body_stages.chatgpt_worker_http_body.body_bytes_delta;
    assert.equal(delta.samples,1);
    assert.equal(delta.median,-80);
    assert.equal(delta.section_medians.tool_output,-20);
    assert.equal(delta.section_medians.image,null);
    assert.equal(result.request_body_stages[stage].body_bytes_delta.median,null);
    assert.deepEqual(result.http_body_coverage,{samples:6,requests:8});
    assert.doesNotMatch(JSON.stringify(result),/PRIVATE_FIELD/);
});

test('old reports can measure zero growth without inventing section measurements',()=>{
    const second=row(2,140);
    delete second.data.section_json_bytes_delta;
    const {body_bytes_delta:delta}=audit([row(1,140),second]).request_body_stages.chatgpt_worker_http_body;
    assert.equal(delta.samples,1);
    assert.equal(delta.median,0);
    assert.equal(delta.section_medians.tool_output,null);
});

test('three-way audit distinguishes missing reports, missing evidence and zero paged outputs',()=>{
    const arms=['lean','script','script-preview'];
    const results=arms.map(profile=>({model:'fixture',task:'case',repeat:1,profile,status:'completed',correct:true,
        evidence:{sql_calls:0,references:0}}));
    results[1].evidence={sql_calls:1,sql_result:true,references:1};
    results[2].status='connection_error';
    results[2].correct=null;
    const report={arms,tasks:['case'],scheduled_runs:3,results};
    const {comparison,by_task}=auditResults(report,()=>null);
    assert.deepEqual(comparison,by_task.case);
    const {groups,pairs}=comparison;
    assert.equal(groups.lean.observed_runs,1);
    assert.equal(groups.lean.paged_runs,0);
    assert.equal(groups.lean.total_api_equivalent_usd,null);
    assert.equal(groups.script.paged_runs,1);
    assert.equal(groups.script.sql_result_runs,1);
    assert.equal(groups['script-preview'].observed_runs,0);
    assert.equal(pairs.lean_vs_script.decision.reason,'incomplete_cost');
    assert.equal(pairs['script_vs_script-preview'].decision.reason,'run_error');
    assert.equal(pairs['lean_vs_script-preview'].paired.observed,1);
    results.pop();
    assert.equal(auditResults(report,()=>null).comparison.pairs['lean_vs_script-preview'].decision.reason,
        'incomplete_or_duplicate_pairs');
});
