// Session heads, changed pages and pending tool state commit together. The
// digest cache is only a write optimization, never a source of session data.
const PAGE=32*1024,MAX=64*1024*1024;
const fields=['history','transcript','fileChanges'];
const encoder=new TextEncoder(),decoder=new TextDecoder('utf-8',{fatal:true});
const hash=async bytes=>Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',bytes)),
    b=>b.toString(16).padStart(2,'0')).join('');

async function fingerprint(pages,previous,reused=0){
    // Reuse a digest only after byte equality. Bound both retained bytes and
    // in-flight WebCrypto copies; verification never uses cached digests.
    const hashes=reused?previous.hashes.slice(0,reused):[];
    for(let i=reused;i<pages.length;i+=16){
        hashes.push(...await Promise.all(pages.slice(i,i+16).map((page,j)=>{
            const old=previous?.samples?.[i+j];
            if(old?.length===page.length){
                let k=0;
                while(k<page.length&&page[k]===old[k])k++;
                if(k===page.length)return previous.hashes[i+j];
            }
            return hash(page);
        })));
    }
    return {hashes,root:await hash(encoder.encode(hashes.join(''))),samples:pages.slice(0,8).map(p=>p.slice())};
}

function range(id,field,from=0){
    return IDBKeyRange.bound([id,field,from],[id,field,Number.MAX_SAFE_INTEGER]);
}

export function removePages(store,id){
    for(const field of fields)store.delete(range(id,field));
}

// Snapshots are structured clones. Only reuse ordered plain JSON, including
// nested tool results; equal length or a shared message id is not sufficient.
function sameJson(a,b){
    if(Object.is(a,b))return true;
    if(!a||!b||typeof a!=='object'||typeof b!=='object')return false;
    const proto=Object.getPrototypeOf(a);
    if(proto!==Object.getPrototypeOf(b)||(proto!==Object.prototype&&!Array.isArray(a)))return false;
    if(Array.isArray(a)&&a.length!==b.length)return false;
    const keys=Object.keys(a),other=Object.keys(b);
    return keys.length===other.length&&keys.every((k,i)=>k===other[i]&&sameJson(a[k],b[k]));
}

function encodeRows(rows,prior,append){
    if(append){
        // Prefix pages stay in IndexedDB. Only the closing bracket and the
        // incomplete final page need replacement, even for a 64 MiB history.
        const suffix=encoder.encode(rows.length?','+JSON.stringify(rows).slice(1):']');
        const bytes=new Uint8Array(prior.tail.length+suffix.length);
        bytes.set(prior.tail);
        bytes.set(suffix,prior.tail.length);
        const pages=new Array(prior.hashes.length-1);
        return {bytes,pages,total:pages.length*PAGE+bytes.length};
    }
    const prefix=prior?.prefix;
    if(!prefix||rows.length<prefix.length||!prefix.every((row,i)=>sameJson(row,rows[i]))){
        const bytes=encoder.encode(JSON.stringify(rows));
        return {bytes,pages:[],total:bytes.length};
    }
    const suffix=encoder.encode(rows.length===prefix.length?']':','+JSON.stringify(rows.slice(prefix.length)).slice(1));
    const bytes=new Uint8Array(prior.tail.length+suffix.length);
    bytes.set(prior.tail);
    bytes.set(suffix,prior.tail.length);
    return {bytes,pages:prior.complete.slice(),total:prior.complete.length*PAGE+bytes.length};
}

function encodeTranscript(rows,prior,view){
    const sealed=view.length-view.start;
    const prefix=view.start?prior.tail:encoder.encode('[');
    const newlySealed=sealed?encoder.encode((view.start?',':'')+JSON.stringify(rows.slice(0,sealed)).slice(1,-1)):new Uint8Array();
    const open=rows.length>sealed?encoder.encode((view.length?',':'')+JSON.stringify(rows.slice(sealed)).slice(1)):encoder.encode(']');
    const end=prefix.length+newlySealed.length;
    const bytes=new Uint8Array(end+open.length);
    bytes.set(prefix);bytes.set(newlySealed,prefix.length);bytes.set(open,end);
    const offset=view.start?prior.sealedPages:0;
    return {bytes,pages:new Array(offset),total:offset*PAGE+bytes.length,
        sealedPages:offset+Math.floor(end/PAGE),tail:bytes.slice(end-end%PAGE,end)};
}

export async function paginate(record,logicalImageBytes,previous,checkpoint,transcript,changes){
    const plan={};
    delete record._pages;
    // Account for the original JSON, not the smaller paged representation.
    // Replace each [] placeholder with the encoded array's exact byte count.
    const head={...record,history:[],transcript:[]};
    if(Array.isArray(head.fileChanges))head.fileChanges=[];
    let size=logicalImageBytes+encoder.encode(JSON.stringify(head)).length;
    for(const field of fields){
        const rows=record[field],prior=previous?.[field];
        if(field==='fileChanges'&&!Array.isArray(rows))continue;
        const rewind=field==='fileChanges'&&changes;
        if(rewind&&prior?.checkpoint?.token===rewind.token&&prior.checkpoint.revision===rewind.revision-1){
            size+=prior.bytes-2;
            if(size>MAX)throw new Error('Session exceeds 64 MiB; previous checkpoint retained. Start a new conversation.');
            (record._pages??={})[field]={bytes:prior.bytes,root:prior.root};
            plan[field]={unchanged:true,digest:{...prior,checkpoint:rewind}};
            delete record[field];
            continue;
        }
        const tracked=field==='history'&&checkpoint;
        const view=field==='transcript'&&transcript;
        const append=view?view.start>0:tracked&&checkpoint.append;
        const {bytes,pages,total,sealedPages,tail}=view?encodeTranscript(rows,prior,view):encodeRows(rows,prior,append);
        size+=total-2;
        if(size>MAX)throw new Error('Session exceeds 64 MiB; previous checkpoint retained. Start a new conversation.');
        if(total<2*PAGE)continue;
        // Slice, rather than subarray: structured clone also copies the backing buffer.
        const reused=pages.length;
        for(let i=0;i<bytes.length;i+=PAGE)pages.push(bytes.slice(i,i+PAGE));
        const digest=await fingerprint(pages,prior,reused);
        // Keep only a bounded append accelerator, never an unbounded second history.
        if(field==='fileChanges'){
            digest.checkpoint=rewind;
            digest.bytes=total;
        }else if(view){
            // Only reuse a prefix large enough to keep the field paged even
            // if the entire mutable tail disappears on the next checkpoint.
            if(sealedPages>=2){
                digest.checkpoint=transcript;
                digest.sealedPages=sealedPages;
                digest.tail=tail;
            }
        }else if(tracked){
            digest.checkpoint=checkpoint;
            digest.tail=pages.at(-1).slice(0,-1);
        }else if(total<=2*1024*1024&&rows.length<=4096){
            digest.prefix=structuredClone(rows);
            digest.complete=pages.slice(0,-1);
            digest.tail=pages.at(-1).slice(0,-1);
        }
        (record._pages??={})[field]={bytes:total,root:digest.root};
        plan[field]={pages,digest,offset:append?reused:0};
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
        for(let i=part.offset;i<pages.length;i++){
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
