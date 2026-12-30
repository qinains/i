#!/usr/bin/env node
// One local terminal owner; Ctrl-A d leaves the same console running.
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { accessSync, constants, lstatSync, mkdirSync, realpathSync, rmdirSync, statSync } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const screen = '/usr/bin/screen';

function binary() {
    for (const dir of (process.env.PATH || '').split(':').filter(isAbsolute)) {
        const path = join(dir, 'i');
        try {
            accessSync(path, constants.X_OK);
            if (statSync(path).isFile()) return realpathSync(path);
        } catch { /* not an executable in this PATH entry */ }
    }
    throw new Error('i not found on PATH');
}

async function main([action, session, ...extra]) {
    if (!['start', 'attach', 'takeover', 'status'].includes(action) || extra.length ||
        !/^[a-zA-Z0-9_][a-zA-Z0-9_-]{0,63}$/.test(session || '')) {
        throw new Error('usage: node scripts/fleet_console.mjs start|attach|takeover|status SESSION');
    }
    const { HOME, TERM } = process.env;
    if (!process.getuid || !HOME || !isAbsolute(HOME) || process.getuid() !== process.geteuid() ||
        ['I_CONSOLE_SHARED_TASK', 'I_APPROVAL_TOKEN', 'I_SHARE_BACKGROUND'].some(k => k in process.env)) {
        throw new Error('requires a local Unix user with HOME, outside any shared task');
    }
    if (action !== 'status' && (!process.stdin.isTTY || !process.stdout.isTTY || !TERM || TERM === 'dumb')) {
        throw new Error('an interactive terminal is required');
    }
    accessSync(screen, constants.X_OK);
    const workspace = realpathSync('.');
    const hash = createHash('sha256').update(workspace).update('\0').update(session).digest('hex');
    const name = 'i-fleet-' + hash.slice(0, 24);
    const dir = join(realpathSync(HOME), '.i-screen');
    mkdirSync(dir, { mode: 0o700, recursive: true });
    const info = lstatSync(dir);
    if (!info.isDirectory() || info.uid !== process.getuid() || (info.mode & 0o777) !== 0o700) {
        throw new Error('requires an owner-only .i-screen directory (0700)');
    }
    const env = { ...process.env, SCREENDIR: dir, SYSSCREENRC: '/dev/null', SCREENRC: '/dev/null' };
    for (const key of ['STY', 'WINDOW', 'SCREENCAP', 'TERMCAP']) delete env[key];
    function run(args, listing = false) {
        const p = spawnSync(screen, ['-c', '/dev/null', ...args], {
            cwd: workspace, env: listing ? { ...env, LC_ALL: 'C' } : env,
            encoding: 'utf8', stdio: listing ? 'pipe' : 'inherit',
        });
        if (p.error) throw p.error;
        if (p.signal || (!listing && p.status !== 0)) throw new Error('screen failed; check status');
        return p.stdout;
    }
    function find() {
        // macOS screen 4.00 exits 1 even when -ls succeeds. Match one exact socket.
        const listing = run(['-ls', name], true);
        if (listing.includes('No Sockets found in ' + dir + '.')) return null;
        const lines = listing.split('\n').filter(line => line.includes('.' + name));
        const match = lines.length === 1 && lines[0].match(/^\s*(\d+\.(\S+))\s+.*\((Attached|Detached)\)\s*$/);
        if (!match || match[2] !== name || !listing.includes(' in ' + dir + '.')) {
            throw new Error('ambiguous, stale or unavailable screen session');
        }
        return { socket: match[1], state: match[3].toLowerCase() };
    }
    if (action === 'status') {
        const current = find();
        console.log(session, current?.state ?? 'stopped', current?.socket ?? name);
        return;
    }
    let current;
    if (action === 'start') {
        // Screen permits duplicate names. Serialize creation, not the interactive attachment.
        const lock = join(dir, '.' + name + '.starting');
        mkdirSync(lock, { mode: 0o700 });
        try {
            if (find()) throw new Error('already running; use attach or takeover');
            run(['-U', '-dmS', name, binary(), '--runtime', 'console', '--ask', '--session-name', session]);
            for (let i = 0; i < 40 && !current; i++) {
                await delay(50);
                current = find();
            }
        } finally {
            rmdirSync(lock);
        }
    } else {
        current = find();
    }
    if (!current) throw new Error('no running console; use start explicitly');
    if (current.state === 'attached' && action !== 'takeover') throw new Error('already attached; use takeover');
    run(['-U', '-A', ...(action === 'takeover' ? ['-d'] : []), '-r', current.socket]);
}

main(process.argv.slice(2)).catch(error => {
    console.error('fleet console: ' + error.message);
    process.exitCode = 1;
});
