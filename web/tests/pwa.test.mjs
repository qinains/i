import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {createHash} from 'node:crypto';
import {languages,catalogs} from '../locale-catalog.js';
import {corsDownloads} from '../cors-downloads.js';
const root = new URL('../',import.meta.url);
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
        assert.equal(localized.name,catalogs[code]['Harness Browser Workspace']);
        for(const field of ['id','start_url','scope','short_name','display','icons'])assert.deepEqual(localized[field],manifest[field]);
    }
    const metadata=JSON.parse(await readFile(new URL('downloads/cors-helper.json',root)));
    assert.deepEqual(corsDownloads,Object.fromEntries(metadata.packages.map(({browser,file})=>[browser,`downloads/${file}`])));
    assert.deepEqual(build.assets.filter(path=>path.startsWith('downloads/harness-cors-helper-')).sort(),Object.values(corsDownloads).sort());
    assert.ok(!build.assets.includes('ui-copy.js'));
    for (const asset of build.precache) {
        assert.ok(build.assets.includes(asset.url)); assert.ok(!asset.url.startsWith('/'));
        const bytes = await readFile(new URL(asset.url,root));
        assert.equal(createHash('sha256').update(bytes).digest('hex'),asset.sha256,asset.url);
        assert.ok(!/tests|node_modules|api\/|config\.json/u.test(asset.url));
    }
    assert.ok(build.assets.some(a => a.endsWith('.wasm')));
    assert.ok(build.assets.some(a => /snippets\/.*\/sse.js/u.test(a)));
});
