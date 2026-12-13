import {test as base,expect} from '@playwright/test';
import http from 'node:http';
import {mkdtemp,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
const usedWebKitPorts=new Set();

// WebKit's ephemeral context rejects real OPFS on macOS; each test gets its
// own persistent profile rather than mocking away the storage boundary.
export const test = base.extend({
    // Persistent WebKit startup/storage reset has a separate budget; test bodies
    // retain their normal 30-second limit, including all behavioral assertions.
    context: [async ({browser,browserName,playwright,baseURL,viewport,acceptDownloads},use,testInfo) => {
        let alias;
        if (browserName === 'webkit') {
            // macOS WebKit also shares OPFS across persistent profiles with the
            // same origin. An ephemeral loopback port isolates each test origin.
            alias = http.createServer((req,res) => {
                const upstream = http.request(new URL(req.url,baseURL),{method:req.method,headers:req.headers},response => {
                    res.writeHead(response.statusCode,response.headers); response.pipe(res);
                });
                upstream.on('error',() => res.destroy()); res.on('close',() => upstream.destroy()); req.pipe(upstream);
            });
            await new Promise(resolve => alias.listen(0,'127.0.0.1',resolve));
            // macOS can recycle a just-closed ephemeral port within one run.
            // OPFS is origin-scoped even across these persistent profiles.
            for(let attempts=0;usedWebKitPorts.has(alias.address().port);attempts++){
                if(attempts>=64)throw new Error('Cannot allocate a fresh WebKit test origin.');
                await new Promise(resolve=>alias.close(resolve));
                await new Promise(resolve=>alias.listen(0,'127.0.0.1',resolve));
            }
            usedWebKitPorts.add(alias.address().port);
        }
        const options = {baseURL:alias ? `http://127.0.0.1:${alias.address().port}` : baseURL,viewport,acceptDownloads,
            // Playwright routing cannot intercept requests owned by a worker.
            // PWA suites exercise workers; model-routing suites isolate that layer.
            serviceWorkers:testInfo.file.endsWith('pwa.spec.mjs')?'allow':'block'};
        let context,profile;
        try {
            if(alias)profile=await mkdtemp(join(tmpdir(),'i-harness-webkit-'));
            context = browserName === 'webkit'
                ? await playwright.webkit.launchPersistentContext(profile,{...options,headless:true})
                : await browser.newContext(options);
            if(alias){
                // Ports can also recur across worker restarts or separate runs.
                // Reset only this reserved test origin, once before app startup;
                // reloads within the test must retain the actual OPFS contents.
                await base.step('Reset OPFS in a dedicated WebKit setup page',async()=>{
                    const setup=await context.newPage();
                    await setup.route('**/__harness_test_storage__',route=>route.fulfill({contentType:'text/html',body:'<!doctype html><title>Test storage setup</title>'}));
                    await setup.goto('/__harness_test_storage__');
                    await setup.evaluate(async()=>{const root=await navigator.storage.getDirectory();for await(const name of root.keys())await root.removeEntry(name,{recursive:true});});
                    // Keep a blank window until the test page opens; closing the last
                    // window can terminate a persistent WebKit process.
                    await setup.goto('about:blank');
                });
            }
            await use(context);
        } finally {
            try{await context?.close();}
            finally{
                if(alias){alias.closeAllConnections();await new Promise(resolve=>alias.close(resolve));}
                if(profile)await rm(profile,{recursive:true,force:true,maxRetries:3});
            }
        }
    }, {timeout:60_000}],
});
export {expect};
