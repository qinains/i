import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { compareMaps, main, parseMap, sourceAudit } from './coverage_diff.mjs';
import { census } from './workspace_coverage.mjs';

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'coverage-fixture-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const old = join(root, 'old'), current = join(root, 'new');
  for (const path of [old, current]) mkdirSync(path);
  return { root, old, current };
}

function record(file, lines, branches = '') {
  return ['SF:' + file, ...lines.map((hit, i) => 'DA:' + (i + 1) + ',' + hit), branches,
    'BRF:8', 'BRH:4', 'end_of_record', ''].join('\n');
}

test('counts complete branches separately from comparable identities including shifted and lost hits', t => {
  const { old, current } = fixture(t);
  writeFileSync(join(old, 'a.rs'), 'removed\nkeep\nold\nsecond\nlast\n');
  writeFileSync(join(current, 'a.rs'), 'keep\nchanged\nadded\nsecond\nlast\n');
  writeFileSync(join(current, 'fresh.rs'), 'one\ntwo\n');
  const a = parseMap(record('a.rs', [1, 0, 0, 1, 0], 'BRDA:2,0,0,-\nBRDA:4,0,1,1') +
    record('gone.rs', [1]), old);
  const b = parseMap(record('a.rs', [1, 1, 0, 0, 0],
    'DA:5,2\nBRDA:1,0,0,2\nBRDA:4,0,1,-\nBRDA:5,1,1,1') + record('fresh.rs', [0, 2]), current);
  const { files, total, critical } = compareMaps(a, b, old, current, { critical: ['a.rs', 'a*.rs'] });
  assert.deepEqual(total.patch, { hits: 2, lines: 4 });
  assert.deepEqual(total.lines, { before: 1, after: 2, count: 3, gain: 2, loss: 1 });
  assert.deepEqual(total.branches, { before: 1, after: 1, count: 2, gain: 1, loss: 1 });
  assert.deepEqual(files['a.rs'].missed, [3]);
  assert.deepEqual(files['a.rs'].lost, [4, '4,0,1']);
  assert.equal(files['gone.rs'].only, 'before');
  assert.equal(files['fresh.rs'].only, 'after');
  assert.deepEqual(critical.critical.files, ['a.rs']);
  assert.deepEqual(total.after, { hits: 4, lines: 7, taken: 8, branches: 16 });
  assert.equal(total.before.lines, 6);
});

test('a changed source without a map is not a passing patch and manifests cannot silently disappear', t => {
  const { old, current } = fixture(t);
  for (const dir of [old, current]) {
    writeFileSync(join(dir, 'same.rs'), 'not mapped');
    writeFileSync(join(dir, 'new.rs'), dir);
  }
  mkdirSync(join(current, 'target'));
  writeFileSync(join(current, 'target/dependency.rs'), 'dependency');
  writeFileSync(join(current, 'fresh.rs'), 'fresh');
  writeFileSync(join(current, 'mapped.rs'), 'mapped');
  assert.deepEqual(sourceAudit(old, current, new Set(['mapped.rs'])), {
    unmapped: ['fresh.rs', 'new.rs', 'same.rs'], changedUnmapped: ['fresh.rs', 'new.rs'],
  });
  const list = census(['Cargo.toml', 'other/Cargo.toml', 'src/main.rs', 'package.json', 'ui/s.spec.mjs', 'test_abc.py'], [{ directory: '' }]);
  assert.deepEqual(list.unplanned, ['other/Cargo.toml']);
  assert.deepEqual(list.scripts, ['package.json', 'ui/s.spec.mjs', 'test_abc.py']);
  assert.deepEqual(list.rust, ['src/main.rs']);
});

test('relocated reports verify baseline metadata and never overwrite earlier evidence', t => {
  const { root, old, current } = fixture(t);
  const cfg = { root: '/compiled', compiler: 'rust', llvm: 'llvm', plan: {}, programs: [], targets: [], host: [] };
  for (const dir of [old, current]) {
    writeFileSync(join(dir, 'a.rs'), 'unchanged');
    writeFileSync(join(dir, 'summary.json'), JSON.stringify(cfg));
    writeFileSync(join(dir, 'workspace.lcov'), record('/compiled/a.rs', [dir === old ? 0 : 1]));
  }
  const args = ['--before', old, '--after', current, '--old-source', old, '--new-source', current, '--out', join(root, 'diff.json')];
  assert.throws(() => main([]), /Usage/);
  assert.equal(main(args).total.lines.gain, 1);
  assert.throws(() => main(args), /EEXIST/);
  writeFileSync(join(current, 'summary.json'), JSON.stringify({ ...cfg, compiler: 'other' }));
  assert.throws(() => main(args), /Incompatible/);
  assert.throws(() => parseMap(record('../vendor.rs', [1]), root), /No coverage/);
  const item = record('same.rs', [1]);
  assert.throws(() => parseMap(item + item, root), /Repeated source/);
  assert.throws(() => parseMap(item.replace('BRH:4', 'BRH:9'), root), /Invalid branch/);
});
