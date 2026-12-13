import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp, readFile, readdir, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {test} from 'node:test';
import {setTimeout as delay} from 'node:timers/promises';

test('startup checks external manifests without invoking the task runner', async t => {
    const root = await mkdtemp(join(tmpdir(), 'i-start-'));
    t.after(() => rm(root, {force:true, recursive:true}));
    const env = {...process.env, API_BASE_URL: 'http://127.0.0.1:1/v1', API_MODEL: 'mock', API_KEY: 'mock'};
    for (const key of ['CONFIG','DATA','CACHE','RUNTIME']) env['I_'+key+'_DIR'] = join(root,key);
    const binary = resolve(process.env.I_EVAL_TEST_BINARY || 'target/release/i');
    const start = (...args) => spawnSync(binary,
        ['start','--no-logo','--bin',join(root,'not-a-runner'),...args],
        {cwd:root, env, input:'/exit\n', encoding:'utf8', timeout:10000});
    const source = join(root,'source.json');
    await writeFile(source, JSON.stringify({plugins:42}));
    const badConfig = start('--config',source);
    assert.notEqual(badConfig.status,0);
    assert.match(badConfig.stderr,/plugins must be a manifest path/);
    await writeFile(source, JSON.stringify({tools:[],read_hints:'yes'}));
    const invalid = start('--plugins',source);
    assert.notEqual(invalid.status,0);
    assert.match(invalid.stderr,/manifest validation failed/);
    await writeFile(source, JSON.stringify({tools:[],read_hints:true}));
    const valid = start('--plugins',source);
    assert.equal(valid.status,0,valid.stderr);
});

test('console replaces a validated manifest only; failed reload preserves the active snapshot', async t => {
    const root = await mkdtemp(join(tmpdir(), 'i-reload-'));
    const env = {...process.env, API_BASE_URL: 'http://127.0.0.1:1/v1', API_MODEL: 'mock', API_KEY: 'mock'};
    for (const key of ['CONFIG','DATA','CACHE','RUNTIME']) env['I_'+key+'_DIR'] = join(root,key);
    const source = join(root, 'source.json');
    const save = data => writeFile(source, JSON.stringify({tools: [], ...data}));
    await save({read_hints: false});
    const child = spawn(resolve(process.env.I_EVAL_TEST_BINARY || 'target/release/i'),
        ['start','--no-logo','--plugins',source], {cwd: root, env});
    const exit = once(child, 'exit');
    t.after(async () => {
        if (child.exitCode === null && !child.signalCode) child.kill();
        await exit;
        await rm(root, {force:true, recursive:true});
    });
    let text = '';
    for (const stream of [child.stdout, child.stderr]) {
        stream.setEncoding('utf8').on('data', chunk => text += chunk);
    }
    async function waitFor(marker) {
        for (let i=0; i<500; i++) {
            if (text.includes(marker)) { text = ''; return; }
            if (child.exitCode !== null || child.signalCode) break;
            await delay(20);
        }
        assert.fail('Expected '+marker+'; got '+text);
    }
    await waitFor('[mode:');
    const runtime = env.I_RUNTIME_DIR;
    const paths = (await readdir(runtime,{recursive:true})).filter(p => p.endsWith('plugins.json'));
    assert.equal(paths.length,1);
    const snapshot = () => readFile(join(runtime,paths[0]),'utf8');
    assert.equal(JSON.parse(await snapshot()).read_hints,false);
    await save({read_hints:true});
    child.stdin.write('/reload\n');
    await waitFor('[plugins reloaded');
    const active = await snapshot();
    assert.equal(JSON.parse(active).read_hints,true);
    for (const invalid of [
        {read_hints:'yes'}, {hooks:[null]}, {provider:{exec:[]}},
        {provider:{exec:['worker',42]}}, {provider:{exec:['worker'],cwd:12}},
        {provider:{exec:['worker'],cwd:'not-a-directory'}},
    ]) {
        await save(invalid);
        child.stdin.write('/reload\n');
        await waitFor('[reload failed; previous plugins retained');
        assert.equal(await snapshot(),active);
    }
    await save({read_hints:false});
    child.stdin.write('/reload\n');
    await waitFor('[plugins reloaded');
    assert.equal(JSON.parse(await snapshot()).read_hints,false);
    child.stdin.end('/exit\n');
    assert.equal((await exit)[0],0);
});
