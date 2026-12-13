import {copyFile,readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';

const app=new URL('../clients/web/app/',import.meta.url);

// wasm-bindgen copies platform.js, but not its sibling ES modules.
// Only populate directories referenced by this build, not stale snippets.
export async function snippetDirs(pkg, stage=false) {
    const bindings=await readFile(new URL('i.js',pkg),'utf8');
    const active=new Set();
    for (const [,dir,file] of bindings.matchAll(/\.\/(snippets\/[\w./-]+\/)([\w.-]+\.js)['"]/gu)) {
        if (dir.split('/').includes('..')) throw Error('Invalid wasm snippet path');
        active.add(dir);
        if (!stage || file!=='platform.js') continue;
        const target=new URL(dir,pkg);
        const bridge=await readFile(new URL(file,target),'utf8');
        for (const [,name] of bridge.matchAll(/\bfrom\s*['"]\.\/([\w.-]+\.js)['"]/gu)) {
            await copyFile(new URL(name,app),new URL(name,target));
        }
    }
    if (![...active].some(dir=>dir.endsWith('/app/'))) throw Error('Missing web platform bindings');
    return active;
}

export const stageWebPackage = pkg => snippetDirs(pkg,true);

if (process.argv[1] && resolve(process.argv[1])===fileURLToPath(import.meta.url)) {
    if (!process.argv[2]) throw Error('Expected a wasm-pack output directory');
    await stageWebPackage(pathToFileURL(resolve(process.argv[2])+'/'));
}
