// node scripts/check_fleet_coding.mjs target/debug/i
// Exercise native read/edit, dispatch, verifier repair, Goal handoff and durable billing.
// The provider is a deterministic protocol fixture, not a model quality benchmark.
import assert from 'node:assert/strict';
import {execFile, spawn, spawnSync} from 'node:child_process';
import {randomUUID} from 'node:crypto';
import {once} from 'node:events';
import {existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {setTimeout as wait} from 'node:timers/promises';
import {promisify} from 'node:util';

const binary = resolve(process.argv[2] ?? 'target/debug/i');
const execute = promisify(execFile);
const read = path => readFileSync(path, 'utf8');
const readJSON = path => JSON.parse(read(path));
const write = (path, data) => {
    mkdirSync(dirname(path), {recursive: true});
    writeFileSync(path, typeof data === 'string' ? data : JSON.stringify(data));
};
const message = content => ({content});
function calls(name, id, ...args) {
    return {content: null, tool_calls: args.map((arg, index) => ({
        type: 'function', id: id + index, function: {name, arguments: JSON.stringify(arg)},
    }))};
}
const tool = (body, id) => body.messages.find(row => row.tool_call_id === id)?.content;
const tokens = obj => Math.ceil(Buffer.byteLength(JSON.stringify(obj)) / 4);

function serverFor(state) {
    return createServer(async (req, res) => {
        try {
            assert.equal(req.method, 'POST');
            assert.equal(req.url, '/v1/chat/completions');
            assert(++state.requests <= 20, 'unexpected retry loop');
            const parts = [];
            for await (const part of req) parts.push(part);
            const body = JSON.parse(Buffer.concat(parts));
            const reply = await state.answer(body);
            if (!reply) return res.destroy(); // Server received the request, but the reply is lost.
            const usage = {prompt_tokens: tokens(body), completion_tokens: tokens(reply), prompt_tokens_details: {cached_tokens: 0}};
            state.input += usage.prompt_tokens;
            state.output += usage.completion_tokens;
            const finish_reason = reply.tool_calls ? 'tool_calls' : 'stop';
            res.writeHead(200, {'Content-Type': 'application/json', Connection: 'close'});
            res.end(JSON.stringify({choices: [{finish_reason, message: {role: 'assistant', ...reply}}], usage}));
        } catch (error) {
            state.failure ??= error;
            res.writeHead(400, {Connection: 'close'}).end('{}');
        }
    });
}

const shared = 'export const key = value => String(value).trim().toLowerCase();\n';
const legacy = 'function key(value) {\n  const text = String(value).trim();\n  return text.toLowerCase();\n}';
const packages = ['orders', 'accounts', 'events', 'products', 'suppliers', 'reports'];
const cases = {
    chat: {prompt: 'Reply pong to ping.'},
    single: {
        prompt: 'Fix inclusive count in range.mjs.',
        files: {'range.mjs': 'export const count = (a,b) => b - a;\n'},
        edits: {'range.mjs': ['b - a', 'b - a + 1']},
        test: 'import {count} from "./range.mjs";\nassert.equal(count(4,4), 1); assert.equal(count(-2,4), 7);',
    },
    cross_module: {
        prompt: 'Independently review parser and invoice; repair fractional prices and quantity handling.',
        files: {
            'parser/price.mjs': 'export const cents = x => Math.round(Number(x));\n',
            'billing/total.mjs': 'import {cents} from "../parser/price.mjs";\nexport const total = (x,n) => cents(x) + n;\n',
        },
        edits: {
            'parser/price.mjs': ['Number(x)', 'Number(x) * 100'],
            'billing/total.mjs': ['cents(x) + n', 'cents(x) * n'],
        },
        test: 'import {total} from "./billing/total.mjs";\nassert.equal(total("1.25",3),375); assert.equal(total("3.01",0),0);',
        // Both modes submit the same incomplete first proposal. Only verifier feedback can unlock the fix.
        retry: 'billing/total.mjs',
    },
    refactor: {
        prompt: 'Migrate adapters across modules to the shared key helper, preserving all public APIs.',
        files: Object.fromEntries(packages.map(name => [name + '/api.mjs', legacy + '\n' +
            'export const id = value => "' + name + ':" + key(value);\n' +
            'export const matches = (left,right) => key(left) === key(right);\n' +
            'export const entries = values => values.map(id);\n'])),
        edits: Object.fromEntries(packages.map(name => [name + '/api.mjs', [legacy, 'import {key} from "../shared/key.mjs";']])),
        test: 'import {readFileSync} from "node:fs";\nfor(const name of ' + JSON.stringify(packages) + ') {\n' +
            ' const path = "./"+name+"/api.mjs"; const api = await import(path);\n' +
            ' assert.match(readFileSync(path,"utf8"), /shared\\/key\\.mjs/);\n' +
            ' assert.deepEqual(api.entries([" A ",0]),[name+":a",name+":0"]);\n' +
            ' assert.equal(api.matches(" Foo ","foo"),true); assert.equal(api.matches(1,2),false);\n}',
    },
    branches: {
        prompt: 'Review three components in parallel: clamp negative values, deduplicate tags, and trim names.',
        files: {
            'math/value.mjs': 'export const clamp = n => Math.min(n,0);\n',
            'index/tags.mjs': 'export const unique = tags => [...tags];\n',
            'ui/name.mjs': 'export const label = name => name.toUpperCase();\n',
        },
        edits: {
            'math/value.mjs': ['Math.min', 'Math.max'],
            'index/tags.mjs': ['[...tags]', '[...new Set(tags)]'],
            'ui/name.mjs': ['name.toUpperCase()', 'name.trim().toUpperCase()'],
        },
        test: 'import {clamp} from "./math/value.mjs"; import {unique} from "./index/tags.mjs"; import {label} from "./ui/name.mjs";\n' +
            'assert.deepEqual([-2,0,3].map(clamp),[0,0,3]); assert.deepEqual(unique(["b","a","b"]),["b","a"]); assert.equal(label(" fox "),"FOX");',
    },
};

// An analyst returns one scoped edit, never a command. Both lanes use the same transformation.
function propose(example, task) {
    const {path, source} = JSON.parse(task);
    const [old, replacement] = example.edits[path];
    assert.equal(source, example.files[path]);
    assert(source.includes(old));
    return {path, edits: [{old, new: replacement}]};
}

function codingProvider(example, state) {
    const paths = Object.keys(example.files ?? {});
    const tasks = [];
    let repairing = false;
    return body => {
        const input = body.messages.find(row => row.role === 'user').content;
        const tools = (body.tools ?? []).map(t => t.function.name);
        if (input !== example.prompt) {
            assert.equal(body.messages.length, 2);
            assert.equal(tools.length, 0);
            const {task} = JSON.parse(input);
            assert(tasks.includes(task) && !state.work.has(task));
            state.work.add(task);
            return message(JSON.stringify(propose(example, task)));
        }
        const delegate = tools.includes('fleet_delegate');
        if (state.mode === 'solo' || paths.length < 2) assert(!delegate);
        if (!paths.length) return message('pong');
        const page = tool(body, 'read0');
        if (!page) return calls('read', 'read', {files: paths.map(path => ({path}))});
        if (!tasks.length) {
            const rows = JSON.parse(page).results;
            assert.deepEqual(rows.map(row => row.path), paths);
            for (const {path, content} of rows) {
                const source = content.replace(/^\d+: /gm, '');
                tasks.push(JSON.stringify({path, source}));
            }
            if (delegate) return calls('fleet_delegate', 'batch', {tasks, context: 'Propose one minimal edit per source.'});
        }
        const batch = tool(body, 'batch0');
        if (!tool(body, 'edit0')) {
            const patches = batch ? JSON.parse(batch).results.map(row => JSON.parse(row.answer)) :
                tasks.map(task => propose(example, task));
            assert.deepEqual(patches, tasks.map(task => propose(example, task)));
            return calls('edit', 'edit', ...patches.filter(row => row.path !== example.retry));
        }
        if (example.retry && !repairing && body.messages.at(-1).content.includes('Check 1:')) {
            repairing = true;
            return calls('edit', 'repair', propose(example, tasks[paths.indexOf(example.retry)]));
        }
        return message('candidate ready');
    };
}

async function coding(f, example) {
    const {root, args, options, mode} = f;
    const plan = join(root, 'verify.json');
    if (example.files) {
        for (const [path, content] of Object.entries(example.files)) write(join(root, path), content);
        if (example === cases.refactor) write(join(root, 'shared/key.mjs'), shared);
        const checks = 'import assert from "node:assert/strict";\n' + example.test;
        write(join(root, 'check.mjs'), checks);
        const red = spawnSync(process.execPath, ['check.mjs'], options);
        assert.equal(red.status, 1, red.stderr);
        assert.match(red.stderr, /AssertionError/);
        write(plan, {repair_attempts: 1, checks: [{kind: 'command', argv: [process.execPath, 'check.mjs']}]});
        args.push('--verify', plan);
    }
    const report = join(root, 'report.json');
    f.answer = codingProvider(example, f);
    const start = performance.now();
    const {stdout, stderr} = await execute(binary, [...args, '--session', join(root, 'session.json'),
        '--task-report', report, '--agent-mode', mode, example.prompt], options);
    const ms = performance.now() - start;
    const {usage, agent} = readJSON(report);
    const children = mode === 'auto' && Object.keys(example.files ?? {}).length > 1 ? Object.keys(example.files).length : 0;
    const parentRequests = (example.files ? 3 : 1) + (example.retry ? 2 : 0) + Number(children > 0);
    assert.equal(f.requests, parentRequests + children, 'unexpected extra model step');
    assert.equal(agent.preference, mode);
    assert.equal(agent.batches, Number(children > 0));
    assert.equal(f.work.size, children);
    assert.equal(usage.resources.requests, f.requests);
    assert.equal(usage.resources.priced_responses, f.requests);
    assert.equal(usage.resources.delegate.requests, children);
    assert.equal(usage.resources.delegate.pending, 0);
    assert.equal(usage.input.tokens, f.input);
    assert.equal(usage.output.tokens, f.output);
    assert.equal(Math.round(usage.resources.estimated_usd * 1e6), f.micros);
    const rework = (stderr.match(/\[verification failed/g) ?? []).length;
    assert.equal(rework, Number(Boolean(example.retry)));
    if (example.files) {
        assert.match(stderr, /\[verification passed: 1 check/);
        assert.equal(read(join(root, 'check.mjs')), 'import assert from "node:assert/strict";\n' + example.test);
        await execute(process.execPath, ['check.mjs'], options);
    } else assert.equal(stdout.trim(), 'pong');
    return {ms, success: true, first_pass: rework === 0, rework};
}

function budgetCheck(f, budget, pending) {
    assert.equal(budget.used, f.requests);
    assert.equal(budget.settled, f.requests - pending);
    assert.equal(budget.total_tokens, f.input + f.output);
    assert.equal(Math.round(budget.total_usd * 1e6), f.micros);
}

// Pipes deliberately exercise non-TTY fail-closed handoff, not automatic PTY resume.
async function amend(f) {
    let log = '', resumed = false, finished = false;
    const rule = 'Stop before changing the schema until I approve.';
    const start = performance.now();
    const child = spawn(binary, ['--runtime', 'console', '--no-logo', '--no-statusline',
        '--session-name', 'demo', ...f.args], f.options);
    const exited = once(child, 'close');
    function observe(chunk) {
        log += chunk;
        if (!resumed && log.includes('goal saved; task failed;')) {
            resumed = true;
            child.stdin.write('/goal resume\n');
        }
        if (!finished && log.includes('[Turn finished]')) {
            finished = true;
            child.stdin.end('/exit\n');
        }
    }
    child.stdout.on('data', observe);
    child.stderr.on('data', observe);
    f.answer = async body => {
        if (f.requests === 1) {
            child.stdin.write('/goal append-doc ' + rule + '\n');
            const until = performance.now() + 10000;
            while (!log.includes('Appended v1') && !f.failure && performance.now() < until) await wait(10);
            assert.match(log, /Appended v1/);
            return calls('write', 'obsolete', {path: 'schema.mjs', content: 'export const incompatible=true;'});
        }
        if (f.requests === 2) {
            assert.match(tool(body, 'obsolete0'), /^SKIPPED:/);
            assert.match(body.messages.at(-1).content, /through v1/);
            return calls('get_goal', 'revision', {requirement_after: 0});
        }
        if (f.requests === 3) {
            const page = JSON.parse(tool(body, 'revision0'));
            assert.equal(page.version, 1);
            assert(JSON.stringify(page).includes(rule));
            return calls('update_goal', 'checkpoint', {status: 'blocked', review: [], evidence: 'needs review',
                tasks: [{id: 0, depends_on: [], task: 'change schema', status: 'blocked', note: 'await confirmation'}]});
        }
        assert.equal(f.requests, 4);
        assert.match(tool(body, 'checkpoint0'), /staged/);
        return message('Waiting for confirmation.');
    };
    child.stdin.write('/agent ' + f.mode + '\n/goal budget 16 1000000 50 Change the schema.\n');
    const [exit] = await exited;
    assert.equal(exit, 0, log.slice(-900));
    assert(finished && resumed);
    assert(log.includes('Session agent mode: ' + f.mode));
    assert.equal(f.requests, 4);
    assert(!existsSync(join(f.root, 'schema.mjs')));
    const dir = join(f.options.env.I_DATA_DIR, 'workspaces');
    const [store] = readdirSync(dir);
    const goal = readJSON(join(dir, store, 'goals/demo.json'));
    assert.equal(goal.document_version, 1);
    assert.equal(goal.done, false);
    assert.equal(goal.checklist[0].status, 'blocked');
    budgetCheck(f, goal.budget, 0);
    return {ms: performance.now() - start, outcome: 'stale edit skipped, explicitly resumed, blocked for approval'};
}

async function lostReceipt(f) {
    const id = randomUUID();
    const session = join(f.root, 'sessions/demo.json'), goal = join(f.root, 'goals/demo.json');
    const file = join(f.root, 'range.mjs');
    write(file, cases.single.files['range.mjs']);
    write(goal, {objective: cases.single.prompt, done: false, budget: {
        id, requests: 16, tokens: 1000000, usd: 50, used: 0, total_tokens: 0, total_usd: 0, settled: 0,
    }});
    Object.assign(f.options.env, {I_CONSOLE_GOAL_TOOLS: '1', I_CONSOLE_GOAL_BUDGET: id, I_APPROVAL_TOKEN: 'fixture'});
    const answer = codingProvider(cases.single, f);
    f.answer = body => {
        if (f.requests < 3) return answer(body);
        assert.equal(f.requests, 3, 'unconfirmed POST replayed');
        assert.match(tool(body, 'edit0'), /^Edited/);
        return null;
    };
    const invoke = () => execute(binary, [...f.args, '--agent-mode', f.mode, '--session', session, cases.single.prompt], f.options);
    const start = performance.now();
    await assert.rejects(invoke(), {code: 1});
    assert.equal(f.requests, 3);
    const snapshot = readJSON(goal);
    budgetCheck(f, snapshot.budget, 1);
    assert.equal(snapshot.done, false);
    const expected = 'export const count = (a,b) => b - a + 1;\n';
    assert.equal(read(file), expected);
    await assert.rejects(invoke(), error => error.code === 1 && /goal usage uncertain/.test(error.stderr));
    assert.deepEqual(readJSON(goal).budget, snapshot.budget);
    assert.equal(f.requests, 3);
    assert.equal(read(file), expected);
    return {ms: performance.now() - start, outcome: 'reopen blocked, no replay', unsettled: 1};
}

async function run(name, mode) {
    const root = mkdtempSync(join(tmpdir(), 'i-coding-'));
    const env = {HOME: root, I_LANG: 'en', I_CONFIG_DIR: join(root, 'config'), I_DATA_DIR: join(root, 'data'),
        I_CACHE_DIR: join(root, 'cache'), I_RUNTIME_DIR: join(root, 'runtime'), I_TOOL_PROFILE: 'full'};
    if (process.env.LLVM_PROFILE_FILE) env.LLVM_PROFILE_FILE = process.env.LLVM_PROFILE_FILE;
    const state = {root, mode, requests: 0, input: 0, output: 0, work: new Set(),
        get micros() { return this.input * 2 + this.output * 10; },
        options: {env, cwd: root, encoding: 'utf8', timeout: 30000, killSignal: 'SIGKILL'}};
    const server = serverFor(state);
    try {
        write(join(env.I_CONFIG_DIR, 'config.json'), {network_retries: 0, resources: {rates: {fixture: {input: 2, cached: 0.1, output: 10}}}});
        write(join(env.I_CONFIG_DIR, 'fleet.json'), {global: {collaboration: true, delegate: true, requests: 20,
            micros: 2000000, concurrency: 4}, models: {}, min_quality: 0, min_reliability: 0, context_tokens: 8192});
        server.listen(0, '127.0.0.1');
        await once(server, 'listening');
        state.args = ['-C', root, '--config', join(env.I_CONFIG_DIR, 'config.json'),
            '--base-url', 'http://127.0.0.1:' + server.address().port + '/v1', '--model', 'fixture',
            '--max-tokens', '2048', '--max-steps', '12', '--allow-all'];
        const result = await (name === 'amend' ? amend(state) : name === 'lost_receipt' ? lostReceipt(state) : coding(state, cases[name]));
        if (state.failure) throw state.failure;
        return {name, mode, ...result, requests: state.requests, children: state.work.size,
            input: state.input, output: state.output, micros: state.micros};
    } catch (error) {
        throw state.failure ?? error;
    } finally {
        server.close();
        server.closeAllConnections();
        rmSync(root, {recursive: true, force: true});
    }
}
const rows = [];
for (const [index, name] of [...Object.keys(cases), 'amend', 'lost_receipt'].entries()) {
    for (const mode of index % 2 ? ['auto', 'solo'] : ['solo', 'auto']) rows.push(await run(name, mode));
}
function compare(mode) {
    const group = rows.filter(row => row.mode === mode && row.name in cases);
    const sum = key => group.reduce((total, row) => total + Number(row[key]), 0);
    return {cases: group.length, success_rate: sum('success') / group.length, first_pass_rate: sum('first_pass') / group.length,
        rework: sum('rework'), ms: sum('ms'), requests: sum('requests'), children: sum('children'),
        tokens: sum('input') + sum('output'), micros: sum('micros')};
}
console.log(JSON.stringify({version: 1, solo: compare('solo'), auto: compare('auto'),
    scope: 'Deterministic local HTTP, full tool profile; one paired run, no model quality or latency claims. Coding scores include chat, exclude two lifecycle checks. One intentional verifier retry in each mode. Tokens = ceil(JSON bytes / 4); simulated micro-USD on confirmed input/output tokens at $2/$10 per million. Unknown charge excluded.',
    rows}));
