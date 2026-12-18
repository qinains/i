// Session heads, changed pages and pending tool state commit together. The
// digest cache is only a write optimization, never a source of session data.
const PAGE=32*1024,MAX=64*1024*1024;
const fields=['history','transcript'];
const encoder=new TextEncoder(),decoder=new TextDecoder('utf-8',{fatal:true});
const hash=async bytes=>Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',bytes)),
    b=>b.toString(16).padStart(2,'0')).join('');

async function fingerprint(pages){
    const hashes=await Promise.all(pages.map(page=>hash(page)));
    return {hashes,root:await hash(encoder.encode(hashes.join('')))};
}

function range(id,field,from=0){
    return IDBKeyRange.bound([id,field,from],[id,field,Number.MAX_SAFE_INTEGER]);
}

export function removePages(store,id){
    for(const field of fields)store.delete(range(id,field));
}

export async function paginate(record,logicalImageBytes){
    const plan={};
    delete record._pages;
    // Account for the original JSON, not the smaller paged representation.
    // Replace each [] placeholder with the encoded array's exact byte count.
    let size=logicalImageBytes+encoder.encode(JSON.stringify({...record,history:[],transcript:[]})).length;
    for(const field of fields){
        const bytes=encoder.encode(JSON.stringify(record[field]));
        size+=bytes.length-2;
        if(size>MAX)throw new Error('Session exceeds 64 MiB; previous checkpoint retained. Start a new conversation.');
        if(bytes.length<2*PAGE)continue;
        // Slice, rather than subarray: structured clone also copies the backing buffer.
        const pages=[];
        for(let i=0;i<bytes.length;i+=PAGE)pages.push(bytes.slice(i,i+PAGE));
        const digest=await fingerprint(pages);
        (record._pages??={})[field]={bytes:bytes.length,root:digest.root};
        plan[field]={pages,digest};
        delete record[field];
    }
    return {plan,nearLimit:size>=MAX*0.8};
}

export function writePages(store,id,plan,previous,cache){
    const next={};
    for(const field of fields){
        const old=previous?._pages?.[field],part=plan[field];
        if(!part){
            if(old)store.delete(range(id,field));
            continue;
        }
        const {pages,digest}=part;
        next[field]=digest;
        if(old?.root===digest.root)continue;
        const prior=cache?.[field];
        const hashes=old && prior?.root===old.root ? prior.hashes : [];
        for(let i=0;i<pages.length;i++){
            if(hashes[i]!==digest.hashes[i])store.put(pages[i],[id,field,i]);
        }
        if(old && old.bytes>pages.length*PAGE)store.delete(range(id,field,pages.length));
    }
    return next;
}

// Keep page and image reads in the same live IDB transaction. Only digest
// verification is asynchronous, after the transaction releases its locks.
export function readPages(store,record,ready,invalid){
    if(!Object.hasOwn(record,'_pages'))return ready([]);
    const manifest=record._pages;
    if(!manifest || typeof manifest!=='object')return invalid();
    const keys=Object.keys(manifest);
    if(!keys.length || keys.some(k=>!fields.includes(k)))return invalid();
    let pending=keys.length;
    const checks=[];
    for(const field of keys){
        const {bytes,root}=manifest[field]??{};
        if(Object.hasOwn(record,field)||!Number.isSafeInteger(bytes)||bytes<2*PAGE||bytes>MAX||
            typeof root!=='string'||!/^[a-f0-9]{64}$/u.test(root))return invalid();
        const request=store.getAll(range(record.id,field));
        request.onsuccess=()=>{
            try{
                const pages=request.result;
                if(pages.length!==Math.ceil(bytes/PAGE))return invalid();
                const data=new Uint8Array(bytes);
                for(const [index,page] of pages.entries()){
                    if(!(page instanceof Uint8Array)||page.length!==Math.min(PAGE,bytes-index*PAGE))return invalid();
                    data.set(page,index*PAGE);
                }
                record[field]=JSON.parse(decoder.decode(data));
                if(!Array.isArray(record[field]))return invalid();
                checks.push({field,root,pages});
            }catch{return invalid();}
            if(--pending===0){
                delete record._pages;
                ready(checks);
            }
        };
    }
}

export async function verifyPages(checks){
    const cache={};
    for(const {field,root,pages} of checks){
        const digest=await fingerprint(pages);
        if(digest.root!==root)throw new Error('Invalid session page digest.');
        cache[field]=digest;
    }
    return cache;
}
