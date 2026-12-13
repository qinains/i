import test from 'node:test';
import assert from 'node:assert/strict';
import {mkdir,mkdtemp,readFile,rm,writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {pathToFileURL} from 'node:url';
import {inventory} from '../../../../scripts/pwa_inventory.mjs';
import {createHash} from 'node:crypto';
import {languages} from '../locale-index.js';
import {corsDownloads} from '../cors-downloads.js';
const root = new URL('../',import.meta.url);
test('isolated WASM builds use their own worker, hashes and active snippets',async t=>{
    const dir=await mkdtemp(join(tmpdir(),'i-pwa-'));
    t.after(()=>rm(dir,{recursive:true,force:true}));
    const pkg=pathToFileURL(dir+'/');
    for (const id of ['old','new']) {
        await mkdir(new URL(`snippets/${id}/app/`,pkg),{recursive:true});
        await writeFile(new URL(`snippets/${id}/app/platform.js`,pkg),'export {};');
    }
    await writeFile(new URL('i.js',pkg),"import './snippets/new/app/platform.js';");
    const build=async value=>{
        await writeFile(new URL('i_bg.wasm',pkg),value);
        return inventory(root,pkg,['index.html'],new Set(['LICENSE.txt']));
    };
    const first=await build('one'), second=await build('two');
    assert.notEqual(first.version,second.version);
    const manifest=JSON.parse(second.manifest);
    const worker=JSON.parse(second.worker.split('\n')[0].slice('self.HARNESS_BUILD = '.length,-1));
    assert.deepEqual(worker,{version:manifest.version,precache:manifest.precache,lazy:manifest.lazy});
    assert.deepEqual(worker.precache.map(a=>a.url),['index.html','pkg/i.js','pkg/i_bg.wasm','pkg/snippets/new/app/platform.js']);
    assert.equal(worker.precache[2].sha256,createHash('sha256').update('two').digest('hex'));
    assert.deepEqual(first.lazy,second.lazy);
});
test('PWA manifest and content-addressed asset list support relative deployment', async () => {
    const manifest = JSON.parse(await readFile(new URL('manifest.webmanifest',root)));
    assert.equal(manifest.start_url,'./'); assert.equal(manifest.scope,'./'); assert.equal(manifest.display,'standalone');
    const build = JSON.parse(await readFile(new URL('assets.json',root)));
    for (const {code,dir} of languages) {
        const path=code==='en'?'manifest.webmanifest':`manifest.${code}.webmanifest`;
        const localized=JSON.parse(await readFile(new URL(path,root)));
        assert.ok(build.assets.includes(path));
        assert.equal(localized.lang,code);
        assert.equal(localized.dir,dir);
        const catalog=JSON.parse(await readFile(new URL(`../../../locales/web/${code}.json`,root)));
        assert.equal(localized.name,catalog['Harness Browser Workspace']);
        if(code!=='en')assert.deepEqual(JSON.parse(await readFile(new URL(`locale-packs/${code}.json`,root))),catalog);
        for(const field of ['id','start_url','scope','short_name','display','icons'])assert.deepEqual(localized[field],manifest[field]);
    }
    const metadata=JSON.parse(await readFile(new URL('downloads/cors-helper.json',root)));
    assert.deepEqual(corsDownloads,Object.fromEntries(metadata.packages.map(({browser,file})=>[browser,`downloads/${file}`])));
    assert.deepEqual(build.assets.filter(path=>path.startsWith('downloads/lninl-helper-')).sort(),Object.values(corsDownloads).sort());
    assert.ok(!build.assets.includes('locale-catalog.js'));
    const optional=build.lazy.map(asset=>asset.url);
    for(const path of ['locale-packs/zh-CN.json','THIRD_PARTY_LICENSES.txt','plugins/worker.js','plugin-pkg/validator_bg.wasm',
        'plugin-pkg/builtin.prompts-1.0.0.hplugin.zip',...Object.values(corsDownloads)])assert.ok(optional.includes(path),path);
    assert.ok(!build.precache.some(asset=>optional.includes(asset.url)));
    assert.deepEqual([...build.precache,...build.lazy].map(asset=>asset.url).sort(),build.assets.filter(path=>path!=='service-worker.js').sort());
    for (const asset of [...build.precache,...build.lazy]) {
        assert.ok(build.assets.includes(asset.url)); assert.ok(!asset.url.startsWith('/'));
        const bytes = await readFile(new URL(asset.url,root));
        assert.equal(createHash('sha256').update(bytes).digest('hex'),asset.sha256,asset.url);
        assert.ok(!/tests|node_modules|api\/|config\.json/u.test(asset.url));
    }
    assert.ok(build.assets.some(a => a.endsWith('.wasm')));
    assert.ok(build.assets.some(a => /snippets\/.*\/sse.js/u.test(a)));
});
