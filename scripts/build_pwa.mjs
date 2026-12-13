import {readFile,writeFile,readdir,mkdir,copyFile} from 'node:fs/promises';
import {createHash} from 'node:crypto';
import {execFileSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
execFileSync('python3',[fileURLToPath(new URL('./build_cors_extension.py',import.meta.url))]);
const root = new URL('../clients/web/app/',import.meta.url);
const localeRoot=new URL('../locales/',import.meta.url);
const languages=JSON.parse(await readFile(new URL('languages.json',localeRoot),'utf8'));
const catalogs=Object.fromEntries(await Promise.all(languages.map(async ({code})=>[code,JSON.parse(await readFile(new URL(`web/${code}.json`,localeRoot),'utf8'))])));
const englishOverrides=Object.fromEntries(Object.entries(catalogs.en).filter(([key,text])=>key!==text));
await writeFile(new URL('locale-index.js',root),`export const languages=${JSON.stringify(languages)};\nexport const englishOverrides=${JSON.stringify(englishOverrides)};\n`);
await mkdir(new URL('locale-packs/',root),{recursive:true});
const localePacks=[];
for(const {code} of languages){
    if(code==='en')continue;
    const file=`locale-packs/${code}.json`;
    await writeFile(new URL(file,root),JSON.stringify(catalogs[code]));
    localePacks.push(file);
}
const manifest=JSON.parse(await readFile(new URL('manifest.webmanifest',root),'utf8'));
const localizedManifests=[];
for(const {code,dir} of languages){
    if(code==='en')continue;
    const name=catalogs[code]['Harness Browser Workspace'];
    if(!name||name===manifest.name)throw new Error(`Missing PWA name for ${code}`);
    const file=`manifest.${code}.webmanifest`;
    await writeFile(new URL(file,root),JSON.stringify({...manifest,name,lang:code,dir},null,2)+'\n');
    localizedManifests.push(file);
}
const corsMetadata=JSON.parse(await readFile(new URL('downloads/cors-helper.json',root),'utf8'));
const corsDownloads=Object.fromEntries(corsMetadata.packages.map(({browser,file})=>[browser,`downloads/${file}`]));
await writeFile(new URL('cors-downloads.js',root),`export const corsDownloads=${JSON.stringify(corsDownloads)};\n`);
await copyFile(new URL('../LICENSE',import.meta.url),new URL('LICENSE.txt',root));
await copyFile(new URL('../THIRD_PARTY_LICENSES.txt',import.meta.url),new URL('THIRD_PARTY_LICENSES.txt',root));
const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const promptPackage='plugin-pkg/builtin.prompts-1.0.0.hplugin.zip';
const promptBytes=await readFile(new URL(promptPackage,root));
await writeFile(new URL('plugin-pkg/builtin-prompts.js',root),`export const builtinPromptDigest=${JSON.stringify(hash(promptBytes))};\n`);
await mkdir(new URL('icons/',root),{recursive:true});
for (const size of [192,512]) await copyFile(new URL(`../assets/lninl-${size}.png`,import.meta.url),new URL(`icons/icon-${size}.png`,root));
async function walk(dir) {
    const found = [];
    for (const item of await readdir(new URL(dir,root),{withFileTypes:true})) {
        const name = dir+item.name;
        if (item.isDirectory()) found.push(...await walk(name+'/'));
        else if (/\.(js|wasm)$/u.test(name)) found.push(name);
    }
    return found;
}
// wasm-pack leaves obsolete snippet directories behind after a path or hash change.
const bindings = await readFile(new URL('pkg/i.js',root),'utf8');
const activeSnippets = new Set([...bindings.matchAll(/\.\/(snippets\/[^'"]+\/)[^/'"]+\.js/g)].map(match=>'pkg/'+match[1]));
const packageFiles = async () => (await walk('pkg/')).filter(path=>
    !path.startsWith('pkg/snippets/') || activeSnippets.has(path.slice(0,path.lastIndexOf('/')+1)));
const pkg = await packageFiles();
for (const bridge of pkg.filter(p => p.endsWith('/app/platform.js'))) for(const dependency of ['sse.js','anthropic-sse.js','responses-sse.js','model-deadline.js','connection-plugin.js','transport.js','workspaces.js','memory-fs.js','opfs-locks.js']) await copyFile(new URL(dependency,root),new URL(bridge.replace(/platform.js$/u,dependency),root));
const modules=(await readdir(root)).filter(name=>name.endsWith('.js')&&!['sw.js','service-worker.js','locale-catalog.js'].includes(name));
const downloads=['downloads/cors-helper.json',...Object.values(corsDownloads)];
const pluginAssets=[...await walk('plugin-pkg/'), 'plugins/worker.js', promptPackage];
const lazyPaths=new Set([...localePacks,...localizedManifests,...downloads,...pluginAssets.filter(path=>path!=='plugin-pkg/builtin-prompts.js'),
    'LICENSE.txt','THIRD_PARTY_LICENSES.txt','module-lexer.LICENSE','module-lexer.NOTICE','plugins/vendor/NOTICE']);
const corePaths=['index.html','commands.json',...modules,...await walk('state/'),...await walk('plugins/'),
    'plugin-pkg/builtin-prompts.js','style.css','manifest.webmanifest','icons/icon.svg','icons/wordmark.svg','icons/icon-192.png','icons/icon-512.png',...await packageFiles()];
const assets=[...new Set([...corePaths,...lazyPaths])].sort();
const inventory=await Promise.all(assets.map(async url=>({url,sha256:hash(await readFile(new URL(url,root)))})));
const precache=inventory.filter(asset=>!lazyPaths.has(asset.url)), lazy=inventory.filter(asset=>lazyPaths.has(asset.url));
const source = await readFile(new URL('sw.js',root),'utf8');
const version = hash(JSON.stringify({precache,lazy})+source).slice(0,24);
await writeFile(new URL('service-worker.js',root),`self.HARNESS_BUILD = ${JSON.stringify({version,precache,lazy})};\n${source}`);
await writeFile(new URL('assets.json',root),JSON.stringify({version,precache,lazy,assets:[...assets,'service-worker.js']},null,2)+'\n');
process.stdout.write(`PWA ${version}: ${precache.length} core, ${lazy.length} on-demand static resources\n`);
