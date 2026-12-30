// Contrast two public snapshots, not the user's index or a mutable working copy.
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync, realpathSync, writeFileSync } from 'node:fs';
import { dirname, isAbsolute, join, matchesGlob, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const modules = JSON.parse(readFileSync(new URL('coverage_modules.json', import.meta.url)));
const seven = ['i_agent', 'i_context_budget', 'i_policy', 'i_protocol', 'i_services', 'i_session', 'i_terminal'];

export function parseMap(text, base) {
  const files = new Map();
  for (const record of text.split('end_of_record')) {
    const path = record.match(/^SF:(.+)$/m)?.[1];
    if (!path) continue;
    const file = relative(base, resolve(base, path));
    if (!file || isAbsolute(file) || file === '..' || file.startsWith('..' + sep)) continue;
    if (files.has(file)) throw new Error('Repeated source; use one merged export: ' + file);
    const da = new Map(), br = new Map();
    for (const [, line, count] of record.matchAll(/^DA:(\d+),(\d+)/gm)) {
      da.set(+line, da.get(+line) || Number(count) > 0);
    }
    for (const [, line, block, index, count] of record.matchAll(/^BRDA:(\d+),(\d+),(\d+),(-|\d+)$/gm)) {
      const key = [line, block, index].join(',');
      br.set(key, br.get(key) || Number(count) > 0);
    }
    const branches = Number(record.match(/^BRF:(\d+)$/m)?.[1]);
    const taken = Number(record.match(/^BRH:(\d+)$/m)?.[1]);
    if (!Number.isSafeInteger(branches) || !Number.isSafeInteger(taken) || taken > branches) {
      throw new Error('Invalid branch counters: ' + file);
    }
    // BRDA is a partial set of comparable IDs, not LLVM's full branch denominator.
    const totals = { hits: [...da.values()].filter(Boolean).length, lines: da.size, taken, branches };
    files.set(file, { da, br, totals });
  }
  if (!files.size) throw new Error('No coverage in ' + base);
  return files;
}

function lineMap(oldFile, newFile) {
  if (!existsSync(oldFile)) return () => null;
  if (readFileSync(oldFile).equals(readFileSync(newFile))) return n => n;
  const diff = spawnSync('git', ['diff', '--no-index', '--no-ext-diff', '--no-textconv', '--no-renames',
    '--unified=0', '--inter-hunk-context=0', '--', oldFile, newFile], { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 });
  if (diff.status !== 1) throw diff.error ?? new Error(diff.stderr || 'Cannot diff ' + newFile);
  const edits = [...diff.stdout.matchAll(/^@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/gm)]
    .map(([, removed = '1', start, added = '1']) => [+removed, +start, +added]);
  if (!edits.length) throw new Error('No text hunks for ' + newFile);
  return n => {
    let offset = 0;
    for (const [removed, start, added] of edits) {
      if (n < start || (!added && n === start)) break;
      if (n < start + added) return null;
      offset += removed - added;
    }
    return n + offset;
  };
}

const empty = () => ({ hits: 0, lines: 0, taken: 0, branches: 0 });
const common = () => ({ before: 0, after: 0, count: 0, gain: 0, loss: 0 });
function counters() {
  return { before: empty(), after: empty(), patch: { hits: 0, lines: 0 }, lines: common(), branches: common() };
}

export function aggregate(rows) {
  const out = counters();
  for (const row of rows) {
    for (const group of Object.keys(out)) {
      for (const key of Object.keys(out[group])) out[group][key] += row[group][key];
    }
  }
  return out;
}

export function compareMaps(before, after, oldSource, newSource, groups = modules) {
  const files = {};
  for (const file of new Set([...before.keys(), ...after.keys()])) {
    const a = before.get(file), b = after.get(file);
    const row = files[file] = { ...counters(), missed: [], lost: [], gained: [] };
    if (a) row.before = a.totals;
    if (!a || !b) row.only = a ? 'before' : 'after';
    if (!b) continue;
    row.after = b.totals;
    const old = lineMap(join(oldSource, file), join(newSource, file));
    for (const kind of ['da', 'br']) {
      const tally = kind === 'da' ? row.lines : row.branches;
      for (const [key, hit] of b[kind]) {
        const [line, ...rest] = String(key).split(',');
        const mapped = old(+line);
        if (mapped === null) {
          if (kind === 'da') {
            row.patch.lines++;
            row.patch.hits += Number(hit);
            if (!hit) row.missed.push(+line);
          }
          continue;
        }
        const oldKey = kind === 'da' ? mapped : [mapped, ...rest].join(',');
        if (!a?.[kind].has(oldKey)) continue;
        const was = a[kind].get(oldKey);
        tally.before += Number(was);
        tally.after += Number(hit);
        tally.count++;
        if (was !== hit) {
          tally[hit ? 'gain' : 'loss']++;
          row[hit ? 'gained' : 'lost'].push(key);
        }
      }
    }
  }
  const critical = {};
  for (const [name, patterns] of Object.entries(groups)) {
    const selected = Object.keys(files).filter(file => patterns.some(pattern => matchesGlob(file, pattern)));
    critical[name] = { ...aggregate(selected.map(file => files[file])), files: selected };
  }
  return { total: aggregate(Object.values(files)), critical, files };
}

// Run on an exported source-only tree. Never descend into build, profile or dependency directories.
export function publicFiles(root) {
  const names = [];
  function walk(dir) {
    for (const entry of readdirSync(join(root, dir), { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) {
        if (!['.git', '.i', 'target', 'dist', 'node_modules', 'test-results', 'playwright-report'].includes(entry.name)) walk(path);
      } else if (entry.isFile()) names.push(path);
    }
  }
  walk('');
  return names.sort();
}

export function sourceAudit(oldRoot, newRoot, covered, pattern = /\.rs$/) {
  const unmapped = [], changedUnmapped = [];
  for (const path of publicFiles(newRoot).filter(file => pattern.test(file))) {
    if (covered.has(path)) continue;
    unmapped.push(path);
    const prev = join(oldRoot, path);
    if (!existsSync(prev) || !readFileSync(prev).equals(readFileSync(join(newRoot, path)))) changedUnmapped.push(path);
  }
  return { unmapped, changedUnmapped };
}

function load(path, source, prefix, scope) {
  const dir = path.endsWith('.lcov') ? dirname(path) : path;
  const manifest = join(dir, scope === 'workspace' ? 'summary.json' : 'views.json');
  const config = existsSync(manifest) ? JSON.parse(readFileSync(manifest)) : {};
  const names = scope === 'seven' ? seven : [scope];
  const lcov = path.endsWith('.lcov') ? [path] : names.map(name => join(dir, name + '.lcov'));
  const map = parseMap(lcov.map(file => readFileSync(file, 'utf8')).join('\n'), prefix || config.root || realpathSync(source));
  return { config, map };
}

export function main(args = process.argv.slice(2)) {
  const keys = ['before', 'after', 'old-source', 'new-source', 'out', 'old-root', 'new-root', 'scope'];
  const { values: v } = parseArgs({ args, options: Object.fromEntries(keys.map(k => [k, { type: 'string' }])) });
  if (keys.slice(0, 5).some(k => !v[k])) throw new Error('Usage: --before DIR --after DIR --old-source DIR --new-source DIR --out FILE [--scope workspace|seven|i|i_process] [--old-root PREFIX --new-root PREFIX]');
  const scope = v.scope ?? 'workspace';
  const before = load(v.before, v['old-source'], v['old-root'], scope);
  const after = load(v.after, v['new-source'], v['new-root'], scope);
  const missingMetadata = [];
  for (const key of scope === 'workspace' ? ['compiler', 'llvm', 'plan', 'targets', 'programs', 'host'] : ['compiler', 'llvm']) {
    if (!before.config[key] || !after.config[key]) missingMetadata.push(key);
    else if (JSON.stringify(before.config[key]) !== JSON.stringify(after.config[key])) {
      throw new Error('Incompatible baseline: ' + key);
    }
  }
  const report = compareMaps(before.map, after.map, v['old-source'], v['new-source']);
  if (scope === 'workspace') report.audit = sourceAudit(v['old-source'], v['new-source'], after.map);
  writeFileSync(v.out, JSON.stringify({ scope, missingMetadata, ...report }, null, 2) + '\n', { flag: 'wx' });
  console.log(scope, report.total, { missingMetadata, changedUnmapped: report.audit?.changedUnmapped });
  return report;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
