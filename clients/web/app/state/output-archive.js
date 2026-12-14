const ENCODER=new TextEncoder();
const BATCH_BYTES=8*1024*1024,SESSION_BYTES=64*1024*1024;
const validId=value=>typeof value==='string'&&/^[a-f0-9-]{1,96}$/u.test(value);

export function archiveBatch(sessionId,entries){
    if(!Array.isArray(entries)||!entries.length||entries.length>64)throw new Error('Invalid output archive batch.');
    let total=0;
    const seen=new Set(),createdAt=Date.now();
    return entries.map((entry,order)=>{
        const {id,tool,text,original_bytes}=entry??{};
        if(!validId(id)||seen.has(id)||typeof tool!=='string'||typeof text!=='string'||
            !Number.isSafeInteger(original_bytes)||original_bytes<1)throw new Error('Invalid output archive entry.');
        seen.add(id);
        const payload=ENCODER.encode(text),bytes=payload.length;
        total+=bytes;
        if(!bytes||bytes>original_bytes||total>BATCH_BYTES)throw new Error('Invalid output archive size.');
        return {sessionId,id,tool:Array.from(tool.replace(/\p{C}/gu,'')).slice(0,64).join(''),bytes,original_bytes,createdAt,order,payload};
    });
}

export function archiveFits(existing,incoming){
    return existing.length+incoming.length<=1024&&
        [...existing,...incoming].reduce((sum,entry)=>sum+entry.bytes,0)<=SESSION_BYTES;
}

export function archiveWarns(existing,incoming){
    const before=existing.reduce((sum,entry)=>sum+entry.bytes,0);
    const after=before+incoming.reduce((sum,entry)=>sum+entry.bytes,0);
    return before<SESSION_BYTES*0.8&&after>=SESSION_BYTES*0.8||
        existing.length<820&&existing.length+incoming.length>=820;
}

export function archiveMetadata({sessionId,id,tool,bytes,original_bytes,createdAt,order}){
    return {sessionId,id,tool,bytes,original_bytes,createdAt,order};
}

export function archiveList(entries,start=0){
    if(!Number.isSafeInteger(start)||start<0)throw new Error('Invalid output list offset.');
    const sorted=entries.slice().sort((a,b)=>b.createdAt-a.createdAt||b.order-a.order||b.id.localeCompare(a.id));
    const outputs=sorted.slice(start,start+16).map(({id,tool,bytes,original_bytes})=>({id,tool,bytes,original_bytes}));
    return {outputs,next_start:start+16<sorted.length?start+16:null};
}

export async function archivePage(entry,offset=0,limit=3072,tail=false){
    if(!Number.isSafeInteger(offset)||offset<0||
        !Number.isSafeInteger(limit)||limit<4||limit>8192)throw new Error('Invalid output page range.');
    if(tail && entry){
        const size=entry.payload?.length??entry.blob.size;
        const begin=Math.max(0,size-limit);
        const data=entry.payload?.subarray(begin)??new Uint8Array(await entry.blob.slice(begin).arrayBuffer());
        let skip=0;
        while((data[skip]&192)===128)skip++;
        return {offset:begin+skip,text:new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(data.subarray(skip)),next_offset:null};
    }
    const data=await window(entry,offset,limit);
    if(!data)return null;
    const {text,size}=data,next=offset+ENCODER.encode(text).length;
    return {text,next_offset:next<size?next:null};
}

async function window(entry,offset,limit){
    if(!entry)return null;
    const size=entry.payload?.length??entry.blob.size;
    if(offset>size)throw new Error('Invalid output offset.');
    const end=Math.min(size,offset+limit);
    const data=entry.payload?.subarray(offset,end)??await entry.blob.slice(offset,end).arrayBuffer();
    const text=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(data,{stream:end<size});
    return {text,size};
}

export async function archiveSearch(entry,query,offset=0){
    if(typeof query!=='string'||!query.length||ENCODER.encode(query).length>256||!Number.isSafeInteger(offset)||offset<0)
        throw new Error('Invalid output search query or offset.');
    if(!entry)return null;
    const size=entry.payload?.length??entry.blob.size;
    if(offset>size||size>BATCH_BYTES)throw new Error('Invalid output offset or size.');
    const bytes=entry.payload??new Uint8Array(await entry.blob.arrayBuffer());
    const rows=[],queryBytes=ENCODER.encode(query).length;
    const decoder=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true});
    // Keep decoding bounded. Read ahead just enough to catch a match crossing the boundary.
    for(let base=offset;base<size;){
        let next=Math.min(size,base+64*1024);
        while((bytes[next]&192)===128)next++;
        let end=Math.min(size,next+queryBytes-1);
        while((bytes[end]&192)===128)end--;
        const text=decoder.decode(bytes.subarray(base,end));
        for(let start=text.indexOf(query);start!==-1;start=text.indexOf(query,start+query.length)){
            const at=base+ENCODER.encode(text.slice(0,start)).length;
            if(rows.length===6)return {id:entry.id,matches:rows,next_offset:at};
            const after=at+queryBytes;
            let left=Math.max(offset,at-192),right=Math.min(size,after+192);
            while((bytes[left]&192)===128)left++;
            while((bytes[right]&192)===128)right--;
            const before=decoder.decode(bytes.subarray(left,at)).split('\n').slice(-2).join('\n');
            const following=decoder.decode(bytes.subarray(after,right)).split('\n').slice(0,2).join('\n');
            rows.push({offset:at,preview:before+query+following});
            next=Math.max(next,after);
        }
        base=next;
    }
    return {id:entry.id,matches:rows,next_offset:null};
}
