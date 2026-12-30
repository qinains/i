// Offline Rust coverage for an isolated public source checkout. Never runs ignored tests.
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { parseMap, publicFiles } from './coverage_diff.mjs';

const script = fileURLToPath(import.meta.url);
const reference = JSON.parse(readFileSync(new URL('workspace_coverage.json', import.meta.url)));
const root = realpathSync(join(dirname(script), '..'));
const save = (path, value) => writeFileSync(path, JSON.stringify(value, null, 2) + '\n');

export function exec(command, args, cwd, env, log) {
  const result = spawnSync(command, args, {
    cwd, env, encoding: 'utf8', maxBuffer: 128 * 1024 * 1024, timeout: 600_000,
  });
  if (log) writeFileSync(log, (command === 'cargo' ? '' : result.stdout ?? '') + (result.stderr ?? ''));
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error([command, result.signal || result.status, result.stdout.slice(-3000), result.stderr.slice(-3000)].join('\n'));
  }
  return result;
}

export function testResult(log, selected, stderr = '') {
  const profileError = (log + stderr).match(/LLVM Profile (?:Error|Warning):[^\n]*/);
  if (profileError) throw new Error(profileError[0]);
  // A test may itself launch a filtered libtest child. Only the last summary is authoritative.
  const last = [...log.matchAll(/^test result: (.+)$/gm)].at(-1);
  const row = last?.[1].match(/^ok\. (\d+) passed; 0 failed; (\d+) ignored; \d+ measured; (\d+) filtered out;/);
  if (!row || (selected && Number(row[1]) !== selected.length)) throw new Error('Missing or incomplete test result');
  return { passed: +row[1], ignored: +row[2], filtered: +row[3] };
}

export function caseList(list, ignored, filter) {
  const names = s => [...s.matchAll(/^(.+): test$/gm)].map(m => m[1]);
  const tests = names(list);
  const skipped = names(ignored);
  const selected = filter ?? tests;
  if (new Set(tests).size !== tests.length || new Set(selected).size !== selected.length ||
      [...skipped, ...selected].some(name => !tests.includes(name))) {
    throw new Error('Duplicate or unknown test name');
  }
  return {
    selected: selected.filter(name => !skipped.includes(name)),
    ignored: skipped.filter(name => selected.includes(name)),
    filtered: tests.filter(name => !selected.includes(name)),
  };
}

export function inventory(metadata, artifacts, base) {
  const packages = metadata.packages.filter(p => metadata.workspace_members.includes(p.id));
  return packages.flatMap(pkg => pkg.targets.map(target => {
    const id = [pkg.name, target.kind[0], target.name].join('.');
    const builds = artifacts.filter(a => a.package_id === pkg.id && a.target.name === target.name &&
      a.target.kind[0] === target.kind[0] && a.executable);
    const test = builds.find(a => a.profile.test);
    return {
      id, package: pkg.name, target: target.name, kind: target.kind[0],
      scope: pkg.standalone ? 'standalone' : 'workspace',
      directory: relative(base, dirname(pkg.manifest_path)), source: relative(base, target.src_path),
      test: test?.executable, binaries: builds.map(a => a.executable),
      program: builds.some(a => !a.profile.test), features: target['required-features'] ?? [],
    };
  })).sort((a, b) => a.id.localeCompare(b.id));
}

export function verifyRun(targets, filters, raw) {
  for (const name of Object.keys(filters)) {
    if (!targets.some(t => t.kind === 'test' && t.target === name && t.status === 'ok')) {
      throw new Error('Missing selected suite: ' + name);
    }
  }
  for (const t of targets) {
    if (t.status === 'failed') throw new Error('Failed suite: ' + t.id + '; see targets.json');
    if (t.status === 'ok' && !raw.some(f => f.startsWith(t.id + '-') &&
        /^\d+(?:_\d+)?\.profraw$/.test(f.slice(t.id.length + 1)))) {
      throw new Error('Missing profile: ' + t.id);
    }
  }
}

function exportProfile(out, label, profiles, objects, env, llvm) {
  if (!profiles.length || !objects.length) throw new Error('No profiles or objects: ' + label);
  const profile = join(out, label + '.profdata');
  const merge = exec(join(llvm, 'llvm-profdata'), ['merge', '-sparse', ...profiles, '-o', profile], root, env);
  if (merge.stderr) throw new Error(merge.stderr);
  // Let LLVM resolve overlapping objects, never add per-driver hit counts.
  const args = ['export', '-format=lcov', '-skip-functions', '-instr-profile=' + profile,
    objects[0], ...objects.slice(1).flatMap(file => ['-object', file])];
  const data = exec(join(llvm, 'llvm-cov'), args, root, env);
  if (data.stderr) throw new Error(data.stderr);
  writeFileSync(join(out, label + '.lcov'), data.stdout);
  return data.stdout;
}

export function collect(out, metadata, artifacts, env, llvm, baseline, plan = reference) {
  const targets = inventory(metadata, artifacts, root);
  const objects = [...new Set(targets.flatMap(t => t.binaries))];
  const raw = join(out, 'raw');
  mkdirSync(raw);
  const results = [];
  for (const { test, binaries, ...t } of targets) {
    const item = { ...t, status: 'not run' };
    results.push(item);
    if (!test) {
      item.reason = t.kind === 'bench' ? 'benchmark' : 'not built for this plan or platform';
      continue;
    }
    const filter = t.kind === 'test' && plan.filters[t.target];
    const args = ['--test-threads=3', ...(filter ? ['--exact', ...filter] : [])];
    console.log(t.id);
    try {
      const cwd = join(root, t.directory);
      const list = extra => exec(test, ['--list', '--format=terse', ...extra], cwd, {
        ...env, LLVM_PROFILE_FILE: join(env.TMPDIR, 'list-%m.profraw'),
      }).stdout;
      item.cases = caseList(list([]), list(['--ignored']), filter || undefined);
      const run = exec(test, args, cwd, {
        ...env, LLVM_PROFILE_FILE: join(raw, t.id + '-%2m.profraw'),
      }, join(out, t.id + '.log'));
      const counts = testResult(run.stdout, item.cases.selected, run.stderr);
      if (counts.filtered !== item.cases.filtered.length || counts.ignored !== item.cases.ignored.length) {
        throw new Error('Test census does not match libtest: ' + t.id);
      }
      Object.assign(item, counts, { status: 'ok' });
    } catch (error) {
      item.status = 'failed';
      item.reason = error.message;
      console.error(t.id, error.message.slice(-500));
    }
  }
  save(join(out, 'targets.json'), results);
  const names = readdirSync(raw);
  verifyRun(results, plan.filters, names);
  const profiles = names.filter(name => name.endsWith('.profraw')).map(name => join(raw, name));
  const data = exportProfile(out, 'workspace', profiles, objects, env, llvm);
  const summary = summarize(data, root, results);
  summary.root = root;
  summary.host = [process.platform, process.arch];
  summary.programs = targets.filter(t => t.kind === 'bin').map(t => [t.id, t.program]);
  summary.plan = plan;
  summary.targets = results.map(t => [t.id, t.status]);
  summary.compiler = exec('rustc', ['-Vv'], root, env).stdout;
  summary.llvm = exec(join(llvm, 'llvm-cov'), ['--version'], root, env).stdout;
  save(join(out, 'summary.json'), summary);
  if (baseline) {
    summary.delta = compare(JSON.parse(readFileSync(baseline)), summary);
    save(join(out, 'summary.json'), summary);
  }
  console.log(summary.total);
  return summary;
}

function add(total, row) {
  for (const k of ['hits', 'lines', 'taken', 'branches']) total[k] = (total[k] || 0) + row[k];
  return total;
}

export function summarize(lcov, base, targets) {
  const files = {};
  const directories = [...new Map(targets.map(t => [t.directory, t.package]))]
    .sort(([a], [b]) => b.length - a.length);
  for (const [file, { totals }] of parseMap(lcov, base)) {
    const owner = directories.find(([dir]) => !dir || file.startsWith(dir + sep))?.[1];
    if (!owner) throw new Error('No owning package for ' + file);
    files[file] = { owner, ...totals };
  }
  const byPackage = Object.fromEntries([...new Set(targets.map(t => t.package))].map(name => [name, {}]));
  const total = {};
  const scopes = {};
  const scope = new Map(targets.map(t => [t.package, t.scope]));
  for (const row of Object.values(files)) {
    add(byPackage[row.owner], row);
    add(scopes[scope.get(row.owner)] ??= {}, row);
    add(total, row);
  }
  if (!total.lines || !total.branches) throw new Error('Empty workspace line or branch map');
  const unmapped = targets.filter(t => !files[t.source]).map(t => t.id);
  const missingPackages = Object.keys(byPackage).filter(name => !byPackage[name].lines);
  return { total, scopes, byPackage, files, unmapped, missingPackages };
}

export function census(source, targets) {
  const manifests = source.filter(name => /(^|\/)Cargo\.toml$/.test(name));
  const planned = new Set(targets.map(t => join(t.directory, 'Cargo.toml')));
  return {
    manifests, unplanned: manifests.filter(name => !planned.has(name)),
    scripts: source.filter(name => /(^|\/)(package\.json|test[_\.].*\.(mjs|py)|test\.mjs|.*\.(test|spec)\.mjs)$/.test(name)),
    rust: source.filter(name => name.endsWith('.rs')),
    host: [process.platform, process.arch],
    outsideNativeReport: ['benchmarks', 'doctests', 'other OS/CPU targets', 'wasm32', 'browser', 'non-Rust source'],
  };
}

export function compare(before, after) {
  for (const field of ['compiler', 'llvm', 'plan', 'targets', 'programs', 'host']) {
    if (['programs', 'host'].includes(field) && !before[field]) continue;
    if (!before[field] || JSON.stringify(before[field]) !== JSON.stringify(after[field])) {
      throw new Error('Incompatible coverage baseline: ' + field);
    }
  }
  const delta = (a, b) => Object.fromEntries(['hits', 'lines', 'taken', 'branches'].map(k => {
    if (![a[k], b[k]].every(n => Number.isSafeInteger(n) && n >= 0)) throw new Error('Invalid coverage counter: ' + k);
    return [k, b[k] - a[k]];
  }));
  const byPackage = {};
  for (const [name, value] of Object.entries(after.byPackage)) {
    const old = before.byPackage[name];
    byPackage[name] = old?.lines && value.lines ? delta(old, value) : null;
  }
  return { total: delta(before.total, after.total), byPackage };
}

// Preserve the older package/feature groups and export the i executable alone,
// never the integration-test driver, for the real-process comparison.
function views(out, env, cargo, llvm) {
  const selected = JSON.parse(readFileSync(new URL('coverage_cli_reference.json', import.meta.url)));
  const results = {};
  const raw = join(out, 'raw');
  mkdirSync(raw);
  const build = (mode, label, flags) => {
    console.log('Building ' + label);
    // Rustc wrapper paths participate in Cargo's artifact fingerprint; an env-only
    // switch could otherwise reuse a non-instrumented binary.
    const wrapper = join(env.TMPDIR, 'coverage-' + mode + '.sh');
    copyFileSync(cargo.RUSTC_WORKSPACE_WRAPPER, wrapper);
    const args = ['test', '--locked', '--offline', '--no-run', '-j', '5', '--message-format=json-render-diagnostics', ...flags];
    const run = exec('cargo', args, root, { ...cargo, RUSTC_WORKSPACE_WRAPPER: wrapper }, join(out, label + '.build.log'));
    return run.stdout.trim().split('\n').map(line => JSON.parse(line)).filter(a => a.executable);
  };
  const run = (file, label, cases) => {
    const args = cases ? ['--test-threads=2', '--exact', ...cases] : ['--test-threads=3'];
    const result = exec(file, args, root, {
      ...env, LLVM_PROFILE_FILE: join(raw, label + '-%2m.profraw'),
    }, join(out, label + '.log'));
    results[label] = { ...testResult(result.stdout, cases, result.stderr), cases };
    console.log(label, results[label].passed);
    save(join(out, 'views.json'), { root, results });
  };
  const report = (file, label, groups) => {
    const profiles = readdirSync(raw).filter(f => f.endsWith('.profraw') &&
      groups.some(group => f.startsWith(group + '-'))).map(f => join(raw, f));
    exportProfile(out, label, profiles, [file], env, llvm);
  };

  for (const [label, packages, flags] of [
    ['core', ['i-agent', 'i-session', 'i-services', 'i-terminal'], ['--features', 'i-agent/native,i-services/background', '--lib']],
    ['more', ['i-policy', 'i-protocol', 'i-context-budget'], ['--lib']],
    ['unit', ['i'], ['--bin', 'i']],
  ]) {
    const objects = build('unit', label, [...packages.flatMap(name => ['-p', name]), ...flags]);
    for (const pkg of packages) {
      const name = pkg.replaceAll('-', '_');
      const file = objects.find(a => a.target.name === name && a.profile.test).executable;
      run(file, name);
      report(file, name, [name]);
    }
  }

  exec('cargo', ['build', '--locked', '--offline', '--manifest-path', 'tools/test-fixtures/Cargo.toml', '-j', '5'],
    root, { ...cargo, RUSTC_WORKSPACE_WRAPPER: '' }, join(out, 'fixtures.build.log'));
  env.I_TEST_FIXTURE_BIN = join(env.CARGO_TARGET_DIR, 'debug', 'i-test-fixtures');
  const suites = [...Object.keys(selected), 'analysis_cli', 'deployment', 'fleet_maintenance'];
  const objects = build('process', 'cli', ['-p', 'i', ...suites.flatMap(name => ['--test', name])]);
  const program = objects.find(a => a.target.name === 'i' && a.target.kind[0] === 'bin' && !a.profile.test).executable;
  const groups = [];
  for (const suite of suites) {
    const file = objects.find(a => a.target.name === suite && a.target.kind[0] === 'test').executable;
    const list = extra => exec(file, ['--list', '--format=terse', ...extra], root, {
      ...env, LLVM_PROFILE_FILE: join(env.TMPDIR, 'list-%m.profraw'),
    }).stdout;
    const all = caseList(list([]), list(['--ignored']));
    const prior = selected[suite] ?? [];
    const additional = all.selected.filter(name => !prior.includes(name));
    for (const [prefix, cases] of [['reference', prior], ['additional', additional]]) {
      if (!cases.length) continue;
      const label = prefix + '.' + suite;
      run(file, label, cases);
      groups.push(label);
    }
    results[suite] = all;
  }
  report(program, 'i_reference', groups.filter(name => name.startsWith('reference.')));
  report(program, 'i_process', groups);
  save(join(out, 'views.json'), { root, results, compiler: exec('rustc', ['-Vv'], root, env).stdout,
    llvm: exec(join(llvm, 'llvm-cov'), ['--version'], root, env).stdout });
  return results;
}
export function main(args = process.argv.slice(2)) {
  const { values } = parseArgs({ args, options: {
    out: { type: 'string' }, llvm: { type: 'string' }, baseline: { type: 'string' },
    'all-offline': { type: 'boolean' },
    views: { type: 'boolean' },
  } });
  if (!values.out || !values.llvm || (values.views && (values.baseline || values['all-offline']))) {
    throw new Error('Usage: --out NEW_DIR --llvm LLVM_BIN_DIR [--views | --all-offline [--baseline summary.json]]');
  }
  const plan = values['all-offline'] ? { ...reference, tests: ['*'], filters: {}, includePrograms: true } : reference;
  const out = resolve(values.out);
  mkdirSync(out);
  const temp = mkdtempSync(join(tmpdir(), 'icov-'));
  const home = join(temp, 'home');
  mkdirSync(home);
  const env = {
    HOME: home, TMPDIR: temp, PATH: process.env.PATH, LANG: 'en_US.UTF-8',
    RUSTUP_HOME: process.env.RUSTUP_HOME || join(homedir(), '.rustup'),
    CARGO_NET_OFFLINE: 'true', CARGO_TARGET_DIR: join(temp, 'target'),
    CARGO_PROFILE_TEST_DEBUG: '0', CARGO_PROFILE_DEV_DEBUG: '0', CARGO_INCREMENTAL: '0',
  };
  if (process.env.RUSTUP_TOOLCHAIN) env.RUSTUP_TOOLCHAIN = process.env.RUSTUP_TOOLCHAIN;
  const cargo = {
    ...env, CARGO_HOME: process.env.CARGO_HOME || join(homedir(), '.cargo'),
    RUSTC_WORKSPACE_WRAPPER: join(dirname(script), 'workspace_coverage_rustc.sh'),
    RUSTC_BOOTSTRAP: '1', LLVM_PROFILE_FILE: join(temp, 'build-%m.profraw'),
  };
  try {
    if (values.views) return views(out, env, cargo, resolve(values.llvm));
    const source = publicFiles(root);
    const metadata = { packages: [], workspace_members: [] };
    const artifacts = [];
    for (const directory of ['', ...plan.standalone]) {
      const flags = ['--offline', '--locked', '--manifest-path', join(root, directory, 'Cargo.toml')];
      const info = exec('cargo', ['metadata', '--no-deps', '--format-version', '1', ...flags], root, cargo);
      const manifest = JSON.parse(info.stdout);
      metadata.packages.push(...manifest.packages.map(p => ({ ...p, standalone: Boolean(directory) })));
      metadata.workspace_members.push(...manifest.workspace_members);
      save(join(out, 'inventory.json'), inventory(metadata, artifacts, root));
      const features = directory ? [] : ['--features', plan.features];
      const select = directory || plan.includePrograms ? ['--tests'] : ['--lib', '--bins',
        ...plan.tests.flatMap(name => ['--test', name])];
      const build = (command, args) => {
        const name = (directory.replaceAll('/', '.') || 'workspace') + (command === 'test' ? '.build' : '.bins');
        const result = exec('cargo', [command, '--workspace', ...flags, ...features, ...args,
          '-j', '5', '--message-format=json-render-diagnostics'], root, cargo, join(out, name + '.log'));
        artifacts.push(...result.stdout.trim().split('\n').filter(Boolean).map(line => JSON.parse(line)));
      };
      build('test', [...select, '--no-run']);
      if (plan.includePrograms && inventory(manifest, artifacts, root).some(t => t.kind === 'bin' && !t.program)) {
        build('build', ['--bins']);
      }
      save(join(out, 'inventory.json'), inventory(metadata, artifacts, root));
    }
    const catalog = census(source, inventory(metadata, artifacts, root));
    save(join(out, 'census.json'), catalog);
    if (catalog.unplanned.length) throw new Error('Unplanned Rust manifests: ' + catalog.unplanned.join(', '));
    env.I_TEST_FIXTURE_BIN = join(env.CARGO_TARGET_DIR, 'debug', 'i-test-fixtures');
    return collect(out, metadata, artifacts, env, resolve(values.llvm), values.baseline, plan);
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}

if (process.argv[1] && resolve(process.argv[1]) === script) main();
