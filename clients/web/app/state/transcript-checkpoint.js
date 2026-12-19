// Only controller-owned transcripts opt in. Indexed slots in the sealed
// prefix are immutable; streaming text, pending calls and the open tool group
// stay editable. Clicking an older disclosure forks the array, not the turn.
const markers=new WeakMap();
function freeze(value){
    if(value&&typeof value==='object'){
        for(const child of Object.values(value))freeze(child);
        Object.freeze(value);
    }
}
export function transcriptStart(lines,base,revision){
    const marker=markers.get(lines);
    return marker&&base?.token===marker.token&&base.revision===revision?base.length:0;
}
export function sealTranscript(lines,revision,start){
    let marker=markers.get(lines);
    if(!marker){
        marker={token:{},length:0};
        markers.set(lines,marker);
    }
    while(marker.length<lines.length){
        const index=marker.length,line=lines[index];
        if(line.pending||line.calls&&(index===lines.length-1||line.calls.some(c=>c.pending)))break;
        freeze(line);
        Object.defineProperty(lines,index,{writable:false,configurable:false});
        marker.length++;
    }
    return {token:marker.token,length:marker.length,start,revision};
}

export function setDisclosure(record,target,expanded){
    if(!Object.isFrozen(target)){target.expanded=expanded;return false;}
    const lines=record.transcript.slice();
    const index=lines.findIndex(line=>line===target||line.calls?.includes(target));
    if(index<0)return false;
    const line=lines[index];
    lines[index]=line===target?{...line,expanded}:
        {...line,calls:line.calls.map(call=>call===target?{...call,expanded}:call)};
    record.transcript=lines;
    return true;
}
