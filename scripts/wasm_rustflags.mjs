import {execFileSync} from 'node:child_process';
import {homedir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

// Rust panic locations are part of the bytes hashed by the plugin packer and PWA.
// Cargo's encoded form preserves individual arguments even in paths with spaces.
const separator = '\x1f';
export function wasmRustflags(env, root, sysroot, extra) {
    const cargo = resolve(root, env.CARGO_HOME || join(homedir(), '.cargo'));
    const flags = [
        `--remap-path-prefix=${root}=/workspace`,
        `--remap-path-prefix=${cargo}=/cargo`,
        `--remap-path-prefix=${sysroot}=/rust`,
        ...extra,
    ];
    if (env.CARGO_ENCODED_RUSTFLAGS === undefined) {
        flags.unshift(...(env.RUSTFLAGS || '').split(/\s+/u).filter(Boolean));
    }
    if (flags.some(flag => flag.includes(separator))) {
        throw new Error('Unexpected Cargo argument separator in WASM build flags or paths');
    }
    if (env.CARGO_ENCODED_RUSTFLAGS) flags.unshift(env.CARGO_ENCODED_RUSTFLAGS);
    return flags.join(separator);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const sysroot = execFileSync(process.env.RUSTC || 'rustc', ['--print', 'sysroot'], {encoding: 'utf8'}).trimEnd();
    process.stdout.write(wasmRustflags(process.env, process.cwd(), sysroot, process.argv.slice(2)));
}
