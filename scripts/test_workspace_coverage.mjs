import assert from 'node:assert/strict';
import { test } from 'node:test';
import { join } from 'node:path';
import { caseList, compare, inventory, main, summarize, testResult, verifyRun } from './workspace_coverage.mjs';

test('requires explicit fresh output and a matching LLVM toolchain', () => {
  assert.throws(() => main([]), /Usage/);
  assert.throws(() => main(['--out', '.', '--llvm', '.']), /EEXIST/);
});

if (process.env.I_COVERAGE_E2E_OUT) {
  test('instrument and run the offline Rust workspace', () => {
    const args = ['--out', process.env.I_COVERAGE_E2E_OUT, '--llvm', process.env.I_COVERAGE_LLVM];
    if (process.env.I_COVERAGE_BASE) args.push('--baseline', process.env.I_COVERAGE_BASE);
    const summary = main(args);
    assert.ok(summary.total.hits > 0 && summary.total.taken > 0);
    assert.ok(Object.values(summary.byPackage).every(pkg => pkg.lines > 0));
  });
}

const root = join(process.cwd(), 'example');
const binary = { name: 'i', kind: ['bin'], src_path: join(root, 'main.rs') };
const core = { name: 'core', kind: ['lib'], src_path: join(root, 'modules/core/lib.rs') };
const unused = { name: 'extra', kind: ['test'], src_path: join(root, 'tests/extra.rs') };
const pkg = (id, directory, ...targets) => ({
  name: id, id, manifest_path: join(root, directory, 'Cargo.toml'), targets,
});
const metadata = {
  packages: [pkg('i', '', binary, unused), { ...pkg('core', 'modules/core', core), standalone: true }, pkg('vendor', '', binary)],
  workspace_members: ['i', 'core'],
};
const artifacts = [false, true].map(value => ({
  package_id: 'i', target: binary, executable: value ? 'driver' : 'program', profile: { test: value },
}));
const targets = inventory(metadata, artifacts, root);

test('distinguishes program and libtest; keeps non-executed suites visible', () => {
  assert.equal(targets.length, 3);
  const bin = targets.find(t => t.id === 'i.bin.i');
  assert.deepEqual(bin.binaries, ['program', 'driver']);
  assert.equal(bin.test, 'driver');
  assert.equal(bin.program, true);
  assert(!targets.find(t => t.target === 'extra').test);
});

test('records names, not just counts, including excluded and ignored tests', () => {
  const all = 'storage::one: test\nslow: test\nother: test\n';
  const ignored = 'slow: test\n';
  assert.deepEqual(caseList(all, ignored), {
    selected: ['storage::one', 'other'], ignored: ['slow'], filtered: [],
  });
  assert.deepEqual(caseList(all, ignored, ['other']), {
    selected: ['other'], ignored: [], filtered: ['storage::one', 'slow'],
  });
  assert.throws(() => caseList(all, ignored, ['missing']), /unknown/);
  assert.throws(() => caseList(all, ignored, ['other', 'other']), /Duplicate/);
});

test('counts top-level results, not child summaries or silently missing exact filters', () => {
  const summary = n => 'test result: ok. ' + n + ' passed; 0 failed; 1 ignored; 0 measured; 3 filtered out;\n';
  const log = summary(1) + summary(2);
  assert.deepEqual(testResult(log, ['a', 'b']), { passed: 2, ignored: 1, filtered: 3 });
  assert.throws(() => testResult(log, ['typo']), /incomplete/);
  assert.throws(() => testResult('truncated'), /incomplete/);
  assert.throws(() => testResult(log + 'test result: FAILED. 0 passed; 1 failed;\n'), /incomplete/);
  assert.throws(() => testResult(log + 'LLVM Profile Error: Failed to write file: File too large\n'), /LLVM Profile/);
});

test('a failed or uninstrumented run cannot hide behind another suite', () => {
  const suite = { id: 'i.test.extra', target: 'extra', kind: 'test', status: 'ok' };
  const filters = { extra: ['sample'] };
  const raw = ['i.test.extra-5.profraw'];
  verifyRun([suite], filters, raw);
  assert.throws(() => verifyRun([], filters, raw), /Missing selected suite/);
  assert.throws(() => verifyRun([{ ...suite, status: 'failed' }], {}, raw), /Failed suite/);
  assert.throws(() => verifyRun([suite], filters, ['i.test.else-5.profraw']), /Missing profile/);
  assert.throws(() => verifyRun([suite], filters, ['i.test.extra-other-5.profraw']), /Missing profile/);
});

function record(file, lines = 'DA:1,0\nDA:1,3\nDA:2,0') {
  return ['SF:' + join(root, file), lines, 'BRF:4', 'BRH:2', 'end_of_record', ''].join('\n');
}
const inputs = record('../vendor.rs') + record('main.rs') + record('modules/core/lib.rs', 'DA:1,1');

test('counts each line once, uses LLVM branch totals, assigns the deepest owning package', () => {
  const s = summarize(inputs, root, targets);
  assert.deepEqual(s.total, { hits: 2, lines: 3, taken: 4, branches: 8 });
  assert.deepEqual(s.byPackage.i, { hits: 1, lines: 2, taken: 2, branches: 4 });
  assert.equal(s.byPackage.core.lines, 1);
  assert.deepEqual(s.scopes.workspace, s.byPackage.i);
  assert.deepEqual(s.scopes.standalone, s.byPackage.core);
  assert.deepEqual(summarize(record('main.rs'), root, targets).missingPackages, ['core']);
  assert.deepEqual(s.unmapped, ['i.test.extra']);
});

test('missing, inconsistent and duplicate maps cannot produce passing evidence', () => {
  for (const data of ['', record('../dependency.rs'), inputs + record('main.rs'),
    inputs.replaceAll('BRH:2', 'BRH:5'), inputs.replaceAll('BRF:4', '')]) {
    assert.throws(() => summarize(data, root, targets));
  }
});

test('delta includes denominator growth and requires a compatible baseline', () => {
  const cfg = { compiler: 'rust', llvm: 'LLVM', plan: { tests: ['sample'] }, targets: [['i.bin.i', 'ok']] };
  const before = { ...cfg, ...summarize(inputs, root, targets) };
  const after = { ...cfg, ...summarize(inputs + record('other.rs'), root, targets) };
  assert.deepEqual(compare(before, after).total, { hits: 1, lines: 2, taken: 2, branches: 4 });
  assert.equal(compare(before, after).byPackage.core.lines, 0);
  assert.throws(() => compare({ ...before, total: {} }, after), /Invalid coverage counter/);
  for (const field of Object.keys(cfg)) {
    assert.throws(() => compare(before, { ...after, [field]: 'changed' }), /Incompatible/);
  }
});
