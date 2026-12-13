import {createHash} from 'node:crypto';
import {readFile,readdir} from 'node:fs/promises';
import {snippetDirs} from './stage_web_package.mjs';

export const hash = bytes => createHash('sha256').update(bytes).digest('hex');

export async function modulesIn(root,dir) {
    const found = [];
    for (const item of await readdir(new URL(dir,root),{withFileTypes:true})) {
        const name = dir+item.name;
        if (item.isDirectory()) found.push(...await modulesIn(root,name+'/'));
        else if (/\.(js|wasm)$/u.test(name)) found.push(name);
    }
    return found;
}

// The test server can serve a separate wasm-pack build without changing the
// installed app. Its worker must verify exactly the bytes served at /pkg/.
export async function inventory(root,pkg,corePaths,lazyPaths) {
    const active = await snippetDirs(pkg);
    const files = (await modulesIn(pkg,'')).filter(path=>
        !path.startsWith('snippets/') || active.has(path.slice(0,path.lastIndexOf('/')+1)));
    const assets = [...new Set([...corePaths,...files.map(path=>'pkg/'+path),...lazyPaths])].sort();
    const entries = await Promise.all(assets.map(async url=>{
        const file = url.startsWith('pkg/') ? new URL(url.slice(4),pkg) : new URL(url,root);
        return {url,sha256:hash(await readFile(file))};
    }));
    const precache = entries.filter(asset=>!lazyPaths.has(asset.url));
    const lazy = entries.filter(asset=>lazyPaths.has(asset.url));
    const source = await readFile(new URL('sw.js',root),'utf8');
    const version = hash(JSON.stringify({precache,lazy})+source).slice(0,24);
    const build = {version,precache,lazy};
    return {
        ...build,
        worker: `self.HARNESS_BUILD = ${JSON.stringify(build)};\n${source}`,
        manifest: JSON.stringify({...build,assets:[...assets,'service-worker.js']},null,2)+'\n',
    };
}
