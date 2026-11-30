export function modelDeadline(parent,{idleMs,totalMs},timers=globalThis){
    const controller=new AbortController(),signal=AbortSignal.any([parent,controller.signal]);
    let idle,total,disposed=false;
    function clear(){timers.clearTimeout(idle);timers.clearTimeout(total);}
    function schedule(ms,message){
        const timer=timers.setTimeout(()=>controller.abort(new DOMException(message,'TimeoutError')),ms);
        timer?.unref?.();
        return timer;
    }
    function touch(){
        timers.clearTimeout(idle);
        if(!disposed&&!signal.aborted)idle=schedule(idleMs,'No model response data received before the inactivity deadline. Previously committed files are retained; check the endpoint or retry manually.');
    }
    signal.addEventListener('abort',clear,{once:true});
    if(!signal.aborted){total=schedule(totalMs,'Model request exceeded its overall deadline. Previously committed files are retained; retry manually.');touch();}
    return {signal,touch,dispose(){disposed=true;clear();signal.removeEventListener('abort',clear);}};
}
