// node scripts/check_harness_routing.mjs /path/to/before target/debug/i
// Both binaries see the same policy. No test branches on the executable path.
import assert from 'node:assert/strict';
import {join} from 'node:path';
import {after, before, calls, execute, fixture, latency, message, read, readJSON, tool, write} from './harness_fixture.mjs';

const schema = (body, name) => body.tools?.find(t => t.function.name === name)?.function.parameters;
const mark = 'Keep IDs unchanged. Decision: compare stable ranges, not timestamps.';

async function longSession(binary, workingSet, distinct = false) {
    return fixture(async (s, session, report) => {
        const paths = distinct ? Array.from({length:12},(_,i) => 'config'+i) : ['orders', 'accounts', 'events'];
        const length = distinct ? 10 : 48;
        for (const path of paths) write(join(s.root, path), Array.from({length}, (_,i) =>
            path + '.' + i + ': preserve identifiers during migration\n').join(''));
        const tools = ['edit', 'write', 'search', 'glob', 'list', 'context_history', 'runtime_status', 'read_tool_output'];
        let cold = false;
        s.answer = body => {
            const step = s.requests - 1;
            assert(body.messages.some(m => m.role === 'user' && m.content.includes(mark)));
            const names = schema(body, 'tools').properties.names.items.enum;
            assert(tools.every(t => names.includes(t)), names.join(','));
            if (workingSet && step === 0) return calls('tools','load',{names:tools});
            const index = step - Number(workingSet);
            if (workingSet && !index) assert(tools.every(t => schema(body,t)));
            if (index > 0) {
                const last = index - 1;
                const path = paths[last % paths.length];
                const current = JSON.parse(tool(body, 'r' + last + '0'));
                const base = current.results ? current : JSON.parse(tool(body,current.base_tool_call));
                assert.equal(base.results[0].path, path);
                assert(current.results || current.unchanged);
                assert.equal(base.results[0].content.replace(/^\d+: /gm,''), read(join(s.root,path)));
            }
            if (index < 12) return calls('read','r'+index,{files:[{path:paths[index%paths.length]}]});
            cold = !schema(body,'edit');
            return message('checked');
        };
        s.args[s.args.indexOf('--max-steps')+1] = '18';
        const args = [...s.args, '--session', session, '--agent-mode','auto'];
        const result = await execute(binary, [...args,'--task-report',report,mark], s.options);
        assert.equal(result.stdout.trim(),'checked');
        const usage = readJSON(report).usage.resources;
        assert.equal(usage.prefix_stats.body_bytes, s.bytes);
        assert.equal(usage.prefix_stats.section_json_bytes.tool_output, s.toolBytes);
        const metrics = {input:s.input, toolBytes:s.toolBytes, schemas:usage.prefix_stats.section_json_bytes.tool_schema, cold};
        if (workingSet) {
            let resumed = 0;
            s.answer = body => {
                assert(body.messages.some(m => m.content?.includes(mark)));
                assert(JSON.parse(tool(body,'r00')).results[0].content.includes(paths[0]+'.'+(length-1)));
                if (!resumed++) {
                    assert.equal(!schema(body,'edit'),cold);
                    assert(schema(body,'tools').properties.names.items.enum.includes('edit'));
                    return calls('tools','reload',{names:['edit']});
                }
                assert(schema(body,'edit').properties);
                return message('restored');
            };
            const resume = await execute(binary, [...args,'Show edit options; do not modify any files.'],s.options);
            assert.equal(resume.stdout.trim(),'restored');
            assert.equal(resumed,2);
        }
        return metrics;
    });
}

async function route(binary, name) {
    return fixture(async (s, session, report) => {
        const priced = name === 'overhead' || name === 'review' || name === 'stale';
        const retry = name === 'repair' || name === 'failure';
        const prompt = 'Compute across modules a=17+4, b=9+12. Write their sum to total.';
        const config = {global:{collaboration:true,delegate:true,requests:20,micros:2000000,concurrency:4},
            models:{},min_quality:0,min_reliability:0,context_tokens:8192,
            analysis:priced ? {task_ms:60000,overhead_ms:1500,micros_per_second:2000} : {}};
        write(join(s.options.env.I_CONFIG_DIR,'fleet.json'),config);
        const verify = join(s.root,'verify.json');
        write(verify,{repair_attempts:Number(name === 'repair'),checks:[{kind:'file_contains',path:'total',text:'42'}]});
        let children = 0, reviewed = 0, repair = false;
        s.answer = body => {
            if (!body.tools?.length) {
                children++;
                assert.equal(body.messages.length,2);
                const {task,context} = JSON.parse(body.messages[1].content);
                if (task === 'Check the proposed sum') {
                    reviewed++;
                    assert(context.includes('42'));
                    return message(JSON.stringify({conclusion:'Sum matches',evidence:['a+b'],risks:[],remaining:[]}));
                }
                assert.match(task,/^(Compute|Check) (a=17\+4|b=9\+12)$/);
                return message('21');
            }
            const offer = schema(body,'fleet_delegate');
            const batch = phase => calls('fleet_delegate', phase,{tasks:[phase+' a=17+4',phase+' b=9+12']});
            if (!schema(body,'write')) return calls('tools','load',{names:['write']});
            if (name === 'solo') {
                assert(!offer);
            } else {
                if (!tool(body,'Compute0')) {
                    assert(offer);
                    return batch('Compute');
                }
                const values = JSON.parse(tool(body,'Compute0')).results.map(row => Number(row.answer));
                assert.deepEqual(values,[21,21]);
                if (retry && !repair) {
                    if (!body.messages.at(-1).content.includes('Check 1:')) return message('first proposal');
                    repair = true;
                }
                // Follow the offered route. An independent check is required in
                // the review case even if optional parallel follow-ups stop.
                assert(offer);
                if (name === 'stale') {
                    if (!tool(body,'Check0')) return batch('Check');
                    assert.match(tool(body,'Check0'), /only independent review/);
                    return message('do not retry');
                }
                if (!offer.required.includes('review') && !tool(body,'Check0')) return batch('Check');
                if (tool(body,'Check0')) assert.equal(JSON.parse(tool(body,'Check0')).results.length,2);
                if (name === 'review') {
                    if (offer.required.includes('review')) {
                        assert.deepEqual(offer.properties.review.enum,[true]);
                        assert.equal(offer.properties.tasks.maxItems,1);
                        assert(!offer.properties.related && !offer.properties.proposal);
                    }
                    if (!tool(body,'review0')) return calls('fleet_delegate','review',
                        {review:true,tasks:['Check the proposed sum'],context:'a=17+4, b=9+12. Proposed sum: 42.'});
                    assert.equal(JSON.parse(tool(body,'review0')).results[0].review.conclusion,'Sum matches');
                }
            }
            if (!tool(body,'save0')) return calls('write','save',{path:'total',content:'42\n'});
            return message('done');
        };
        const mode = name === 'solo' ? 'solo' : 'auto';
        const args = [...s.args,'--session',session,'--task-report',report,'--verify',verify,'--agent-mode',mode,prompt];
        if (name === 'failure' || name === 'stale') {
            await assert.rejects(execute(binary,args,s.options), e => e.code === 1 && e.stderr.includes('verification failed'));
        } else {
            const {stdout,stderr} = await execute(binary,args,s.options);
            assert.equal(stdout.trim(),'done');
            assert.equal(read(join(s.root,'total')),'42\n');
            assert(stderr.includes('verification passed'));
        }
        assert.equal(repair,name === 'repair');
        assert.equal(reviewed,Number(name === 'review'));
        const task = readJSON(report);
        const usage = task.usage.resources;
        assert.equal(usage.requests,s.requests);
        assert.equal(usage.priced_responses,s.requests);
        assert.equal(usage.delegate.requests,children);
        assert.equal(usage.delegate.pending,0);
        assert.equal(Math.round(usage.estimated_usd*1e6),s.micros);
        const accepted = task.status === 'completed';
        assert.equal(accepted,!['failure','stale'].includes(name));
        return {name,accepted,children,reviewed,micros:s.micros,route:task.agent.route};
    });
}

const results = [];
for (const binary of [before,after]) {
    const evidence = await longSession(binary,false);
    const working = await longSession(binary,true);
    const distinct = await longSession(binary,true,true);
    const cases = [];
    for (const name of ['solo','overhead','repair','review','failure']) cases.push(await route(binary,name));
    const accepted = cases.filter(c => c.accepted).length;
    const perAcceptance = cases.reduce((n,c) => n + c.micros,0) / accepted;
    const result = {evidence,working,distinct,cases,accepted,perAcceptance};
    console.log(JSON.stringify(result));
    results.push(result);
}
const [base,candidate] = results;
for (const key of ['evidence','working','distinct']) assert(candidate[key].input <= 0.8*base[key].input,'long session input');
assert(candidate.working.cold && candidate.working.schemas < base.working.schemas);
assert.equal(candidate.distinct.toolBytes, base.distinct.toolBytes);
assert(candidate.distinct.cold && candidate.distinct.schemas < base.distinct.schemas);
assert.equal(candidate.accepted,base.accepted);
assert(candidate.perAcceptance <= 0.85*base.perAcceptance,'cost per acceptance');
assert.equal(candidate.cases[1].route.reason,'observed_overhead');
assert.equal(candidate.cases[2].route.reason,'verifier_repair');
assert.equal(candidate.cases[3].reviewed,1);
// Negative control, not a scored task: ignore the updated schema. The host
// must reject the stale batch before a single additional paid dispatch.
assert.equal((await route(after,'stale')).children,2);
// Instrumented binaries cannot supply comparable process timings.
if (process.env.LLVM_PROFILE_FILE) console.log('Latency not measured under LLVM instrumentation.');
else await latency(binary => fixture(async (s,session,report) => {
    s.answer = () => message('pong');
    const start = performance.now();
    const {stdout} = await execute(binary,[...s.args,'--session',session,'--task-report',report,'--agent-mode','auto','ping'],s.options);
    const ms = performance.now()-start;
    assert.equal(stdout.trim(),'pong');
    assert.equal(s.requests,1);
    return ms;
}));
