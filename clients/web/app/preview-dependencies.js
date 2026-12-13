export const previewCdnHosts=['cdn.jsdelivr.net','unpkg.com'];
export const previewCacheDir='preview-dependencies';
const PACKAGE_FILE=/^\/(?:@[\w.-]+\/)?[\w.-]+@\d+\.\d+\.\d+(?:-[\w.-]+)?\/(?:[\w@.+-]+\/)*[\w@.+-]+\.m?js$/u;
const JAVASCRIPT=/^(?:text|application)\/(?:x-)?(?:java|ecma)script$/iu;
export const previewDependencyLimit='Preview dependencies exceed the size or file limit.';

export function pinnedPreviewModule(url){
    if(url.protocol!=='https:'||url.port||url.username||url.password||url.search||url.pathname.length>512||!previewCdnHosts.includes(url.hostname))return null;
    const path=url.hostname==='cdn.jsdelivr.net'?url.pathname.replace(/^\/npm\//u,'/'):url.pathname;
    if((url.hostname==='cdn.jsdelivr.net'&&!url.pathname.startsWith('/npm/'))||!PACKAGE_FILE.test(path))return null;
    const request=new URL(url.href);request.hash='';return request.href;
}

export async function previewDependencyPath(href){
    const digest=new Uint8Array(await crypto.subtle.digest('SHA-256',new TextEncoder().encode(href)));
    const hash=Array.from(digest,byte=>byte.toString(16).padStart(2,'0')).join('');
    const name=new URL(href).pathname.split('/').at(-1).replace(/\.m?js$/u,'').slice(0,100);
    return `/${previewCacheDir}/${name}-${hash}.js`;
}

export function previewDownloader(signal,{maxBytes,maxFiles},translate){
    const files=new Map();let total=0;
    const deadline=AbortSignal.any([signal,AbortSignal.timeout(20000)]);
    async function download(href,path){
        if(files.has(path))return files.get(path);
        const remaining=Math.min(maxBytes,4*1024*1024)-total;
        const tooLarge=()=>new Error(translate(previewDependencyLimit));
        if(remaining<=0||files.size>=Math.min(maxFiles,32))throw tooLarge();
        const failure=()=>new Error(translate('Could not download preview module: {path}').replaceAll('{path}',href));
        if(pinnedPreviewModule(new URL(href))!==href)throw failure();
        let response;
        try{response=await fetch(href,{mode:'cors',credentials:'omit',referrerPolicy:'no-referrer',redirect:'error',signal:deadline});}
        catch{signal.throwIfAborted();throw failure();}
        const type=response.headers.get('content-type')?.split(';')[0].trim();
        if(!response.ok||!response.body||!JAVASCRIPT.test(type??'')){
            await response.body?.cancel().catch(()=>{});
            throw failure();
        }
        if(Number(response.headers.get('content-length'))>remaining){
            await response.body.cancel().catch(()=>{});
            throw tooLarge();
        }
        const reader=response.body.getReader(),chunks=[];let size=0;
        try{
            for(;;){
                let part;try{part=await reader.read();}catch{signal.throwIfAborted();throw failure();}
                if(part.done)break;
                size+=part.value.byteLength;if(size>remaining)throw tooLarge();chunks.push(part.value);
            }
        }finally{await reader.cancel().catch(()=>{});reader.releaseLock();}
        const bytes=new Uint8Array(size);let offset=0;
        for(const chunk of chunks){bytes.set(chunk,offset);offset+=chunk.length;}
        const file={type:'text/javascript',bytes};files.set(path,file);total+=size;return file;
    }
    return {download,files};
}
