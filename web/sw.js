/* Build script prefixes the verified static asset list into service-worker.js. */
const {version,precache,lazy} = self.HARNESS_BUILD;
const scope = self.registration.scope;
const scopeUrl = new URL(scope);
const prefix = `harness-pwa:${scope}:`;
const cacheName = prefix+version;
const lazyCacheName = cacheName+':lazy';
const urls = new Set(precache.map(asset => new URL(asset.url,scope).href));
const optional = new Map(lazy.map(asset => [new URL(asset.url,scope).href,asset.sha256]));
const legacyValidator = ['plugins/worker.js','plugin-pkg/validator.js','plugin-pkg/validator_bg.wasm'].map(path=>new URL(path,scope).href);
async function matches(response,sha256) {
    if (!response.ok) return false;
    const bytes = await response.clone().arrayBuffer();
    const digest = [...new Uint8Array(await crypto.subtle.digest('SHA-256',bytes))].map(b => b.toString(16).padStart(2,'0')).join('');
    return digest === sha256;
}
async function fetchVerified(url,sha256) {
    const options = {credentials:'omit',redirect:'error'};
    let response = await fetch(url,options);
    if (!response.ok) return response;
    if (!await matches(response,sha256)) {
        // A release can change an asset while its HTTP cache entry is still fresh.
        response = await fetch(url,{...options,cache:'reload'});
        if (!await matches(response,sha256)) return Response.error();
    }
    return response;
}
async function loadOptional(url) {
    const cache = await caches.open(lazyCacheName).catch(()=>null);
    const cached = await cache?.match(url);
    if (cached) return cached;
    const response = await fetchVerified(url,optional.get(url));
    if (cache && response.ok) await cache.put(url,response.clone()).catch(()=>{});
    return response;
}
self.addEventListener('install',event => event.waitUntil((async () => {
    const cache = await caches.open(cacheName);
    try {
        for (const asset of precache) {
            const url = new URL(asset.url,scope).href;
            const response = await fetchVerified(url,asset.sha256);
            if (!response.ok) throw new Error('Missing or mismatched PWA asset');
            await cache.put(url,response);
        }
    } catch (error) {await caches.delete(cacheName); throw error;}
})()));
self.addEventListener('activate',event => event.waitUntil((async () => {
    for (const name of await caches.keys()) {
        if (!name.startsWith(prefix) || name === cacheName || name === lazyCacheName) continue;
        try {
            const old = await caches.open(name);
            // Older releases stored the validator in the core cache. Leave other
            // previously precached downloads behind.
            const candidates = name.endsWith(':lazy') ? (await old.keys()).map(request=>request.url) : legacyValidator;
            for (const url of candidates) {
                if (!optional.has(url)) continue;
                const response = await old.match(url);
                if (response && await matches(response,optional.get(url))) await (await caches.open(lazyCacheName)).put(url,response);
            }
        } catch {} // Optional assets must not prevent activation.
        await caches.delete(name);
    }
    await self.clients.claim();
})()));
self.addEventListener('fetch',event => {
    if (event.request.method !== 'GET') return;
    const url = new URL(event.request.url);
    if (url.origin !== scopeUrl.origin) return;
    const atScope = url.pathname === scopeUrl.pathname;
    if (url.search) {
        if (!atScope || event.request.mode !== 'navigate') return;
        const params = [...url.searchParams];
        if (new Set(params.map(([key])=>key)).size !== params.length || params.some(([key,value])=>
            !((key === 'lang' && /^[a-z]{2}(?:-[A-Z]{2})?$/u.test(value)) ||
                ((key === 'view' || key === 'settings') && value === 'plugins')))) return;
    }
    // UI hints do not enter the cache key or allow other query requests.
    const target = atScope ? new URL('index.html',scope).href : url.href;
    if (optional.has(target) && !event.request.headers.has('authorization') && !event.request.headers.has('range')) {
        event.respondWith(loadOptional(target));
        return;
    }
    if (!urls.has(target)) return;
    event.respondWith((async () => (await caches.open(cacheName)).match(target).then(cached => cached || fetch(event.request)))());
});
let updating;
const replies = new Map();
async function activateSafely() {
    if (updating) return;
    updating = true;
    const id = crypto.randomUUID();
    let pages = [];
    try {
        pages = (await self.clients.matchAll({type:'window',includeUncontrolled:true})).filter(client => client.url.startsWith(scope));
        if (!pages.length) return;
        const acks = pages.map(page => new Promise(resolve => {
            const timer = setTimeout(() => {replies.delete(page.id); resolve(false);},3000);
            replies.set(page.id,{id,resolve:value => {clearTimeout(timer); replies.delete(page.id); resolve(value);}});
            page.postMessage({type:'pwa_lock',id});
        }));
        const ready = (await Promise.all(acks)).every(Boolean);
        const current = (await self.clients.matchAll({type:'window',includeUncontrolled:true})).filter(client => client.url.startsWith(scope));
        if (!ready || current.some(client => !pages.some(page => page.id === client.id))) throw new Error('Another tab is busy or unavailable');
        await self.skipWaiting();
    } catch {
        for (const page of pages) page.postMessage({type:'pwa_unlock',id});
    } finally {updating = false;}
}
self.addEventListener('message',event => {
    if (!event.source?.url?.startsWith(scope)) return;
    // The first page may have loaded its language before it was controlled.
    if (event.data?.type === 'pwa_locale' && typeof event.data.code === 'string' && /^[a-z]{2}(?:-[A-Z]{2})?$/u.test(event.data.code)) {
        const url = new URL(`locale-packs/${event.data.code}.json`,scope).href;
        if (optional.has(url)) event.waitUntil(loadOptional(url).catch(()=>{}));
    }
    if (event.data?.type === 'pwa_update') event.waitUntil(activateSafely());
    if (event.data?.type === 'pwa_idle') {
        const reply = replies.get(event.source.id);
        if (reply?.id === event.data.id) reply.resolve(event.data.idle === true);
    }
});
