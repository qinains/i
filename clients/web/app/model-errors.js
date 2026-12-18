const REQUEST_ID=/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/iu;
const BALANCE_CODE='insufficient_balance_error';

export function modelBalanceError(text){
    // The browser WASM adapter carries the model HTTP error as a string.
    const body=/^(?:Error: )?(?:(?:model_submission_unknown|provider_http_error): )?API 402: ([\s\S]*)$/u.exec(text)?.[1];
    if(body===undefined)return null;
    let response;
    try{response=JSON.parse(body);}catch{}
    const error=response?.error;
    const message=typeof error?.message==='string'?error.message:body;
    if(error?.code!==BALANCE_CODE&&error?.type!==BALANCE_CODE&&!/^Insufficient Balance(?:\s*\(|\s*$)/iu.test(message))return null;
    const embedded=/\(request_id:\s*([0-9a-f-]+)\)/iu.exec(message)?.[1];
    const requestId=[error?.request_id,response?.request_id,embedded].find(value=>typeof value==='string'&&REQUEST_ID.test(value));
    return {requestId};
}
