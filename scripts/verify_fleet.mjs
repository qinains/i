// Run from the repository root. /goal invokes one fixed group per check;
// a local run without arguments runs the same groups in order.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';

const binary = 'target/debug/i';
const plan = 'docs/fleet-autonomy.verify.json';
const read = path => readFileSync(path, 'utf8');
// The host stages these together after approval. Keep fixtures relative
// to this verifier, not the mutable repository being tested.
const script = name => fileURLToPath(new URL(name, import.meta.url));
const fixtures = [
    'verify_fleet.mjs', 'check_fleet_threads.mjs', 'check_fleet_patches.mjs',
    'check_console.py', 'check_fleet_autonomy.mjs', 'check_fleet_coding.mjs',
];
const {pinned_files: pins} = JSON.parse(read(plan));
assert.deepEqual(Object.keys(pins).sort(), fixtures.map(name => 'scripts/' + name).sort());
for (const name of fixtures) {
    const digest = createHash('sha256').update(readFileSync(script(name))).digest('hex');
    assert.equal(digest, pins['scripts/' + name], 'pinned verifier changed: ' + name);
}

// Do not pass an active goal, its inbox or provider credentials to fixtures.
const env = {CARGO_PROFILE_DEV_DEBUG: '0', CARGO_PROFILE_TEST_DEBUG: '0', CARGO_INCREMENTAL: '0',
    CARGO_TARGET_DIR: 'target'};
for (const name of ['PATH', 'HOME', 'TMPDIR', 'LANG', 'CARGO_HOME', 'RUSTUP_HOME', 'RUSTUP_TOOLCHAIN',
    'LLVM_PROFILE_FILE', 'SDKROOT', 'DEVELOPER_DIR']) {
    if (process.env[name]) env[name] = process.env[name];
}
// Noninteractive fixtures must never consume the operator's next approval.
// PTY tests create their own terminal; other prompts fail closed on EOF.
const run = (bin, ...args) => execFileSync(bin, args, {env, stdio: ['ignore', 'inherit', 'inherit']});
const cargo = (cmd, ...args) => run('cargo', cmd, '--locked', '--offline', '--features=bundled', ...args);

function checklist() {
    const doc = read('docs/fleet-autonomy.goal.md');
    const sections = doc.split(/^## /m).slice(1, 9);
    assert.equal(sections.length, 8);
    sections.forEach((section, index) => {
        const n = index + 1;
        assert(section.startsWith(n + '. '), 'missing or misplaced section ' + n);
        const ids = [...section.matchAll(/^- \[x\] (\S+) /gm)].map(match => match[1]);
        assert.deepEqual(ids, [1, 2, 3, 4].map(i => n + '.' + i), 'incomplete section ' + n);
    });
    // Count checked and unchecked tasks, not ordinary Markdown link bullets.
    assert.equal(doc.match(/^- \[[ xX]\]/gm)?.length, 32, 'unexpected checklist item');
    const {checks} = JSON.parse(read(plan));
    assert.deepEqual(checks.map(check => check.argv),
        Object.keys(groups).map(key => ['node', 'scripts/verify_fleet.mjs', key]));
    const {scale, delegation} = JSON.parse(read('docs/fleet-autonomy.bench.json'));
    assert.equal(scale.runs.length, 16);
    for (const key of ['chat', 'read', 'parallel']) assert.equal(delegation.results[key].samples.length, 12);
}

const groups = {
    checklist,
    quality() {
        run('git', 'diff', '--check');
        run('cargo', 'fmt', '--all', '--', '--check');
        cargo('clippy', '-pi', '--lib', '--bin=i', '--test=agent', '--no-deps', '--', '-Dwarnings');
    },
    fleet: () => cargo('test', '-pi', '-pi-services', '--lib', '--bin=i', '--test=agent', 'fleet'),
    core: () => cargo('test', '-pi', '-pi-protocol', '-pi-session', '-pi-terminal', '-pi-agent', '--lib', '--bin=i', '--test=fleet_maintenance'),
    build: () => cargo('build', '--bin=i'),
    cli() {
        run(process.execPath, script('check_fleet_threads.mjs'), binary, '125', '--both');
        run(process.execPath, script('check_fleet_patches.mjs'), binary);
    },
    console() {
        run('python3', script('check_console.py'), binary, '--fleet-goal-only');
        run('python3', script('check_console.py'), binary, '--goal-revision-only');
    },
    benchmark() {
        run(process.execPath, script('check_fleet_autonomy.mjs'), binary, '12');
        run(process.execPath, script('check_fleet_coding.mjs'), binary);
    },
};

const selected = process.argv.slice(2);
assert(selected.length === 0 || (selected.length === 1 && Object.hasOwn(groups, selected[0])),
    'expected at most one known Fleet check');
for (const key of selected.length ? selected : Object.keys(groups)) {
    console.error('[Fleet] ' + key);
    groups[key]();
}
