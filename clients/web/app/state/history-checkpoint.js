// Only immutable controller-owned JSON receives a lineage token. A new full snapshot
// cannot inherit an old prefix by matching a session id, length or offset.
const lineage=new WeakMap();
const changeTokens=new WeakMap();
// Rewind rows are flat JSON. Only adopt the bounded, application-owned
// array; callers replace it rather than mutating it when a new edit lands.
export function changeToken(rows){
    if(!Array.isArray(rows)||!rows.length||rows.length>8)return;
    if(!changeTokens.has(rows)){
        if(rows.some(row=>!row||Object.getPrototypeOf(row)!==Object.prototype||
            Object.values(row).some(value=>value!==null&&!['string','number'].includes(typeof value))))return;
        rows.forEach(Object.freeze);
        changeTokens.set(Object.freeze(rows),{});
    }
    return changeTokens.get(rows);
}
function freezeJson(value){
    if(value&&typeof value==='object'){
        for(const child of Object.values(value))freezeJson(child);
        Object.freeze(value);
    }
}
function checkpointRows(rows,parent){
    for(const row of rows)freezeJson(row);
    const history=Object.freeze(parent?parent.concat(rows):rows);
    lineage.set(history,Object.freeze({token:{},parent:lineage.get(parent)?.token,offset:parent?.length??0}));
    return history;
}
export function historyLineage(history,adopt=false){
    if(adopt&&!lineage.has(history))checkpointRows(history);
    return lineage.get(history);
}

// Each WASM turn starts with a full snapshot. Only acknowledge deltas
// after the browser has committed that exact history and tool journal.
export function historyCheckpoint(record,commit){
    let base;
    return async snapshot=>{
        const previous=record.history;
        if(Object.hasOwn(snapshot,'history')){
            if(!Array.isArray(snapshot.history))throw new Error('Invalid saved session.');
            record.history=checkpointRows(snapshot.history);
        }else{
            if(!base||base!==record.history||base.length!==snapshot.history_offset||
                !Array.isArray(snapshot.history_append))throw new Error('Invalid saved session.');
            if(snapshot.history_append.length)record.history=checkpointRows(snapshot.history_append,base);
        }
        base=undefined;
        const history=record.history;
        await commit(snapshot,previous);
        if(record.history!==history)throw new Error('Invalid saved session.');
        base=history;
        return 'history-delta-v1';
    };
}

export function contextVersions(record){
    const undo=record.contextUndo;
    return [record.contextFolds??null,...(undo?[undo.folds??null,...(undo.older??[])]:[])];
}

export function rememberProjection(record,before,next){
    if((!Object.keys(before??{}).length&&!Object.keys(next??{}).length)||
        JSON.stringify(before)===JSON.stringify(next))return;
    const older=contextVersions(record).slice(1,4);
    const encoder=new TextEncoder();
    while(older.length&&encoder.encode(JSON.stringify(older)).length>512*1024)older.pop();
    record.contextUndo={folds:before,older};
}

export function popProjection(record){
    const {folds,older=[]}=record.contextUndo;
    record.contextFolds=folds??null;
    if(older.length)record.contextUndo={folds:older[0],older:older.slice(1)};
    else delete record.contextUndo;
}

