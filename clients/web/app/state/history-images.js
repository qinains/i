const IMAGE_LIMIT=12*1024*1024,ENCODER=new TextEncoder();
const validHash=value=>typeof value==='string'&&/^[a-f0-9]{64}$/u.test(value);
const recent=new Map();
let recentBytes=0;
function hashUrl(url){
    if(recent.has(url))return recent.get(url);
    while(recent.size&&(recentBytes+url.length>IMAGE_LIMIT||recent.size>=16)){
        const first=recent.keys().next().value;recent.delete(first);recentBytes-=first.length;
    }
    const hash=crypto.subtle.digest('SHA-256',ENCODER.encode(url)).then(
        digest=>Array.from(new Uint8Array(digest),byte=>byte.toString(16).padStart(2,'0')).join(''));
    recent.set(url,hash);recentBytes+=url.length;
    hash.catch(()=>{if(recent.get(url)===hash){recent.delete(url);recentBytes-=url.length;}});
    return hash;
}

function visit(value,fn){
    if(!value||typeof value!=='object')return;
    if(value.type==='image_url'&&value.image_url&&typeof value.image_url==='object'){
        fn(value.image_url);return;
    }
    if(Array.isArray(value)){for(const item of value)visit(item,fn);return;}
    for(const key of ['history','journal','calls','result','images','content']){
        if(Object.hasOwn(value,key))visit(value[key],fn);
    }
}

export async function detachHistoryImages(record){
    const data=new Map(),updates=[];let logicalBytes=0;
    let historyBytes=0;
    visit(record.history,image=>{
        if(typeof image.url==='string'&&image.url.startsWith('data:image/'))historyBytes+=image.url.length;
    });
    visit(record,image=>{
        const url=image.url;
        if(typeof url!=='string'||!url.startsWith('data:image/'))return;
        if(url.length>IMAGE_LIMIT)throw new Error('Session image exceeds its storage limit.');
        logicalBytes+=url.length;
        if(!data.has(url))data.set(url,hashUrl(url));
        updates.push(data.get(url).then(hash=>{image.url={_i_image_blob:hash};}));
    });
    await Promise.all(updates);
    return {logicalBytes,historyBytes,blobs:await Promise.all(Array.from(data,async([url,hash])=>({sessionId:record.id,hash:await hash,url})))};
}

export function historyImageReferences(record){
    const refs=new Map();
    visit(record,image=>{
        const hash=image.url?._i_image_blob;
        if(hash===undefined)return;
        if(!validHash(hash))throw new Error('Invalid session image reference.');
        if(!refs.has(hash))refs.set(hash,[]);
        refs.get(hash).push(image);
    });
    return refs;
}

export async function restoreHistoryImage(hash,parts,entry){
    const url=entry?.url;
    if(typeof url!=='string'||url.length>IMAGE_LIMIT||!url.startsWith('data:image/')||await hashUrl(url)!==hash)
        throw new Error('Session image blob is missing or invalid.');
    for(const ref of parts)ref.url=url;
}
