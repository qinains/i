import {readFile,writeFile,readdir,mkdir,copyFile} from 'node:fs/promises';
import {createHash} from 'node:crypto';
import {deflateSync} from 'node:zlib';
import {execFileSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
execFileSync('python3',[fileURLToPath(new URL('./build_cors_extension.py',import.meta.url))]);
const root = new URL('../web/',import.meta.url);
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
function crc(bytes) {
    let c = 0xffffffff;
    for (const byte of bytes) {c ^= byte; for (let bit=0; bit<8; bit++) c = (c >>> 1) ^ ((c & 1) ? 0xedb88320 : 0);}
    return (c ^ 0xffffffff) >>> 0;
}
function chunk(type,bytes) {
    const tag = Buffer.from(type), length = Buffer.alloc(4), checksum = Buffer.alloc(4);
    length.writeUInt32BE(bytes.length); checksum.writeUInt32BE(crc(Buffer.concat([tag,bytes])));
    return Buffer.concat([length,tag,bytes,checksum]);
}
// Rasterize the repo-native geometric SVG without platform-specific image tooling.
function icon(size) {
    const rows = Buffer.alloc((size*3+1)*size);
    for (let y=0; y<size; y++) for (let x=0; x<size; x++) {
        const sx=(x+0.5)*64/size,sy=(y+0.5)*64/size;
        const row=Math.floor((sy-21)/7),top=21+row*7;
        const rect=row>=0&&row<5&&Math.hypot(sx-Math.min(34.125,Math.max(29.875,sx)),sy-Math.min(top+5.125,Math.max(top+0.875,sy)))<=0.875;
        const lit=rect||Math.hypot(sx-32,sy-11)<=3.5;
        const offset = y*(size*3+1)+1+x*3;
        rows.set(lit ? [34,211,238] : [15,23,42],offset);
    }
    const header = Buffer.alloc(13); header.writeUInt32BE(size); header.writeUInt32BE(size,4); header[8]=8; header[9]=2;
    return Buffer.concat([Buffer.from([137,80,78,71,13,10,26,10]),chunk('IHDR',header),chunk('IDAT',deflateSync(rows)),chunk('IEND',Buffer.alloc(0))]);
}
await mkdir(new URL('icons/',root),{recursive:true});
for (const size of [192,512]) await writeFile(new URL(`icons/icon-${size}.png`,root),icon(size));
async function walk(dir) {
    const found = [];
    for (const item of await readdir(new URL(dir,root),{withFileTypes:true})) {
        const name = dir+item.name;
        if (item.isDirectory()) found.push(...await walk(name+'/'));
        else if (/\.(js|wasm)$/u.test(name)) found.push(name);
    }
    return found;
}
const pkg = await walk('pkg/');
for (const bridge of pkg.filter(p => p.endsWith('/web/platform.js'))) for(const dependency of ['sse.js','anthropic-sse.js','responses-sse.js','model-deadline.js','connection-plugin.js','transport.js','workspaces.js','memory-fs.js','opfs-locks.js']) await copyFile(new URL(dependency,root),new URL(bridge.replace(/platform.js$/u,dependency),root));
const modules=(await readdir(root)).filter(name=>name.endsWith('.js')&&!['sw.js','service-worker.js','locale-catalog.js'].includes(name));
const downloads=['downloads/cors-helper.json',...Object.values(corsDownloads)];
const pluginAssets=[...await walk('plugin-pkg/'), 'plugins/worker.js', promptPackage];
const lazyPaths=new Set([...localePacks,...localizedManifests,...downloads,...pluginAssets.filter(path=>path!=='plugin-pkg/builtin-prompts.js'),
    'LICENSE.txt','THIRD_PARTY_LICENSES.txt','module-lexer.LICENSE','module-lexer.NOTICE','plugins/vendor/NOTICE']);
const corePaths=['index.html','commands.json',...modules,...await walk('state/'),...await walk('plugins/'),
    'plugin-pkg/builtin-prompts.js','style.css','manifest.webmanifest','icons/icon.svg','icons/wordmark.svg','icons/icon-192.png','icons/icon-512.png',...await walk('pkg/')];
const assets=[...new Set([...corePaths,...lazyPaths])].sort();
const inventory=await Promise.all(assets.map(async url=>({url,sha256:hash(await readFile(new URL(url,root)))})));
const precache=inventory.filter(asset=>!lazyPaths.has(asset.url)), lazy=inventory.filter(asset=>lazyPaths.has(asset.url));
const source = await readFile(new URL('sw.js',root),'utf8');
const version = hash(JSON.stringify({precache,lazy})+source).slice(0,24);
await writeFile(new URL('service-worker.js',root),`self.HARNESS_BUILD = ${JSON.stringify({version,precache,lazy})};\n${source}`);
await writeFile(new URL('assets.json',root),JSON.stringify({version,precache,lazy,assets:[...assets,'service-worker.js']},null,2)+'\n');
process.stdout.write(`PWA ${version}: ${precache.length} core, ${lazy.length} on-demand static resources\n`);
