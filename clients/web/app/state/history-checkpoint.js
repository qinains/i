// Each WASM turn starts with a full snapshot. Only acknowledge deltas
// after the browser has committed that exact history and tool journal.
export function historyCheckpoint(record,commit){
    let base;
    return async snapshot=>{
        if(Object.hasOwn(snapshot,'history')){
            if(!Array.isArray(snapshot.history))throw new Error('Invalid saved session.');
            record.history=snapshot.history;
        }else{
            if(!base||base!==record.history||base.length!==snapshot.history_offset||
                !Array.isArray(snapshot.history_append))throw new Error('Invalid saved session.');
            if(snapshot.history_append.length)record.history=base.concat(snapshot.history_append);
        }
        base=undefined;
        const history=record.history;
        await commit(snapshot);
        if(record.history!==history)throw new Error('Invalid saved session.');
        base=history;
        return 'history-delta-v1';
    };
}

