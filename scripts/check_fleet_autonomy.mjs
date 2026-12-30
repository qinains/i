// Real CLI and local HTTP, paired, serial runs. No user settings or provider credentials.
// node scripts/check_fleet_autonomy.mjs target/debug/i [12] [--measure]
import assert from 'node:assert/strict';
import {execFile} from 'node:child_process';
import {once} from 'node:events';
import {existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {setTimeout as wait} from 'node:timers/promises';
import {promisify} from 'node:util';

const exec = promisify(execFile);
const binary = resolve(process.argv[2] ?? 'target/debug/i');
const flags = process.argv.slice(3);
const measure = flags.at(-1) === '--measure';
if (measure) flags.pop();
const rounds = Number(flags[0] ?? 12);
assert(flags.length <= 1, 'unexpected flags');
assert(Number.isSafeInteger(rounds) && rounds >= 2 && rounds <= 100 && !(rounds % 2), 'use 2..100 even paired rounds');

const chunks = ['1..10', '11..20', '21..30', '31..40'];
const requests = {
    chat: 'Answer ping with pong.',
    read: 'Read note.md and give its only line.',
    parallel: 'Independently review sums in parallel, then give only the grand total. Ranges: ' + chunks.join(', '),
};
const oracle = {chat: 'pong', read: 'blue-orchid', parallel: String(40 * 41 / 2)};
const baseMs = 8, workMs = 160, cap = 4;

function call(name, args) {
    return {content: null, tool_calls: [{id: 'task', type: 'function', function: {name, arguments: JSON.stringify(args)}}]};
}

// Both modes use exactly four calls to this function. Serial work is allowed
// inside one HTTP request; we do not charge Solo for four HTTP round trips.
async function work(range, state) {
    assert(chunks.includes(range) && !state.work.includes(range), 'invalid or duplicate range: ' + range);
    state.work.push(range);
    state.peak = Math.max(state.peak, ++state.busy);
    await wait(workMs);
    const [start, end] = range.split('..').map(Number);
    let sum = 0;
    for (let n = start; n <= end; n++) sum += n;
    state.busy--;
    return sum;
}

async function reply(body, scenario, state) {
    const prompt = body.messages.find(m => m.role === 'user').content;
    const tools = (body.tools ?? []).map(t => t.function.name);
    const delegate = tools.includes('fleet_delegate');
    const tool = body.messages.find(m => m.role === 'tool');
    if (prompt !== requests[scenario]) {
        assert.equal(scenario, 'parallel');
        assert.equal(body.messages.length, 2);
        assert.equal(tools.length, 0);
        const {task} = JSON.parse(prompt);
        assert(!prompt.includes(requests.parallel));
        state.children++;
        return {content: String(await work(task, state)), units: 1};
    }
    if (scenario !== 'parallel') {
        assert(!delegate && !tools.includes('fleet_collect'));
        if (scenario === 'chat') return {content: 'pong'};
        if (!tool) return call('read', {files: [{path: 'note.md'}]});
        const [row] = JSON.parse(tool.content).results;
        assert.equal(row.path, 'note.md');
        return {content: row.content.replace(/^1: /, '').trim()};
    }
    if (tool) {
        const {results} = JSON.parse(tool.content);
        assert.equal(results.length, chunks.length);
        return {content: String(results.reduce((sum, r) => sum + Number(r.answer), 0))};
    }
    if (delegate) return call('fleet_delegate', {tasks: chunks, context: 'Sum each integer in the assigned inclusive range; reply with the number.'});
    let total = 0;
    for (const range of chunks) total += await work(range, state);
    return {content: String(total), units: chunks.length};
}

function provider(scenario, state) {
    return createServer(async (req, res) => {
        const start = performance.now();
        try {
            assert.equal(req.method, 'POST');
            assert.equal(req.url, '/v1/chat/completions');
            assert(++state.requests <= 6, 'extra request');
            const parts = [];
            for await (const part of req) parts.push(part);
            const body = JSON.parse(Buffer.concat(parts));
            await wait(baseMs);
            const {units = 0, ...answer} = await reply(body, scenario, state);
            const usage = {prompt_tokens: 120, completion_tokens: 12 + units * 10, prompt_tokens_details: {cached_tokens: 0}};
            const finish_reason = answer.tool_calls ? 'tool_calls' : 'stop';
            res.writeHead(200, {'Content-Type': 'application/json', Connection: 'close'});
            res.end(JSON.stringify({choices: [{finish_reason, message: {role: 'assistant', ...answer}}], usage}));
            state.service += performance.now() - start;
        } catch (error) {
            state.failure ??= error;
            res.writeHead(400, {Connection: 'close'}).end('{}');
        }
    });
}

function graphs(data) {
    const dir = join(data, 'workspaces');
    const paths = path => existsSync(path) ? readdirSync(path) : [];
    return paths(dir).flatMap(name => paths(join(dir, name, 'fleets'))).filter(name => name.endsWith('.sqlite'));
}

async function sample(scenario, mode) {
    const root = mkdtempSync(join(tmpdir(), 'i-autonomy-'));
    const env = {HOME: root, I_LANG: 'en', I_CONFIG_DIR: join(root, 'config'), I_DATA_DIR: join(root, 'data'),
        I_CACHE_DIR: join(root, 'cache'), I_RUNTIME_DIR: join(root, 'runtime')};
    if (process.env.LLVM_PROFILE_FILE) env.LLVM_PROFILE_FILE = process.env.LLVM_PROFILE_FILE;
    const state = {requests: 0, children: 0, work: [], peak: 0, busy: 0, service: 0};
    const server = provider(scenario, state);
    try {
        mkdirSync(env.I_CONFIG_DIR);
        const config = join(env.I_CONFIG_DIR, 'config.json'), report = join(root, 'report.json');
        writeFileSync(join(env.I_CONFIG_DIR, 'fleet.json'), JSON.stringify({
            global: {collaboration: true, delegate: true, requests: 6, micros: 2000000, concurrency: cap},
            models: {}, min_quality: 0, min_reliability: 0, context_tokens: 8192,
        }));
        writeFileSync(config, JSON.stringify({
            resources: {rates: {fixture: {input: 2, cached: 0.1, output: 10}}},
            tool_policy: {deny: ['shell', 'write', 'edit'].map(tool => ({tool}))},
        }));
        writeFileSync(join(root, 'note.md'), 'blue-orchid\n');
        server.listen(0, '127.0.0.1');
        await once(server, 'listening');
        const args = ['-C', root, '--config', config, '--session', join(root, 'session.json'), '--task-report', report,
            '--base-url', 'http://127.0.0.1:' + server.address().port + '/v1', '--model', 'fixture',
            '--max-tokens', '2048', '--max-steps', '4', '--allow-all', '--agent-mode', mode, requests[scenario]];
        const start = performance.now();
        const {stdout} = await exec(binary, args, {cwd: root, env, timeout: 20000, killSignal: 'SIGKILL'});
        const wall_ms = performance.now() - start;
        const {agent, usage: {resources}} = JSON.parse(readFileSync(report));
        const count = scenario === 'parallel' && mode === 'auto' ? chunks.length : 0;
        assert.equal(stdout.trim(), oracle[scenario]);
        assert.equal(agent.preference, mode);
        assert.equal(agent.batches, Number(count > 0));
        assert.equal(state.children, count);
        assert.equal(state.requests, count ? 6 : scenario === 'read' ? 2 : 1);
        assert.equal(state.busy, 0);
        assert.deepEqual(state.work.sort(), scenario === 'parallel' ? [...chunks].sort() : []);
        if (count) assert(state.peak >= 2 && state.peak <= cap, 'expected bounded concurrency');
        else assert.equal(state.peak, Number(scenario === 'parallel'));
        const graphCount = graphs(env.I_DATA_DIR).length;
        assert.equal(graphCount, Number(count > 0));
        assert.equal(resources.requests, state.requests);
        assert.equal(resources.priced_responses, state.requests);
        assert.equal(resources.delegate.requests, count);
        assert.equal(resources.delegate.pending, 0);
        const micros = 360 * state.requests + 100 * state.work.length;
        assert(Math.abs(resources.estimated_usd * 1e6 - micros) < 1e-6);
        // Parallel service intervals overlap; never subtract their sum from elapsed time.
        const simple = scenario === 'parallel' ? {} : {service_ms: state.service, harness_ms: wall_ms - state.service};
        return {mode, wall_ms, ...simple, requests: state.requests, children: state.children,
            graphs: graphCount, peak: state.peak, micros, answer: stdout.trim()};
    } catch (error) {
        throw state.failure ?? error;
    } finally {
        server.close();
        server.closeAllConnections();
        rmSync(root, {recursive: true, force: true});
    }
}

function median(values) {
    values.sort((a, b) => a - b);
    const middle = Math.floor(values.length / 2);
    return (values[middle - 1] + values[middle]) / 2;
}

const results = {};
for (const scenario of Object.keys(requests)) {
    const samples = [];
    for (let i = -1; i < rounds; i++) {
        const modes = i % 2 ? ['auto', 'solo'] : ['solo', 'auto'];
        const pair = [];
        for (const mode of modes) pair.push(await sample(scenario, mode));
        if (i >= 0) samples.push(pair);
    }
    const metric = scenario === 'parallel' ? 'wall_ms' : 'harness_ms';
    const center = mode => median(samples.flat().filter(row => row.mode === mode).map(row => row[metric]));
    const solo = center('solo'), auto = center('auto');
    assert(solo > 0 && auto > 0);
    const limit_pct = scenario === 'parallel' ? -30 : 5;
    const delta_pct = 100 * (auto / solo - 1);
    results[scenario] = {metric, median: {solo, auto}, delta_pct, limit_pct, pass: delta_pct <= limit_pct, samples};
}
const pass = Object.values(results).every(r => r.pass);
console.log(JSON.stringify({version: 1, node: process.version, platform: process.platform, arch: process.arch,
    rounds, warmup_pairs: 1, base_ms: baseMs, work_ms: workMs, cap,
    scope: 'Loopback fixture only. One serial response vs four independent ranges; fixed synthetic latency and token usage. Simple harness = CLI wall minus HTTP handler time.',
    pass, results}));
if (!measure && !pass) process.exitCode = 1;
