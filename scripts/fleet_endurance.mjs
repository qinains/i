// From repo root: node scripts/fleet_endurance.mjs smoke|soak|evaluate [NEW_OR_RESUMED_DIR] [seed]
// Soak credits only measured time inside passing batches; no offline time.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdirSync, readFileSync, writeFileSync, existsSync, renameSync, unlinkSync, statfsSync} from 'node:fs';
import {join} from 'node:path';

const [mode, dir, rawSeed, ...extra] = process.argv.slice(2);
assert(['evaluate', 'smoke', 'soak'].includes(mode) && !extra.length);
const env = {CARGO_PROFILE_DEV_DEBUG:'0', CARGO_PROFILE_TEST_DEBUG:'0', CARGO_INCREMENTAL:'0', CARGO_TARGET_DIR:'target'};
for (const k of ['HOME','PATH','CARGO_HOME','RUSTUP_HOME','RUSTUP_TOOLCHAIN','TMPDIR','LANG','SDKROOT','DEVELOPER_DIR'])
    if (process.env[k]) env[k] = process.env[k];
const run = (bin, ...args) => execFileSync(bin, args, {env, stdio:['ignore','pipe','inherit'], encoding:'utf8', timeout:300_000});
const cargo = (op, ...args) => run('cargo', op, '--locked','--offline','--features=bundled', ...args);
if (mode === 'evaluate') {
    cargo('build','--bin=i');
    const paired = JSON.parse(run(process.execPath, 'scripts/check_fleet_autonomy.mjs','target/debug/i','12','--measure'));
    const coding = JSON.parse(run(process.execPath, 'scripts/check_fleet_coding.mjs','target/debug/i'));
    const {solo,auto} = coding;
    const cost_pct = 100*(auto.micros / solo.micros - 1);
    const quality = auto.success_rate >= solo.success_rate && auto.first_pass_rate >= solo.first_pass_rate;
    const timing = Object.fromEntries(Object.entries(paired.results).map(([k,r])=>[k,r.delta_pct]));
    const pass = paired.pass && quality && cost_pct <= 20;
    console.log(JSON.stringify({pass, quality, timing, cost_pct, solo, auto, paired, coding}));
    if (!pass) process.exitCode = 1;
} else {
    assert(dir, 'supply a dedicated state directory');
    const matrix = [
        ['i','agent','persistent_goal_stops_after_429_or_a_lost_child_receipt'],
        ['i','agent','lost_follow_up_receipt_keeps_exactly_one_hold_without_replay'],
        ['i','agent','crash_replays_local_receipt_once_only_to_its_original_turn_and_goal'],
        ['i','agent','blocked_middle_task_does_not_cancel_an_independent_sibling'],
        ['i','fleet_maintenance','resident_owner_keeps_its_catalog_but_cannot_auto_approve'],
        ['i-session',null,'full_disk_mid_frame_does_not_acknowledge_uncommitted_state'],
        ['i-services',null,'revocation_during_writer_wait_prevents_unlock_and_dispatch'],
        ['i-services',null,'interrupted_post_requires_an_exact_original_receipt'],
        ['i-services',null,'two_processes_one_dispatch_and_no_replay_after_abrupt_exit'],
    ];
    const seed = Number(rawSeed ?? 1701);
    assert(Number.isSafeInteger(seed) && seed > 0 && seed <= 0xffffffff);
    mkdirSync(dir, {recursive:true, mode:0o700});
    const lock=join(dir,'running'), file=join(dir,'progress.json');
    writeFileSync(lock,String(process.pid),{flag:'wx',mode:0o600});
    try {
        const hash=createHash('sha256');
        const sources=run('rg','--files','-g','*.rs','-g','Cargo.*','apps','plugins','crates','clients','tests').trim().split('\n').sort();
        for(const path of [...sources,'Cargo.lock','Cargo.toml','scripts/fleet_endurance.mjs']) {
            hash.update(path).update('\0').update(readFileSync(path)).update('\0');
        }
        const revision=hash.digest('hex');
        const initial={mode,seed,revision,batches:0,ms:0};
        const state=existsSync(file)?JSON.parse(readFileSync(file,'utf8')):initial;
        for(const key of ['mode','seed','revision']) assert.equal(state[key],initial[key],'different run: use a new directory');
        assert(Number.isSafeInteger(state.batches)&&state.batches>=0&&Number.isFinite(state.ms)&&state.ms>=0);
        const need=86_400_000;
        while (mode==='smoke' ? state.batches<1 : state.ms<need) {
            const fs=statfsSync('.');
            assert(fs.bavail*fs.bsize>1024**3,'less than 1 GiB free');
            let x=(seed+state.batches)>>>0;
            const order=[...matrix];
            for(let i=order.length-1;i>0;i--) {
                x=(Math.imul(x,1664525)+1013904223)>>>0;
                const j=x%(i+1);
                [order[i],order[j]]=[order[j],order[i]];
            }
            const start=performance.now();
            for(const [pkg,target,name] of order) {
                console.error('batch',state.batches+1,name);
                const log=cargo('test','-pi',...(target?['--test',target]:['-p',pkg,'--lib']),'--',name,'--test-threads=1');
                assert(log.includes(name+' ... ok') && /test result: ok\. 1 passed; 0 failed;/.test(log),log);
            }
            const duration=performance.now()-start;
            assert(duration<300_000,'suspended or slow batch: no credit');
            state.batches++;
            state.ms+=duration;
            writeFileSync(file+'.tmp',JSON.stringify(state),{flag:'wx',mode:0o600,flush:true});
            renameSync(file+'.tmp',file);
            console.log(JSON.stringify({...state,soak_pass:mode==='soak'&&state.ms>=need}));
        }
    } finally {unlinkSync(lock);}
}
