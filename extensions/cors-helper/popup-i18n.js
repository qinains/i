export function selectLocale(preferences,supported){
    for(const value of preferences){
        if(typeof value!=='string')continue;
        const parts=value.toLowerCase().split('-'),[family]=parts;
        const code=family==='zh'?(parts.includes('hans')?'zh-CN':
            parts.some(part=>['hant','tw','hk','mo'].includes(part))?'zh-TW':'zh-CN'):family;
        if(supported.includes(code))return code;
    }
    return 'en';
}
