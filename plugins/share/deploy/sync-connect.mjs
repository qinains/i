// Offline snapshots for the CLI, browser viewer and standalone local relay.
import {readFile, writeFile} from 'node:fs/promises';
import {fileURLToPath} from 'node:url';
import {resolve} from 'node:path';
const root=fileURLToPath(new URL('../',import.meta.url));
const connect=process.env.CONNECT_REPO||resolve(root,'../../../connect.lninl.com');
const ice=process.env.ICE_REPO||resolve(root,'../../../ice.lninl.com');
async function copy(src,target){
  const body=(await readFile(src,'utf8')).replace("from './room-mqtt.js'", "from './mqtt.mjs'").replace("from './mqtt.js'", "from './connect-mqtt.mjs'");
  const dest=resolve(root,target);
  if(process.argv.includes('--check')){
    if(await readFile(dest,'utf8')!==body) throw Error(`Stale SDK snapshot: ${target}`);
  } else await writeFile(dest,body);
}
for(const [src,dest] of [['mqtt','connect-mqtt'],['room-mqtt','mqtt'],['rooms','connect-rooms'],['peer','connect-peer']])
  await copy(resolve(connect,`sdk-web/${src}.js`),`${dest}.mjs`);
await copy(resolve(ice,'sdk-web/discovery.js'),'ice-discovery.mjs');
await copy(resolve(ice,'sdk-web/ice.js'),'ice-config.mjs');
for(const name of ['mod.rs','hub.rs','hub/tests.rs','mqtt.rs'])
  await copy(resolve(connect,'server/src/share',name),'relay/src/share/'+name);
