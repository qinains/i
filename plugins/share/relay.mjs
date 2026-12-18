// Compatibility launcher for existing Node service units. New units run Rust directly.
import {spawn} from 'node:child_process';
import {existsSync} from 'node:fs';
import {join} from 'node:path';
const cwd=import.meta.dirname;
const packaged=join(cwd,'i-share-relay');
const binary=existsSync(packaged)?packaged:join(cwd,'relay/target/release/i-share-relay');
const relay=spawn(binary,[],{cwd,stdio:'inherit'});
for(const signal of ['SIGINT','SIGTERM']) process.on(signal,()=>relay.kill(signal));
relay.once('exit',code=>{process.exitCode=code??1;});
