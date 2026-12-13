import {readFile, mkdir, writeFile} from 'node:fs/promises';
import {createRequire} from 'node:module';
import {join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {parseArgs} from 'node:util';

const {values} = parseArgs({options: {
  root: {type: 'string', default: fileURLToPath(new URL('../', import.meta.url))},
  outdir: {type: 'string'},
  check: {type: 'boolean', default: false},
}});
const root = resolve(values.root);
const web = join(root, 'clients/web/app');
const modules = join(web, 'node_modules');
const require = createRequire(join(web, 'package.json'));
const json = async path => JSON.parse(await readFile(path, 'utf8'));
const manifest = await json(join(web, 'package.json'));
const lock = await json(join(web, 'package-lock.json'));
const release = '4.0.0-rc.15';
const source = 'https://github.com/cordiverse/cordis/blob/09f7b8f857b75aab7034398b69d943f46e61eba5/LICENSE';

async function verify(name, version) {
  const entry = lock.packages?.['node_modules/' + name];
  if (manifest.devDependencies?.[name] !== version || entry?.version !== version
    || entry.resolved !== `https://registry.npmjs.org/${name}/-/${name}-${version}.tgz`
    || !/^sha512-[A-Za-z0-9+/]{86}==$/.test(entry.integrity ?? '')) {
    throw new Error(`Unexpected npm lock entry for ${name}@${version}`);
  }
  const installed = await json(join(modules, name, 'package.json'));
  if (installed.name !== name || installed.version !== version) {
    throw new Error(`Expected installed ${name}@${version}; run npm ci --prefix clients/web/app`);
  }
  return entry;
}

const cordis = await verify('cordis', release);
const cosmokit = await verify('cosmokit', '1.8.1');
if (values.check) {
  process.stdout.write(`Cordis ${release}: npm pin and installed version verified\n`);
} else {
  const {build} = require('esbuild');
  const output = resolve(values.outdir ?? join(web, 'plugins/vendor'));
  const result = await build({
    absWorkingDir: root, entryPoints: [require.resolve('cordis')],
    outfile: join(output, 'cordis.js'), bundle: true, platform: 'browser', format: 'esm',
    target: 'es2022', write: false, metafile: true, legalComments: 'none',
    banner: {js: `// Cordis ${release} (npm); licenses and provenance: ./NOTICE`},
  });
  for (const item of Object.values(result.metafile.outputs)) {
    if (item.imports.some(imported => imported.external)) throw new Error('Cordis bundle has external runtime imports');
  }
  const inputs = Object.keys(result.metafile.inputs);
  if (inputs.some(path => !/^clients\/web\/app\/node_modules\/(cordis|cosmokit)\//.test(path))) {
    throw new Error('Unexpected Cordis bundle dependency; update third-party notices');
  }
  const license = await readFile(join(root, 'third_party/licenses/cordis-MIT.txt'), 'utf8');
  const dependencyLicense = await readFile(join(modules, 'cosmokit/LICENSE'), 'utf8');
  const notice = `Cordis ${release}\n${cordis.resolved}\nIntegrity: ${cordis.integrity}\nLicense source: ${source}\n\n${license.trim()}\n\ncosmokit 1.8.1\n${cosmokit.resolved}\nIntegrity: ${cosmokit.integrity}\n\n${dependencyLicense.trim()}\n`;
  await mkdir(output, {recursive: true});
  for (const file of result.outputFiles) await writeFile(file.path, file.contents);
  await writeFile(join(output, 'NOTICE'), notice);
  process.stdout.write('Cordis browser bundle and notices generated\n');
}
