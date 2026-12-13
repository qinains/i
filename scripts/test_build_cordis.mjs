import assert from 'node:assert/strict';
import {test} from 'node:test';
import {spawnSync} from 'node:child_process';
import {cp, mkdtemp, readFile, rm, writeFile, mkdir} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL, fileURLToPath} from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const script = join(root, 'scripts/build_cordis.mjs');
function run(args = [], cwd = root) {
  return spawnSync(process.execPath, [script, ...args], {cwd, encoding: 'utf8'});
}
async function scratch(t) {
  const path = await mkdtemp(join(tmpdir(), 'cordis-build-'));
  t.after(() => rm(path, {recursive: true, force: true}));
  return path;
}

async function checkFixture(dir) {
  for (const path of ['package.json', 'package-lock.json', 'node_modules/cordis/package.json', 'node_modules/cosmokit/package.json']) {
    const target = join(dir, 'clients/web/app', path);
    await mkdir(resolve(target, '..'), {recursive: true});
    await cp(join(root, 'clients/web/app', path), target);
  }
}

test('rejects_wrong_installed_version', async t => {
  const dir = await scratch(t);
  await checkFixture(dir);
  const before = run(['--root', dir, '--check']);
  assert.equal(before.status, 0, before.stderr);
  await writeFile(join(dir, 'clients/web/app/node_modules/cordis/package.json'), JSON.stringify({name: 'cordis', version: '4.0.0-rc.13'}));
  const after = run(['--root', dir, '--check']);
  assert.notEqual(after.status, 0);
  assert.match(after.stderr, /Expected installed cordis@4\.0\.0-rc\.15/u);
});

test('rejects_lock_without_integrity', async t => {
  const dir = await scratch(t);
  await checkFixture(dir);
  const path = join(dir, 'clients/web/app/package-lock.json');
  const lock = JSON.parse(await readFile(path, 'utf8'));
  delete lock.packages['node_modules/cordis'].integrity;
  await writeFile(path, JSON.stringify(lock));
  const result = run(['--root', dir, '--check']);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /Unexpected npm lock entry for cordis/u);
});

test('bundle_has_no_bare_imports_and_is_reproducible', async t => {
  const dir = await scratch(t);
  const result = run(['--outdir', dir]);
  assert.equal(result.status, 0, result.stderr);
  const bytes = await readFile(join(dir, 'cordis.js'));
  const {Context, Service} = await import(pathToFileURL(join(dir, 'cordis.js')));
  const ctx = new Context();
  class Counter extends Service {
    constructor(ctx) { super(ctx, 'counter'); this.value = 0; }
    increase() { return this.ctx.effect(() => { this.value++; return () => this.value--; }); }
  }
  const provider = ctx.use(Counter);
  await provider.await();
  const consumer = ctx.inject(['counter'], ctx => { ctx.counter.increase(); });
  await consumer.await();
  assert.equal(ctx.counter.value, 1);
  await consumer.dispose();
  assert.equal(ctx.counter.value, 0);
  await provider.dispose();
  assert.equal(run(['--outdir', dir]).status, 0);
  assert.deepEqual(await readFile(join(dir, 'cordis.js')), bytes);
});

test('includes_dependency_notices', async t => {
  const dir = await scratch(t);
  const result = run(['--outdir', dir]);
  assert.equal(result.status, 0, result.stderr);
  const notice = await readFile(join(dir, 'NOTICE'), 'utf8');
  const lock = JSON.parse(await readFile(join(root, 'clients/web/app/package-lock.json'), 'utf8'));
  assert.match(notice, /Cordis 4\.0\.0-rc\.15/u);
  assert.ok(notice.includes(lock.packages['node_modules/cordis'].integrity));
  assert.match(notice, /cosmokit 1\.8\.1/u);
  assert.match(notice, /Permission is hereby granted/u);
  const upstreamLicense = await readFile(join(root, 'third_party/licenses/cordis-MIT.txt'), 'utf8');
  const cosmokitLicense = await readFile(join(root, 'clients/web/app/node_modules/cosmokit/LICENSE'), 'utf8');
  assert.ok(notice.includes(upstreamLicense.trim()));
  assert.ok(notice.includes(cosmokitLicense.trim()));
});

test('export_rebuilds_without_reference_checkout', {timeout: 120_000}, async t => {
  const dir = await scratch(t);
  await mkdir(join(dir, 'scripts'), {recursive: true});
  await mkdir(join(dir, 'clients/web/app'), {recursive: true});
  for (const name of ['build_cordis.mjs', 'export_release.py']) {
    await cp(join(root, 'scripts', name), join(dir, 'scripts', name));
  }
  await cp(join(root, 'third_party/licenses'), join(dir, 'third_party/licenses'), {recursive: true});
  for (const name of ['package.json', 'package-lock.json']) await cp(join(root, 'clients/web/app', name), join(dir, 'clients/web/app', name));
  // Exercise the exporter rather than building directly from this checkout.
  const exported = spawnSync('python3', ['scripts/export_release.py'], {cwd: dir, encoding: 'utf8'});
  assert.equal(exported.status, 0, exported.stderr);
  const snapshot = resolve(dir, 'dist/release-source');
  const installed = spawnSync('npm', ['ci', '--prefix', 'clients/web/app', '--no-audit', '--no-fund'], {cwd: snapshot, encoding: 'utf8', timeout: 90_000});
  assert.equal(installed.status, 0, installed.stderr);
  const built = spawnSync(process.execPath, ['scripts/build_cordis.mjs'], {cwd: snapshot, encoding: 'utf8'});
  assert.equal(built.status, 0, built.stderr);
  assert.deepEqual(await readFile(join(snapshot, 'clients/web/app/plugins/vendor/cordis.js')), await readFile(join(root, 'clients/web/app/plugins/vendor/cordis.js')));
});
