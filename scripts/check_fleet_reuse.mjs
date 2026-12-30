// node scripts/check_fleet_reuse.mjs BEFORE AFTER [pairs]
// One assignment spans two CLI processes. Include the first review and all
// rejected assignments in the numerator, not just successful cache hits.
import assert from 'node:assert/strict';
import {join} from 'node:path';
import {after, before, calls, execute, fixture, message, readJSON, tool, write} from './harness_fixture.mjs';

const pairs = Number(process.argv[4] ?? 3);
assert(Number.isSafeInteger(pairs) && pairs > 0 && pairs <= 25);
const file = 'rates.txt';
const source = 'base=74\nfee=5\n' + 'not for the reviewer\n'.repeat(60);
const request = {tasks:['Check the total'],review:true,evidence:[{path:file,start_line:1,end_line:2}]};
const advice = {conclusion:'79', evidence:['rates.txt:1-2'], risks:[], remaining:[]};

async function trial(binary, kind) {
    return fixture(async (s, session, report) => {
        write(join(s.options.env.I_CONFIG_DIR,'fleet.json'), {
            global:{collaboration:true,delegate:true,requests:12,micros:2000000,concurrency:2},
            models:{},min_quality:0,min_reliability:0,context_tokens:8192
        });
        write(join(s.root,file),source);
        let graph, children = 0, reads = 0, elapsed = 0, accepted = false;
        for (const phase of ['first','again']) {
            const resume = phase === 'again';
            const start = {requests:s.requests, micros:s.micros, children};
            s.answer = body => {
                if (!body.tools?.length) {
                    children++;
                    assert(!resume && children === 1);
                    const input = JSON.parse(body.messages[1].content);
                    const context = JSON.parse(input.context);
                    assert.equal(context.untrusted_evidence[0].content,'1: base=74\n2: fee=5\n');
                    assert(!input.context.includes('not for the reviewer'));
                    return message(JSON.stringify(advice));
                }
                const schema = body.tools.find(t => t.function.name === 'fleet_delegate').function.parameters;
                const read = phase + 'Read';
                // Same simulated model for both binaries: follow each tool's advertised contract.
                if ((!resume || !schema.properties.reuse.description.includes('no new read')) && !tool(body,read+'0')) {
                    reads++;
                    return calls('read',read,{files:[{path:file}]});
                }
                const result = tool(body,phase+'0');
                if (!result) return calls('fleet_delegate',phase,resume ? {...request,reuse:graph} : request);
                if (resume && kind !== 'unchanged') {
                    assert.match(result,/no matching accepted result|Evidence unavailable/);
                    assert(!result.includes('"conclusion"'));
                    return message('withheld');
                }
                const receipt = JSON.parse(result);
                if (!resume) graph = receipt.fleet;
                assert.equal(receipt.fleet,graph);
                assert.deepEqual(receipt.results[0].review,advice);
                assert.equal(receipt.results[0].state,resume ? 'done' : 'review');
                return message(receipt.results[0].review.conclusion);
            };
            const path = report + phase;
            const begin = performance.now();
            const {stdout} = await execute(binary,[...s.args,'--agent-mode','fleet','--session',session,
                '--task-report',path, resume ? 'Recheck the previously reviewed total.' : 'Review the total.'],s.options);
            elapsed += performance.now() - begin;
            const task = readJSON(path);
            const usage = task.usage.resources;
            assert.equal(task.status,'completed');
            assert.equal(usage.requests,s.requests-start.requests);
            assert.equal(usage.priced_responses,usage.requests);
            assert.equal(usage.delegate.requests,children-start.children);
            assert.equal(usage.delegate.pending,0);
            assert.equal(Math.round(usage.estimated_usd*1e6),s.micros-start.micros);
            assert.equal(task.agent.reused ?? 0, Number(resume && kind === 'unchanged'));
            assert.equal(stdout.trim(),resume && kind !== 'unchanged' ? 'withheld' : '79');
            if (resume) accepted = stdout.trim() === '79' && task.agent.reused === 1;
            if (!resume && kind !== 'pending') {
                const review = await execute(binary,['--fleet','review',graph,'1','1','accept'],s.options);
                assert.equal(JSON.parse(review.stdout).complete,true);
                if (kind === 'changed') write(join(s.root,file),source+'outside range\n');
            }
        }
        assert.equal(children,1);
        return {kind,accepted:Number(accepted),reads,children,requests:s.requests,
            input:s.input,output:s.output,micros:s.micros,ms:elapsed};
    });
}

function summary(rows) {
    const sum = key => rows.reduce((a,row) => a+row[key],0);
    const accepted = sum('accepted');
    assert.equal(accepted,pairs);
    const perAccepted = Object.fromEntries(['input','output','micros','ms'].map(k => [k,sum(k)/accepted]));
    return {attempts:rows.length,accepted,requests:sum('requests'),children:sum('children'),reads:sum('reads'),perAccepted};
}

const rows = [[],[]];
for (let pair = 0; pair < pairs; pair++) {
    for (const index of [pair%2,1-pair%2]) {
        for (const kind of ['unchanged','changed','pending']) {
            rows[index].push(await trial([before,after][index],kind));
        }
    }
}
const [baseline,candidate] = rows.map(summary);
console.log(JSON.stringify({pairs,baseline,candidate,rows}));
assert.equal(candidate.accepted,baseline.accepted);
assert.equal(candidate.children,baseline.children);
assert.equal(candidate.reads,3*pairs);
assert(candidate.perAccepted.input < baseline.perAccepted.input);
assert(candidate.perAccepted.micros < baseline.perAccepted.micros);
