import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {readFile} from 'node:fs/promises';
import {homedir} from 'node:os';
import {join, resolve, sep} from 'node:path';
import test from 'node:test';
import {fileURLToPath} from 'node:url';
import {wasmRustflags} from '../../../../scripts/wasm_rustflags.mjs';

const app = new URL('../', import.meta.url);
const checkout = fileURLToPath(new URL('../../../', app));
const cargo = resolve(process.env.CARGO_HOME || join(homedir(), '.cargo'));
const rustup = resolve(process.env.RUSTUP_HOME || join(homedir(), '.rustup'));

test('WASM remaps paths containing spaces without splitting them or losing plugin memory bounds', () => {
    const env = {CARGO_HOME: 'cargo cache', RUSTFLAGS: ' -C opt-level=s  --cfg example '};
    const repo = resolve('a checkout');
    const sysroot = resolve('tool chain');
    const plugin = ['-C', 'link-arg=--max-memory=67108864'];
    assert.deepEqual(wasmRustflags(env, repo, sysroot, plugin).split('\x1f'), [
        '-C', 'opt-level=s', '--cfg', 'example',
        `--remap-path-prefix=${repo}=/workspace`,
        `--remap-path-prefix=${join(repo, 'cargo cache')}=/cargo`,
        `--remap-path-prefix=${sysroot}=/rust`, ...plugin,
    ]);
});

test('encoded Cargo flags take precedence, including an explicit empty override', () => {
    const env = {RUSTFLAGS: 'ignored', CARGO_ENCODED_RUSTFLAGS: '--cfg\x1fname="two words"'};
    const encode = () => wasmRustflags(env, checkout, '/sysroot', []).split('\x1f');
    const base = wasmRustflags({}, checkout, '/sysroot', []).split('\x1f');
    assert.deepEqual(encode(), ['--cfg', 'name="two words"', ...base]);
    env.CARGO_ENCODED_RUSTFLAGS = '';
    assert.deepEqual(encode(), base);
});

test('WASM build CLI emits only encoded Cargo arguments for the active Rust toolchain', () => {
    const cli = join(checkout, 'scripts', 'wasm_rustflags.mjs');
    const env = {...process.env, RUSTFLAGS: 'ignored', CARGO_ENCODED_RUSTFLAGS: '--cfg\x1ftest_build'};
    const options = {cwd: checkout, env, encoding: 'utf8'};
    const sysroot = execFileSync(env.RUSTC || 'rustc', ['--print', 'sysroot'], options).trimEnd();
    const plugin = ['-C', 'link-arg=--max-memory=67108864'];
    const output = execFileSync(process.execPath, [cli, ...plugin], options);
    assert.deepEqual(output.split('\x1f'), [
        '--cfg', 'test_build', `--remap-path-prefix=${resolve(checkout)}=/workspace`,
        `--remap-path-prefix=${cargo}=/cargo`, `--remap-path-prefix=${sysroot}=/rust`, ...plugin,
    ]);
});

test('WASM rejects ambiguous paths and plain flags before invoking Cargo', () => {
    const bad = 'part\x1fother';
    assert.throws(() => wasmRustflags({}, bad, '/sysroot', []), /separator/);
    assert.throws(() => wasmRustflags({RUSTFLAGS: bad}, checkout, '/sysroot', []), /separator/);
});

// The plugin packer uses Stored ZIP entries, so this also checks plugin.wasm itself.
for (const asset of ['pkg/i_bg.wasm', 'plugin-pkg/validator_bg.wasm', 'plugin-pkg/builtin.prompts-1.0.0.hplugin.zip']) {
    test(`${asset} does not embed local build paths in the PWA`, async () => {
        const bytes = await readFile(new URL(asset, app));
        const paths = {checkout, registry: join(cargo, 'registry') + sep, toolchain: join(rustup, 'toolchains') + sep};
        const found = Object.keys(paths).filter(key => bytes.includes(paths[key]));
        assert.deepEqual(found, []);
    });
}
