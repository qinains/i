import {init,parse} from './module-lexer.js';
import {pinnedPreviewModule,previewDependencyPath} from './preview-dependencies.js';
const ORIGIN='https://workspace.invalid',LIMIT=48*1024*1024;
const RELATIVE=/^(?:\.\.?\/|\/)/u,SCHEME=/^[\w+.-]+:/u;
const urlLike=value=>RELATIVE.test(value)||SCHEME.test(value);
const object=value=>value!==null&&typeof value==='object'&&!Array.isArray(value);
const invalidMap='Invalid import map. Use one inline JSON map with imports or scopes.';
export class PreviewDependenciesRequired extends Error {
    constructor(urls){super('Preview dependencies require approval.');this.urls=urls;}
}
function resolver(map,entry,fail){
    if(map===undefined)return value=>value;
    if(!object(map)||Object.keys(map).some(key=>!['imports','scopes'].includes(key)))fail(invalidMap);
    const normalize=value=>{
        if(!value||/[\\\0]/u.test(value))fail(invalidMap);
        return new URL(value,entry).href;
    };
    function rules(table){
        if(!object(table))fail(invalidMap);
        const normalized=new Map();
        for(const [key,value]of Object.entries(table)){
            if(!key||/[\\\0]/u.test(key))fail(invalidMap);
            const name=urlLike(key)?normalize(key):key;
            if(value===null){normalized.set(name,null);continue;}
            if(typeof value!=='string'||!urlLike(value)||/[\\\0]/u.test(value))fail(invalidMap);
            const target=new URL(normalize(value));
            if(target.protocol!=='https:'||target.username||target.password||name.endsWith('/')&&!target.href.endsWith('/'))fail(invalidMap);
            normalized.set(name,target.href);
        }
        return [...normalized].sort(([a],[b])=>b.length-a.length);
    }
    let imports,scopes;
    try{
        imports=Object.hasOwn(map,'imports')?rules(map.imports):[];
        if(Object.hasOwn(map,'scopes')&&!object(map.scopes))fail(invalidMap);
        scopes=Object.entries(map.scopes??{}).map(([scope,table])=>[normalize(scope),rules(table)]).sort(([a],[b])=>b.length-a.length);
    }catch{fail(invalidMap);}
    return (value,referrer)=>{
        const tables=scopes.filter(([scope])=>referrer===scope||scope.endsWith('/')&&referrer.startsWith(scope)).map(([,rules])=>rules);
        for(const table of [...tables,imports]){
            for(const [key,target]of table){
                if(value!==key&&!(key.endsWith('/')&&value.startsWith(key)))continue;
                if(target===null)fail('Import blocked by the import map: {path}',value);
                if(value===key)return target;
                const url=new URL(value.slice(key.length),target).href;
                if(!url.startsWith(target))fail('Import blocked by the import map: {path}',value);
                return url;
            }
        }
        return value;
    };
}
function dataUrl(text){
    const bytes=new TextEncoder().encode(text);let binary='';
    for(let i=0;i<bytes.length;i+=8192)binary+=String.fromCharCode(...bytes.subarray(i,i+8192));
    return 'data:text/javascript;base64,'+btoa(binary);
}
// Stable virtual names in an import map preserve native cycles and module identity.
export async function moduleGraph(files,scripts,entry,translate=key=>key,{importMap,download}={}){
    await init;
    const imports=Object.create(null),pending=new Map(),missing=new Set();let expanded=0;
    const fail=(key,path='')=>{throw new Error(translate(key).replaceAll('{path}',path));};
    const encode=text=>{const url=dataUrl(text);expanded+=url.length;if(expanded>LIMIT)fail('Expanded module preview exceeds 48 MiB.');return url;};
    const entryUrl=new URL(entry,ORIGIN).href,remap=resolver(importMap,entryUrl,fail);
    function resolve(value,base,useMap=true){
        if(typeof value!=='string'||!value)fail('Computed dynamic imports are not supported. Use a literal local path.');
        if(/[\\\0]/u.test(value))fail('Invalid module path: {path}',value);
        let specifier;
        try{specifier=urlLike(value)?new URL(value,base).href:value;}catch{fail('Invalid module path: {path}',value);}
        if(useMap)specifier=remap(specifier,base);
        if(!urlLike(specifier))fail('npm package imports are not supported. Use a local relative path or a bundled build.');
        let url,path;try{url=new URL(specifier);path=decodeURIComponent(url.pathname);}catch{fail('Invalid module path: {path}',value);}
        if(/[\\\0]/u.test(path))fail('Invalid module path: {path}',value);
        const local=url.protocol==='https:'&&url.origin===ORIGIN&&!url.username&&!url.password,remote=local?null:pinnedPreviewModule(url);
        if(!local&&!remote)fail('Unsupported CDN module. Use a local file or a versioned JavaScript URL from jsDelivr or UNPKG.');
        if(!pending.has(url.href)){
            if(pending.size>=1000)fail('Module preview exceeds 1000 modules.');
            pending.set(url.href,{path,remote});
        }
        return url.href;
    }
    function rewrite(text,base){
        let records;try{[records]=parse(text,base);}catch{fail('Unable to parse module: {path}',new URL(base).pathname);}
        const edits=[];
        for(const record of records){
            if(record.t===3){edits.push({start:record.s,end:record.e,text:`({url:${JSON.stringify(base)}})`});continue;}
            if(![1,2].includes(record.t)||record.a!==-1)fail('Module import attributes and source/defer phases are not supported.');
            const url=resolve(record.n,base);
            edits.push({start:record.t===1?record.s-1:record.s,end:record.t===1?record.e+1:record.e,text:JSON.stringify(url)});
        }
        for(const edit of edits.sort((a,b)=>b.start-a.start))text=text.slice(0,edit.start)+edit.text+text.slice(edit.end);
        return text;
    }
    const entries=scripts.map((script,index)=>{
        let text=script.text;
        if(script.src!==undefined){
            const src=urlLike(script.src)?script.src:'./'+script.src;
            if(!script.src)fail('Invalid module path: {path}','');
            text=`import ${JSON.stringify(resolve(src,entryUrl,false))};`;
        }else text=rewrite(text,entryUrl);
        return encode(text)+'#entry-'+index;
    });
    // Map iteration includes dependencies appended while rewriting, without recursive expansion.
    for(const [url,{path,remote}]of pending){
        const location=remote?await previewDependencyPath(remote):path;
        let file=Object.hasOwn(files,location)?files[location]:null;
        if(!file&&remote){
            if(!download){missing.add(remote);continue;}
            file=files[location]=await download(remote,location);
        }
        if(!file)fail('Module file not found: {path}',path);
        if(file.type!=='text/javascript')fail('Only JavaScript modules are supported: {path}',path);
        let text;try{text=new TextDecoder('utf-8',{fatal:true}).decode(file.bytes);}catch{fail('Module is not valid UTF-8: {path}',path);}
        imports[url]=encode(rewrite(text,url))+'#'+encodeURIComponent(url);
    }
    if(missing.size)throw new PreviewDependenciesRequired([...missing].sort());
    return {imports,scripts:entries};
}
