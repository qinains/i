import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import test from 'node:test';
import {fileURLToPath} from 'node:url';

test('Fleet checklist distinguishes tasks from links and still enforces pins', t => {
    const cwd = mkdtempSync(join(tmpdir(), 'fleet-checklist-'));
    t.after(() => rmSync(cwd, {recursive: true, force: true}));
    mkdirSync(join(cwd, 'docs'));
    const root = fileURLToPath(new URL('../', import.meta.url));
    const plan = 'docs/fleet-autonomy.verify.json';
    const goal = 'docs/fleet-autonomy.goal.md';
    const doc = readFileSync(join(root, goal), 'utf8');
    const pins = JSON.parse(readFileSync(join(root, plan))).pinned_files;
    for (const name of [plan, 'docs/fleet-autonomy.bench.json']) {
        copyFileSync(join(root, name), join(cwd, name));
    }
    const verify = (text, status, message) => {
        writeFileSync(join(cwd, goal), text);
        const run = spawnSync(process.execPath, [join(root, 'scripts/verify_fleet.mjs'), 'checklist'],
            {cwd, encoding: 'utf8', timeout: 10000});
        assert.equal(run.status, status, run.stderr);
        assert.match(run.stderr, message);
    };
    verify(doc + '\n- [guide](help.md)\n', 0, /Fleet/);
    for (const mark of ['x', 'X', ' ']) {
        verify(doc + '\n- [' + mark + '] extra\n', 1, /unexpected checklist item/);
    }
    verify(doc.replace('- [x] 1.1 ', '- [ ] 1.1 '), 1, /incomplete section 1/);
    pins['scripts/check_console.py'] = '0'.repeat(64);
    writeFileSync(join(cwd, plan), JSON.stringify({pinned_files: pins}));
    verify(doc, 1, /pinned verifier changed: check_console.py/);
});
