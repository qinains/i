// node scripts/check_fleet_quality.mjs BEFORE AFTER [pairs] [--serial]
// Same simulated provider, user criteria and file operations on both binaries.
import assert from 'node:assert/strict';
import {join} from 'node:path';
import {after, before, calls, execute, fixture, message, read, readJSON, tool, write} from './harness_fixture.mjs';
import {summarize} from './fleet_quality.mjs';

const pairs = Number(process.argv[4] ?? 2);
assert(Number.isInteger(pairs) && pairs > 0 && pairs <= 10);
const serial = process.argv[5] === '--serial';
assert(process.argv.length <= 5 || (serial && process.argv.length === 6));
const cases = ['clean','repair','repeat','failure'];
const schema = (body,name) => body.tools.find(t => t.function.name === name)?.function.parameters;
function available(instruction) {
    const [a,b] = instruction.split(',').map(Number);
    return String(a-b);
}

async function sequence(binary) {
    return fixture(async (s, session) => {
        write(join(s.options.env.I_CONFIG_DIR,'fleet.json'), {
            global:{collaboration:true,delegate:true,requests:20,micros:2000000,concurrency:serial ? 1 : 4},
            models:{},min_quality:0,min_reliability:0,context_tokens:8192,
            analysis:{overhead_ms:1500}
        });
        const reports = [], rows = [];
        for (const [turn,kind] of cases.entries()) {
            // The request cap is per assignment. Keep the real CLI session,
            // workspace, mock server and all cumulative token counters.
            s.requests = 0;
            const start = {micros:s.micros,input:s.input,output:s.output};
            const id = kind + '-';
            const source = id+'stock.csv', target = id+'available.csv';
            const stock = Array.from({length:6},(_,i) => [21+i*3+turn,i+2]);
            const raw = stock.map(row => row.join(',')+'\n').join('');
            const expected = stock.map(([onHand,held],i) => (i+1)+','+(onHand-held)+'\n').join('');
            write(join(s.root,source),raw);
            const verify = join(s.root,id+'verify.json');
            const repair = kind === 'repair', fail = kind === 'failure';
            write(verify,{repair_attempts:Number(repair),checks:[
                {kind:'file_contains',path:target,text:expected},
                {kind:'file_exists',path:target}
            ]});
            let workers = 0, reviews = 0, extra = 0, fixes = 0;
            let proposal, correct;
            s.answer = body => {
                if (!body.tools?.length) {
                    const input = JSON.parse(body.messages[1].content);
                    assert.equal(body.messages.length,2);
                    if (input.items) {
                        workers++;
                        return message(input.items.map(({task,instruction}) =>
                            task+': '+available(instruction)).join('\n'));
                    }
                    if (input.task === 'Review availability') {
                        reviews++;
                        const view = JSON.parse(input.context);
                        const mismatch = view.csv !== view.checks[0];
                        // Include a duplicate, a non-reproduced prediction and prose.
                        const risks = mismatch ? ['check:1','check:1','check:2','audit scope'] : ['check:2','audit scope'];
                        return message(JSON.stringify({conclusion:'inspect',evidence:[target],risks,remaining:[]}));
                    }
                    if (serial) {
                        workers++;
                        assert.match(input.task,/^\d+,\d+$/);
                        return message(available(input.task));
                    }
                    extra++;
                    assert.match(input.task,/^Recalculate [12]$/);
                    const n = Number(input.task.at(-1));
                    const [a,b] = input.context.split('\n')[n-1].split(',').map(Number);
                    return message(n+','+(a-b));
                }
                const got = name => tool(body,id+name+'0');
                const call = (name,label,args) => calls(name,id+label,args);
                if (!schema(body,'write')) return call('tools','load',{names:['write']});
                if (!got('page')) return call('read','page',{files:[{path:source}]});
                const offer = schema(body,'fleet_delegate');
                assert(offer, 'the mandatory review must stay available');
                const page = JSON.parse(got('page')).results[0].content.replace(/^\d+: /gm,'');
                assert.equal(page,raw);
                const tasks = page.trim().split('\n');
                if (!got('work')) {
                    return call('fleet_delegate','work',{related:!serial,tasks,
                        context:'Return available stock = on hand minus held. Each input is a CSV pair.'});
                }
                if (serial) {
                    assert(offer.required.includes('review'));
                    // On a refusal, compute in the parent from the actual read, not the test oracle.
                    const values = got('work').includes('No parallel capacity')
                        ? tasks.map(available) : JSON.parse(got('work')).results.map(row => row.answer);
                    correct = values.map((v,i) => (i+1)+','+v+'\n').join('');
                } else {
                    const answers = JSON.parse(got('work')).results.flatMap(row => row.answers);
                    correct = answers.map(a => a.task+','+a.answer+'\n').join('');
                }
                assert.equal(correct,expected);
                if (!offer.required.includes('review') && !got('extra')) {
                    return call('fleet_delegate','extra',{tasks:['Recalculate 1','Recalculate 2'],context:raw});
                }
                if (got('extra')) {
                    const answers = JSON.parse(got('extra')).results.map(r => r.answer);
                    assert.deepEqual(answers,correct.split('\n').slice(0,2));
                }
                proposal = repair || fail ? correct.replace(/^1,\d+/,'1,0') : correct;
                if (!got('save')) return call('write','save',{path:target,content:proposal});
                if (!got('review')) {
                    assert.equal(read(join(s.root,target)),proposal);
                    return call('fleet_delegate','review',{review:true,tasks:['Review availability'],
                        context:JSON.stringify({csv:proposal,checks:[expected,'file exists']})});
                }
                assert.equal(JSON.parse(got('review')).results[0].review.conclusion,'inspect');
                if (repair && body.messages.at(-1).content.includes('Check 1:')) {
                    fixes++;
                    return call('write','fix',{path:target,content:correct});
                }
                return message('done');
            };
            const path = join(s.root,id+'report.json');
            const args = [...s.args,'--session',session,'--agent-mode','auto','--verify',verify,
                '--task-report',path,'Reconcile inventory across modules from '+source+' into '+target+'. Review before finishing.'];
            const run = execute(binary,args,s.options);
            if (fail) await assert.rejects(run,e => e.code === 1 && e.stderr.includes('verification failed'));
            else assert.equal((await run).stdout.trim(),'done');
            assert.equal(reviews,1);
            assert.equal(fixes,Number(repair));
            assert.equal(read(join(s.root,source)),raw);
            assert.equal(read(join(s.root,target)) === expected,!fail);
            const report = readJSON(path);
            const r = report.usage.resources;
            assert.equal(report.delivery.status,fail ? 'failed' : 'verified');
            assert.equal(r.requests,s.requests);
            assert.equal(r.delegate.requests,workers+reviews+extra);
            assert.equal(r.delegate.pending,0);
            assert.equal(r.priced_responses,s.requests);
            assert.equal(Math.round(r.estimated_usd*1e6),s.micros-start.micros);
            assert.equal(report.usage.input.tokens,s.input-start.input);
            assert.equal(report.usage.output.tokens,s.output-start.output);
            reports.push(report);
            rows.push({kind,workers,extra,reviews,fixes,delivery:report.delivery.status,
                requests:s.requests,input:s.input-start.input,output:s.output-start.output,
                micros:s.micros-start.micros,route:report.agent.route?.reason,
                findings:report.agent.review_findings});
        }
        return {summary:summarize(reports),rows};
    });
}

for (let pair = 0; pair < pairs; pair++) {
    const runs = [];
    for (const i of [pair%2,1-pair%2]) runs[i] = await sequence([before,after][i]);
    const [base,candidate] = runs;
    console.log(JSON.stringify({pair,base,candidate}));
    assert.equal(base.summary.accepted,3);
    assert.equal(candidate.summary.accepted,base.summary.accepted);
    assert.equal(candidate.summary.findingReports,4);
    assert.deepEqual(candidate.summary.findings,{corroborated:2,not_observed:4,duplicate:2,unverified:4});
    if (serial) {
        assert(base.rows.every(row => row.workers === 6 && row.extra === 0));
        assert.equal(candidate.summary.unidentifiedAttempts,0);
        assert.deepEqual(candidate.summary.findings,base.summary.findings);
    } else {
        assert(base.rows.every(row => row.extra === 2));
    }
    for (const row of candidate.rows) {
        assert.equal(row.extra,0);
        assert.equal(row.workers,serial ? 0 : 2);
        const reason = serial ? 'serial_capacity' : 'no_overlap';
        assert.equal(row.route,row.kind === 'repair' ? 'verifier_repair' : reason);
        const miss = Number(['failure','repair'].includes(row.kind));
        assert.deepEqual(row.findings,{corroborated:miss,not_observed:1,duplicate:miss,unverified:1});
    }
    for (const key of ['input','micros']) {
        const a = base.summary.perAccepted[key], b = candidate.summary.perAccepted[key];
        assert(Number.isFinite(a) && Number.isFinite(b) && b < a,'missing measurement or no saving: '+key);
    }
}
