// Real CLI and real Git, with a disposable checkout, user configuration and ledger.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {mkdtempSync, realpathSync, mkdirSync, readFileSync, writeFileSync, rmSync, existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createHash} from 'node:crypto';

const cli = resolve(process.argv[2] ?? 'target/debug/i');
const home = realpathSync(mkdtempSync(join(tmpdir(), 'i-fleet-patches-')));
const root = join(home, 'repo');
const config = join(home, 'config');
const env = {
    HOME: home, USERPROFILE: home, I_LANG: 'en', I_CONFIG_DIR: config,
    I_DATA_DIR: join(home, 'data'), I_CACHE_DIR: join(home, 'cache'), I_RUNTIME_DIR: join(home, 'runtime'),
    GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: process.platform === 'win32' ? 'NUL' : '/dev/null',
};
if (process.env.LLVM_PROFILE_FILE) env.LLVM_PROFILE_FILE = process.env.LLVM_PROFILE_FILE;

function run(bin, args, data, refused = false) {
    const result = spawnSync(bin, args, {cwd: root, env, input: data ? JSON.stringify(data) : '',
        encoding: 'utf8', timeout: 60000});
    assert.ifError(result.error);
    assert.equal(result.signal, null);
    assert.equal(result.status === 0, !refused, JSON.stringify({args, stderr: result.stderr, status: result.status}));
    return refused ? result.stderr : result.stdout.trim();
}
const git = (...args) => run('git', args);
const fleet = (action, args = [], data) => JSON.parse(run(cli, ['--fleet', action, 'review', ...args], data));
const patch = action => fleet('patch', [action, '1', '1']);
const denied = action => run(cli, ['--fleet', 'patch', 'review', action, '1', '1'], undefined, true);
const sha256 = path => createHash('sha256').update(readFileSync(path)).digest('hex');
function save(dir, file, obj) {
    const path = join(dir, file);
    writeFileSync(path, JSON.stringify(obj));
    return path;
}

// Only the desktop owner supplies verifier argv. The graph supplies file data.
function verifyRework(base, expires) {
    const invoke = (action, ...args) => ['--fleet',action,'repair',...args];
    const call = (action,args=[],data) => JSON.parse(run(cli,invoke(action,...args),data));
    const phase = (source, expected) => ({runtime:'ruby',source,
        expected_stdout:expected+'\n'});
    const suite = {
        authorize_execution:true,timeout_seconds:4,
        compile:phase('RubyVM::InstructionSequence.compile_file("calc.rb"); puts "compiled"','compiled'),
        lint:phase('require "ripper"; src=File.read("calc.rb"); abort unless Ripper.sexp(src) && src.match?(/\\Adef twice\\(x\\)\\n  x \\* [23]\\nend\\n\\z/); puts "safe"','safe'),
        regression:phase('load "./calc.rb"; puts [twice(0),twice(3),twice(-3)].join(",")','0,6,-6'),
        coverage:phase('require "coverage"; Coverage.start; load "./calc.rb"; twice(2); c=Coverage.result.values.first.compact; puts "#{c.count(&:positive?)}/#{c.size}"','2/2')
    };
    const policy = save(config,'fleet-verification.json',suite);
    const grant = {write:true,workspace:root,fleet:'repair',owner:'maker',base,expires,paths:['calc.rb'],
        checks:[{path:'calc.rb',contains:'def twice'}],verify_sha256:sha256(policy)};
    save(config,'fleet-patches.json',grant);
    call('init',[save(home,'repair.json',{version:1,concurrency:1,budget:2,
        tasks:[{id:1,op:'agent',instruction:'correct the multiplier'}]})]);
    const attempt = (n,epoch) => {
        const {ticket} = call('pull',['maker']);
        assert.equal(ticket.epoch,epoch);
        call('submit',[],{ticket,answer:JSON.stringify({files:{'calc.rb':'def twice(x)\n  x * '+n+'\nend\n'}})});
        if (epoch===1) {
            const refused = () => run(cli,invoke('patch','stage','1','1'),undefined,true);
            for (const invalid of [{...suite,authorize_execution:false},{...suite,timeout_seconds:0},
                    {...suite,compile:phase('','bad')},{...suite,lint:phase('bad\0check','bad')},
                    {...suite,compile:{...suite.compile,argv:['/usr/bin/ruby','calc.rb']}}]) {
                save(config,'fleet-verification.json',invalid);
                save(config,'fleet-patches.json',{...grant,verify_sha256:sha256(policy)});
                assert.match(refused(),/not authorized|invalid verification command|unknown field/);
            }
            save(config,'fleet-verification.json',suite);
            save(config,'fleet-patches.json',grant);
            for (const rule of ['deny','require_confirmation']) {
                const file=save(config,'config.json',{tool_policy:{[rule]:[{tool:'shell',when:{command:'ruby calc.rb'}}]}});
                assert.match(refused(),/blocked by tool policy/);
                rmSync(file);
            }
        }
        return call('patch',['stage','1',String(epoch)]);
    };
    const red = attempt(3,1);
    assert.match(run(cli,invoke('patch','check','1','1'),undefined,true),/independent checks failed/);
    const first = JSON.parse(readFileSync(join(red.file,'..','evidence.json')));
    assert.equal(first.passed,false);
    assert.equal(first.checks.at(-1).phase,'regression');
    assert.equal(first.checks.at(-1).exit,0); // A zero exit is not the expected test result.
    run(cli,invoke('patch','approve','1','1'),undefined,true);
    call('review',['1','1','retry']);
    call('patch',['clean','1','1']);
    const green = attempt(2,2);
    save(config,'fleet-verification.json',{...suite,coverage:suite.compile});
    assert.match(run(cli,invoke('patch','check','1','2'),undefined,true),/verification plan changed/);
    save(config,'fleet-verification.json',suite);
    const proof = call('patch',['check','1','2']);
    assert.deepEqual(JSON.parse(readFileSync(proof.file)).checks.slice(-4).map(c=>c.phase),
        ['compile','lint','regression','coverage']);
    run(cli,invoke('review','1','2','retry'),undefined,true);
    assert.equal(call('status').budget.settled,2);
    save(config,'fleet-patch-approval.json',{reviewer:'independent',patch:green.patch,
        evidence:proof.evidence,expires:expires-1});
    save(config,'fleet-verification.json',{...suite,authorize_execution:false});
    run(cli,invoke('patch','approve','1','2'),undefined,true);
    save(config,'fleet-verification.json',suite);
    assert.equal(call('patch',['approve','1','2']).applied,false);
    call('patch',['clean','1','2']);
    assert.equal(readFileSync(join(root,'calc.rb'),'utf8'),'# baseline\n');
}

try {
    mkdirSync(root);
    mkdirSync(config);
    git('init', '-q');
    writeFileSync(join(root, 'note'), 'initial\n');
    writeFileSync(join(root,'calc.rb'),'# baseline\n');
    git('add', 'note','calc.rb');
    git('-c', 'user.name=fixture', '-c', 'user.email=fixture@example.test', 'commit', '-qm', 'fixture');
    const base = git('rev-parse', 'HEAD');
    const expires = Math.floor(Date.now() / 1000) + 3600;
    save(config, 'fleet.json', {global: {collaboration: true, requests: 2, concurrency: 1},
        models: {}, min_quality: 0, min_reliability: 0, context_tokens: 8192});
    const plan = save(home, 'plan.json', {version: 1, concurrency: 1, budget: 1,
        tasks: [{id: 1, op: 'agent', instruction: 'offer a revision to note'}]});
    fleet('init', [plan]);
    const {ticket} = fleet('pull', ['maker']);
    fleet('submit', [], {ticket, answer: JSON.stringify({files: {note: 'ready\n'}})});
    assert.match(denied('stage'), /local patch grant/);
    save(config, 'fleet-patches.json', {write: true, workspace: root, fleet: 'review', owner: 'maker',
        base, expires, paths: ['note'], checks: [{path: 'note', contains: 'ready'}]});
    const staged = patch('stage');
    const checked = patch('check');
    assert.equal(staged.patch, sha256(staged.file));
    assert.equal(staged.patch, checked.patch);
    assert.equal(checked.evidence, sha256(checked.file));
    const evidence = JSON.parse(readFileSync(checked.file, 'utf8'));
    assert.equal(evidence.passed, true);
    assert.deepEqual(evidence.checks.map(check => check.exit), [0, 0]);
    denied('approve');
    save(config, 'fleet-patch-approval.json', {reviewer: 'reviewer', patch: checked.patch,
        evidence: checked.evidence, expires: expires - 1});
    const approved = patch('approve');
    assert.equal(approved.applied, false);
    assert.equal(approved.approved, true);
    assert.equal(approved.file, staged.file);
    assert.match(denied('approve'), /already approved/);
    assert.equal(patch('clean').cleaned, true);
    assert(existsSync(staged.file) && existsSync(checked.file));
    assert.equal(fleet('status').state.review, 1);
    if (process.platform==='darwin') verifyRework(base,expires);
    assert.equal(readFileSync(join(root, 'note'), 'utf8'), 'initial\n');
    assert.equal(git('rev-parse', 'HEAD'), base);
    assert.equal(git('status', '--porcelain'), '');
    assert.equal(git('worktree', 'list', '--porcelain').match(/^worktree /gm).length, 1);
    console.log('PASS: CLI stage/check/approve/clean; original branch and worktree intact');
} finally {
    rmSync(home, {force: true, recursive: true});
}
