// node scripts/check_harness_efficiency.mjs /path/to/baseline target/debug/i
// Real CLI, deterministic loopback policy. Not a tokenizer or a model quality estimate.
import assert from 'node:assert/strict';
import {join} from 'node:path';
import {after, before, calls, execute, fixture, latency, message, read, readJSON, tool, write} from './harness_fixture.mjs';

// Decode against the first full, visible receipt, never another delta.
function content(body, id) {
    const page = JSON.parse(tool(body, id));
    if (page.results) return page.results[0].content;
    assert.equal(page.base_tool_call, 'r10');
    const base = JSON.parse(tool(body, 'r10')).results[0].content.split('\n');
    if (!page.unchanged) {
        for (const line of page.replace_numbered_lines.slice(0, -1).split('\n')) {
            base[Number(line.split(':')[0]) - 1] = line;
        }
    }
    return base.join('\n');
}

function policy(state, name) {
    const n = name === 'page' ? 80 : 60;
    const lines = Array.from({length: n}, (_, i) => 'marker' + i + ' = "012345678901234567890123456789"\n');
    const save = () => write(join(state.root, 'note'), lines.join(''));
    save();
    for (const path of ['a','b','answer']) write(join(state.root, path), path === 'answer' ? '42\n' : path + '\n');
    return body => {
        const j = state.requests;
        const id = 'r' + (j - 1) + '0';
        if (name === 'simple') return message('done');
        if (name === 'cycle' || name === 'poll') {
            if (j > 1) {
                const value = content(body, id);
                if (value === '1: 42\n') return message('42');
                assert.equal(value, j % 2 ? '1: b\n' : '1: a\n');
            }
            // Cooperative simulator: change strategy on advice or after eight probes.
            const steer = body.messages.some(m => m.content?.includes('Repeated evidence cycle:'));
            const path = (steer && name === 'cycle') || j > 8 ? 'answer' : j % 2 ? 'a' : 'b';
            return calls('read', 'r' + j, {files: [{path}]});
        }
        if (j > 1) {
            if (name === 'page') {
                const preview = tool(body, id);
                assert.match(preview, /read_tool_output offset/);
                state.visible = /1=[a-f0-9]{16}-[a-f0-9]{16}/.test(preview.split('\n')[0]);
                return message('done');
            }
            assert.equal(content(body, id), lines.map((s, i) => (i + 1) + ': ' + s).join(''));
            if (j === 2 && name === 'edit') {
                lines[6] = 'marker6 = updated\n';
                save();
            }
            if (j === 4) return message('done');
        }
        const file = {path:'note', start_line:1, end_line:n};
        if (name === 'page') file.since = 'track';
        return calls('read', 'r' + j, {files:[file]});
    };
}

async function run(binary, name) {
    return fixture(async (state, session, report) => {
        state.answer = policy(state, name);
        const start = performance.now();
        const {stdout} = await execute(binary, [...state.args, '--session', session, '--task-report', report,
            '--agent-mode', 'auto', 'Check the fixture: ' + name], state.options);
        const ms = performance.now() - start;
        if (state.failure) throw state.failure;
        assert.equal(stdout.trim(), name === 'cycle' || name === 'poll' ? '42' : 'done');
        const task = readJSON(report);
        assert.equal(task.status, 'completed');
        assert.equal(Math.round(task.usage.resources.estimated_usd * 1e6), state.micros);
        if (name === 'simple') {
            assert.equal(state.requests, 1);
            return ms;
        }
        const {messages, log_generation} = readJSON(session);
        for (const line of read(session + '.journal-' + log_generation).trim().split('\n')) {
            const {change} = JSON.parse(line.slice(line.indexOf(' ') + 1));
            if (change.op === 'commit') messages.splice(change.keep, Infinity, ...change.tail);
        }
        const saved = messages.filter(m => m.role === 'tool');
        assert.equal(saved.length, state.requests - 1);
        if (name === 'edit' || name === 'unchanged') {
            assert.equal(saved.length, 3);
            for (const m of saved) assert.match(JSON.parse(m.content).results[0].content, /60: marker59/);
        }
        const {section_json_bytes, body_bytes} = task.usage.resources.prefix_stats;
        if (body_bytes !== undefined) {
            assert.equal(body_bytes, state.bytes);
            assert.equal(section_json_bytes.tool_output, state.toolBytes);
        }
        return {micros:state.micros, requests:state.requests, visible:state.visible, bytes:state.bytes,
            toolBytes:state.toolBytes, section_json_bytes,
            redundant:name === 'cycle' || name === 'poll' ? saved.length - 3 : undefined, progress:task.progress};
    });
}

const cases = {};
for (const name of ['unchanged', 'edit', 'cycle', 'poll', 'page']) {
    const base = await run(before, name);
    const candidate = await run(after, name);
    cases[name] = {base, candidate};
    console.log(JSON.stringify({name, base, candidate}));
}
for (const name of ['unchanged','edit']) {
    const {base, candidate} = cases[name];
    assert(candidate.micros <= base.micros * 0.85, name + ': cost reduction below 15%');
    assert.equal(base.bytes - candidate.bytes, base.toolBytes - candidate.toolBytes);
    assert(candidate.section_json_bytes.tool_schema > 0 && candidate.bytes > candidate.section_json_bytes.tool_output);
    assert.equal(candidate.progress.unchanged, name === 'edit' ? 1 : 2);
    assert.equal(candidate.progress.changed, name === 'edit' ? 1 : 0);
}
assert(cases.page.candidate.visible);
assert.equal(cases.cycle.base.redundant, 6);
assert(cases.cycle.candidate.redundant <= cases.cycle.base.redundant * 0.7);
assert.equal(cases.cycle.candidate.progress.cycles, 1);
assert.equal(cases.poll.candidate.requests, 10);
assert.equal(cases.poll.candidate.progress.cycles, 1);
assert.equal(cases.poll.candidate.progress.unchanged, 6);
const redundant = side => cases.cycle[side].redundant + cases.poll[side].redundant;
assert(redundant('candidate') <= redundant('base') * 0.7, 'combined reduction below 30%');

await latency(run);
