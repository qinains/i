import assert from 'node:assert/strict';
import {execFile} from 'node:child_process';
import {once} from 'node:events';
import {mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {promisify} from 'node:util';

const [before, after] = process.argv.slice(2).map(p => resolve(p));
assert(before && after, 'provide baseline and candidate binaries');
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
            const raw = Buffer.concat(parts);
            state.bytes += raw.length;
            const body = JSON.parse(raw);
            for (const row of body.messages) {
                if (row.role === 'tool') state.toolBytes += Buffer.byteLength(JSON.stringify(row));
            }
            const reply = await state.answer(body);
            const usage = {prompt_tokens: Math.ceil(raw.length / 4), completion_tokens: tokens(reply), prompt_tokens_details: {cached_tokens: 0}};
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

async function fixture(test) {
    const root = mkdtempSync(join(tmpdir(), 'i-efficiency-'));
    const env = {HOME: root, I_LANG: 'en', I_CONFIG_DIR: join(root, 'config'), I_DATA_DIR: join(root, 'data'),
        I_CACHE_DIR: join(root, 'cache'), I_RUNTIME_DIR: join(root, 'runtime'), GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: '/dev/null'};
    if (process.env.LLVM_PROFILE_FILE) env.LLVM_PROFILE_FILE = process.env.LLVM_PROFILE_FILE;
    const state = {root, requests: 0, input: 0, output: 0, bytes: 0, toolBytes: 0,
        get micros() { return this.input * 2 + this.output * 10; },
        options: {env, cwd: root, encoding: 'utf8', timeout: 90000, killSignal: 'SIGKILL'}};
    const server = serverFor(state);
    try {
        write(join(env.I_CONFIG_DIR, 'config.json'), {network_retries: 0, resources: {rates: {fixture: {input: 2, cached: 0.1, output: 10}}}});
        server.listen(0, '127.0.0.1');
        await once(server, 'listening');
        state.args = ['-C', root, '--config', join(env.I_CONFIG_DIR, 'config.json'),
            '--base-url', 'http://127.0.0.1:' + server.address().port + '/v1', '--model', 'fixture',
            '--max-tokens', '2048', '--max-steps', '12', '--allow-all'];
        const session = join(root, 'demo.json');
        const report = join(root, 'report.json');
        const result = await test(state, session, report);
        if (state.failure) throw state.failure;
        return result;
    } catch (error) {
        throw state.failure ?? error;
    } finally {
        server.close();
        server.closeAllConnections();
        rmSync(root, {recursive:true, force:true});
    }
}

async function latency(run) {
    const samples = [[], []];
    for (let i = 0; i <= 25; i++) {
        for (const index of [i % 2, 1 - i % 2]) {
            const ms = await run([before, after][index], 'simple');
            if (i) samples[index].push(ms);
        }
    }
    const [baseMs, candidateMs] = samples.map(values => values.sort((a,b) => a-b)[12]);
    console.log(JSON.stringify({name:'simple', pairs:25, baseMs, candidateMs, ratio:candidateMs/baseMs}));
    assert(candidateMs <= baseMs * 1.05, 'simple median overhead above 5%');
}

export {after, before, calls, execute, fixture, latency, message, read, readJSON, tool, write};
