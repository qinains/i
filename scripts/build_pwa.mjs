import {readFile,writeFile,readdir,mkdir,copyFile} from 'node:fs/promises';
import {hash,inventory,modulesIn} from './pwa_inventory.mjs';
import {execFileSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
import {stageWebPackage} from './stage_web_package.mjs';
execFileSync('python3',[fileURLToPath(new URL('./build_cors_extension.py',import.meta.url))]);
const root = new URL('../clients/web/app/',import.meta.url);
for(const file of ['markdown.mjs','chat-ui.mjs']){
    await copyFile(new URL('../plugins/share/'+file,import.meta.url),new URL(file.replace(/\.mjs$/,'.js'),root));
}
const shareHtml=await readFile(new URL('../plugins/share/index.html',import.meta.url),'utf8');
const chatStyle=shareHtml.match(/<style id="chat-ui">([\s\S]*?)<\/style>/u)?.[1].trim();
if(!chatStyle)throw new Error('Missing shared chat styles in Share viewer');
await writeFile(new URL('chat-ui.css',root),chatStyle+'\n');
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
const promptPackage='plugin-pkg/builtin.prompts-1.0.0.hplugin.zip';
const promptBytes=await readFile(new URL(promptPackage,root));
await writeFile(new URL('plugin-pkg/builtin-prompts.js',root),`export const builtinPromptDigest=${JSON.stringify(hash(promptBytes))};\n`);
await mkdir(new URL('icons/',root),{recursive:true});
for (const size of [192,512]) await copyFile(new URL(`../assets/lninl-${size}.png`,import.meta.url),new URL(`icons/icon-${size}.png`,root));
const walk = dir=>modulesIn(root,dir);
const pkg = new URL('pkg/',root);
await stageWebPackage(pkg);
const modules=(await readdir(root)).filter(name=>name.endsWith('.js')&&!['sw.js','service-worker.js','locale-catalog.js'].includes(name));
const downloads=['downloads/cors-helper.json',...Object.values(corsDownloads)];
const pluginAssets=[...await walk('plugin-pkg/'), 'plugins/worker.js', promptPackage];
const lazyPaths=new Set([...localePacks,...localizedManifests,...downloads,...pluginAssets.filter(path=>path!=='plugin-pkg/builtin-prompts.js'),
    'LICENSE.txt','THIRD_PARTY_LICENSES.txt','module-lexer.LICENSE','module-lexer.NOTICE','plugins/vendor/NOTICE']);
const corePaths=['index.html','improve.html','commands.json','improve.json','improve-labels.json','chat-ui.css',...modules,...await walk('state/'),...await walk('plugins/'),
    'plugin-pkg/builtin-prompts.js','style.css','manifest.webmanifest','icons/icon.svg','icons/wordmark.svg','icons/icon-192.png','icons/icon-512.png'];
const {version,precache,lazy,worker,manifest:assetList}=await inventory(root,pkg,corePaths,lazyPaths);
await writeFile(new URL('service-worker.js',root),worker);
await writeFile(new URL('assets.json',root),assetList);
process.stdout.write(`PWA ${version}: ${precache.length} core, ${lazy.length} on-demand static resources\n`);
