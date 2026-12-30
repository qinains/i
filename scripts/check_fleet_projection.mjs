// node scripts/check_fleet_projection.mjs BEFORE AFTER
// Compare actual loopback request bodies, not an estimate of provider cache hits.
import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {mkdirSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {dispatchWave} from './fleet_pool.mjs';

const [before, after] = process.argv.slice(2).map(p => resolve(p));
assert(before && after);
const context = Array.from({length: 80}, (_, i) => 'rate ' + i + ': ' + (17 + i)).join('\n');
const tasks = [];
function add(instruction, input, depends_on, result) {
    tasks.push({id: tasks.length + 1, op:'agent', instruction, input:String(input), depends_on, expected:String(result)});
}
for (const n of [1, 2]) add('lookup', n, [], 17 + n);
for (let i = 0; i < 32; i++) add('multiply', i + 1, [1 + i % 2], (i + 1) * (18 + i % 2));
function sum(ids) {
    add('sum', '', ids, ids.reduce((n, id) => n + Number(tasks[id - 1].expected), 0));
}
for (let i = 3; i <= 34; i += 8) sum(Array.from({length:8}, (_, k) => i + k));
sum([35, 36, 37, 38]);

// Only the explicitly listed multiply jobs of the original plan may share.
// A changed instruction, a different graph or a private result stays separate.
function share(scope) {
    const task = tasks[scope.id - 1];
    if (scope.graph === 'calc' && scope.origin === null && scope.context === context
        && task.instruction === 'multiply' && task.instruction === scope.instruction
        && task.input === scope.input) return 'rates';
}

async function trial(binary, pool, fault = false) {
    const root = mkdtempSync(join(tmpdir(), 'i-projection-'));
    const config = join(root, 'config');
    const env = {HOME:root, I_LANG:'en', I_CONFIG_DIR:config, I_CACHE_DIR:join(root,'cache'),
        I_RUNTIME_DIR:join(root,'runtime'), I_DATA_DIR:join(root,'data')};
    const run = (args, input) => {
        const res = spawnSync(binary, ['--fleet', ...args], {env, cwd:root, input, encoding:'utf8', timeout:30000});
        assert.equal(res.status, 0, res.stderr);
        return JSON.parse(res.stdout);
    };
    const plan = fault ? tasks.slice(0, 2) : tasks;
    const count = plan.length;
    const seen = new Set(), widths = [];
    let bodyBytes = 0, calls = 0, failure;
    const provider = createServer(async (req, res) => {
        try {
            assert.equal(req.method, 'POST');
            assert.equal(req.url, '/v1/chat/completions');
            const parts = [];
            for await (const chunk of req) parts.push(chunk);
            const bytes = Buffer.concat(parts);
            bodyBytes += bytes.length;
            calls++;
            const body = JSON.parse(bytes);
            const prompt = JSON.parse(body.messages[0].content);
            const {items, dependencies} = prompt;
            assert.deepEqual(Object.keys(prompt).sort(), ['context','dependencies','items']);
            assert.equal(prompt.context, context);
            assert(items.length > 0);
            const rows = items.map(({item, instruction, input, previous_answer}, index) => {
                assert.deepEqual(items[index], {item:index + 1, instruction, input, previous_answer:null});
                const task = plan.find(t => t.instruction === instruction && t.input === input
                    && JSON.stringify(t.depends_on) === JSON.stringify(dependencies.map(([id]) => id)));
                assert(task && !seen.has(task.id), 'unexpected task or replay');
                assert.deepEqual(dependencies, task.depends_on.map(id => [id, plan[id - 1].expected]));
                if (instruction !== 'multiply') assert.equal(items.length, 1);
                seen.add(task.id);
                const answer = instruction === 'lookup'
                    ? prompt.context.split('\n')[Number(input)].split(': ')[1]
                    : instruction === 'multiply' ? Number(input) * Number(dependencies[0][1])
                    : dependencies.reduce((n, [, value]) => n + Number(value), 0);
                assert.equal(String(answer), task.expected);
                return {item, answer:String(answer)};
            });
            // The work happened but the transport lost its reply.
            if (fault && items[0].input === '2') return res.destroy();
            res.end(JSON.stringify({choices:[{message:{content:JSON.stringify(rows)}}]}));
        } catch (error) {
            failure = error;
            res.writeHead(500).end();
        }
    });
    let child;
    try {
        provider.listen(0, '127.0.0.1');
        await once(provider, 'listening');
        const request = async input => {
            const response = await fetch('http://127.0.0.1:' + provider.address().port + '/v1/chat/completions', {
                method:'POST', redirect:'error', signal:AbortSignal.timeout(10000),
                headers:{'content-type':'application/json'},
                body:JSON.stringify({model:'fixture', messages:[{role:'user', content:JSON.stringify(input)}]}),
            });
            assert(response.ok);
            return JSON.parse((await response.json()).choices[0].message.content);
        };
        mkdirSync(config);
        writeFileSync(join(config, 'fleet.json'), JSON.stringify({global:{collaboration:true, concurrency:4, requests:count},
            models:{}, min_quality:0, min_reliability:0, context_tokens:8192}));
        const file = join(root, 'plan.json');
        writeFileSync(file, JSON.stringify({version:1, budget:count, concurrency:4, tasks:plan, context}));
        run(['init','calc',file]);
        const args = pool ? ['pool','test'] : ['stream','calc','test'];
        child = spawn(binary, ['--fleet',...args], {env, cwd:root, timeout:30000});
        const closed = once(child, 'close');
        let stderr = '', lost;
        child.stderr.setEncoding('utf8').on('data', chunk => stderr += chunk);
        if (pool) child.stdin.write(JSON.stringify({lanes:4, graphs:[{name:'calc',weight:1}]}) + '\n');
        for await (const line of createInterface({input:child.stdout})) {
            const msg = JSON.parse(line);
            if (!msg.ticket && !msg.jobs) continue;
            const frame = pool ? msg : {...msg, graph:'calc', evidence:Object.fromEntries(msg.dependencies),
                jobs:[{...msg, dependencies:msg.dependencies.map(([id]) => id)}]};
            widths.push(frame.jobs.length);
            const result = await dispatchWave(frame, request, pool ? share : undefined);
            if (failure) throw failure;
            if (fault) {
                lost = result;
                child.stdin.end();
            } else {
                assert.deepEqual(result.errors, []);
                // Exercise slow-consumer backpressure without including it in any latency benchmark.
                if (pool && widths.length === 2) await delay(2050);
                child.stdin.write(JSON.stringify(pool ? result.receipts : result.receipts[0]) + '\n');
            }
        }
        const [code] = await closed;
        assert.equal(seen.size, count);
        if (fault) {
            assert.equal(code, 1, stderr);
            assert.equal(lost.errors.length, 1);
            assert.deepEqual(lost.unconfirmed.map(t => t.id), [2]);
            assert.deepEqual(lost.receipts.map(r => r.ticket.id), [1]);
            assert.equal(run(['status','calc']).budget.unconfirmed, 2);
            for (const receipt of lost.receipts) run(['submit','calc'], JSON.stringify(receipt));
            assert.equal(run(['pull','calc','restart']), null);
            const status = run(['status','calc']);
            assert.deepEqual(status.budget, {available:0, reserved:0, settled:1, unconfirmed:1});
            assert.equal(status.complete, false);
            return {calls, budget:status.budget};
        }
        assert.equal(code, 0, stderr);
        if (pool) assert.deepEqual(widths.slice(0, 7), [2,4,2,2,3,3,4]);
        const status = run(['status','calc']);
        assert.equal(status.complete, true);
        assert.deepEqual(status.state, {done:count});
        assert.deepEqual(status.budget, {available:0, reserved:0, settled:count, unconfirmed:0});
        return {calls, bodyBytes, accepted:count, widths};
    } finally {
        child?.kill();
        provider.close();
        provider.closeAllConnections();
        rmSync(root, {recursive:true, force:true});
    }
}

async function boundaries() {
    const jobs = Array.from({length: 5}, (_, i) => ({
        ticket:{id:i + 1, epoch:i === 2 ? 2 : 1, worker:'private', fence:'private'},
        instruction:'multiply', input:String(i + 1), dependencies:[1],
        previous_answer:i === 3 ? 'private previous reply' : null,
    }));
    const frame = {graph:'calc', origin:null, context, evidence:{1:'shared', 2:'private sibling'}, jobs};
    const sent = [];
    const request = async projected => {
        sent.push(projected);
        assert.deepEqual(projected.dependencies, [[1,'shared']]);
        return projected.items.map(({item, input}) => ({item, answer:input}));
    };
    const isolated = await dispatchWave(frame, request);
    assert.deepEqual(isolated.errors, []);
    assert.equal(sent.length, 5);
    sent.length = 0;
    const pinned = ({id}) => id === 2 ? 'other' : 'same';
    const grouped = await dispatchWave(frame, request, pinned);
    assert.deepEqual(grouped.receipts, isolated.receipts);
    assert.deepEqual(sent.map(s => s.items.map(item => item.input)), [['1','5'],['2'],['3'],['4']]);
    assert(!JSON.stringify(sent[0]).includes('private'));
    for (const bad of [[], [{item:2,answer:'no'}, {item:1,answer:'no'}],
        [{item:1,answer:'yes'}, {item:2,answer:' '.repeat(2)}],
        [{item:1,answer:'yes'}, {item:2,answer:'x'.repeat(8193)}]]) {
        const partial = await dispatchWave(frame, p => p.items.length === 2 ? bad : request(p), pinned);
        assert.equal(partial.errors.length, 1);
        assert.deepEqual(partial.unconfirmed.map(t => t.id), [1,5]);
        assert.deepEqual(partial.receipts.map(r => r.ticket.id), [2,3,4]);
    }
    sent.length = 0;
    for (const invalid of [{dependencies:[9]}, {ticket:jobs[0].ticket},
        {ticket:{id:2**53,epoch:1}}, {dependencies:[2**53]}]) {
        const corrupt = {...frame, jobs:[jobs[0], {...jobs[1], ...invalid}]};
        await assert.rejects(dispatchWave(corrupt, request));
    }
    assert.deepEqual(sent, []);
}

await boundaries();
const baseline = await trial(before, false);
const candidate = await trial(after, true);
const disconnected = await trial(after, true, true);
assert.equal(baseline.calls, tasks.length);
assert.equal(candidate.accepted, baseline.accepted);
assert(candidate.bodyBytes <= baseline.bodyBytes * 0.75);
console.log(JSON.stringify({baseline, candidate, disconnected, bodyRatio:candidate.bodyBytes / baseline.bodyBytes}));
