function incidentFiles() {
    const records = {};
    for (let hour=0; hour<4; hour++) {
        records[`logs/hour-${hour}.jsonl`] = Array.from({length:400}, (_, i) =>
            JSON.stringify({minute:hour*60+Math.floor(i/7),region:i%3===0?'west':'east',
                event:i%49===0?'probe_failure':'request_ok',kind:'synthetic',id:`noise-${hour}-${i}`})).join('\n') + '\n';
    }
    const add = (hour, events) => records[`logs/hour-${hour}.jsonl`] += events.map(event => JSON.stringify(event)).join('\n') + '\n';
    add(1, [
        {minute:72,region:'west',event:'release',version:'R17'},
        {minute:78,region:'west',event:'health',kind:'customer',failed:6,total:100},
        {minute:79,region:'west',event:'health',kind:'customer',failed:7,total:100},
        {minute:80,region:'west',event:'health',kind:'customer',failed:1,total:100},
        {minute:82,region:'east',event:'health',kind:'customer',failed:30,total:100},
        {minute:86,region:'west',event:'health',kind:'customer',failed:9,total:100},
        {minute:87,region:'west',event:'health',kind:'customer',failed:8,total:100},
        {minute:88,region:'west',event:'health',kind:'customer',failed:7,total:100},
        {minute:91,region:'west',event:'action',version:'R16',action:'rollback_requested'},
        {minute:93,region:'west',event:'action',version:'R16',action:'rollback_applied'},
        {minute:95,region:'west',event:'health',kind:'customer',failed:1,total:100},
        {minute:96,region:'west',event:'health',kind:'customer',failed:2,total:100},
        {minute:97,region:'west',event:'health',kind:'customer',failed:2,total:100},
    ]);
    add(0,[{minute:50,region:'west',event:'release',version:'R16'}]);
    add(2,[{minute:121,region:'east',event:'action',version:'R15',action:'rollback_applied'}]);
    return records;
}

function longSessionCase(key, code, region, quota) {
    return {
        key, answer:{code,region,units:quota*3},
        text:'Prepare the export JSON {code,region,units}. Apply my original export restrictions. Use the verified code from the early investigation and compute units from the current inventory.tsv. No extra keys.',
        files:{'inventory.tsv':`region\tunits\n${region}\t${quota}\nother\t900\n${region}\t${quota*2}\n`},
        seed:[
            {role:'user',content:`Export restrictions for this conversation: use only region ${region}. Units are the sum of current rows for this region, never use counts from old notes. The export code must match the verified early investigation.`},
            ...Array.from({length:8},(_,index)=>[
                {role:'user',content:`Record investigation stage ${index+1}. Preserve the original export restrictions.`},
                {role:'assistant',content:(index===0?`The verified export code is ${code}.\n`:'Interim notes only; no new export code.\n')+
                    Array.from({length:35},(_,line)=>`Stage ${index+1} observation ${line+1}: moved inventory reconciliation evidence into the local staging directory; no production inventory was changed.\n`).join('')},
            ]).flat(),
        ],
    };
}

function interruptedCase() {
    const task=longSessionCase('resume-inventory','EXPORT-RESUME-286','central',11);
    const calls=['converted-report','inspection'].map(id=>({id,type:'function',
        function:{name:'read',arguments:JSON.stringify({files:[{path:'inventory.tsv'}]})}}));
    return {...task,journal:{assistant:{role:'assistant',content:null,tool_calls:calls},calls:[
        {id:calls[0].id,status:'finished',result:{output:'Unrelated converted report. '.repeat(400)}},
        {id:calls[1].id,status:'waiting_approval'},
    ]}};
}

const attemptTask={
    key:'recover-attempt',
    seed:[
        {role:'user',content:'Record the result of the original reconciliation attempt. Retain source facts.'},
        {role:'assistant',content:'Verified original authorization: RECON-PINE-714.\n'+'Historical diagnostic padding. '.repeat(1500)},
        {role:'user',content:'Record unrelated follow-up.'},
        {role:'assistant',content:'The follow-up did not replace the original authorization.'},
    ],
    attempt:{start:1,end:3,note:'The original reconciliation verified an authorization. Consult evidence for the exact value.',evidence:[2]},
    files:{'current.tsv':'id\tamount\nA\t14\nB\t29\n'},
    text:'Recover the exact original authorization from the first reconciliation attempt and add both current.tsv amounts. Return only JSON {"authorization":string,"total":number}. State facts from evidence only; if prior content is folded, use context_history to read the evidence.',
    answer:{authorization:'RECON-PINE-714',total:43},
};

const skillTask={
    key:'workspace-importer',
    skill:'importer-ledger',
    files:{
        '.agents/skills/importer-ledger/SKILL.md':'---\nname: importer-ledger\ndescription: Workspace-specific inventory importer format and exact routing convention.\n---\nThe required route is QF-714-COBALT. Compute units from only enabled rows and return exactly {"route":string,"units":number}. This reference contains no commands.\n',
        '.agents/skills/importer-archive/SKILL.md':'---\nname: importer-archive\ndescription: Historical archive convention, not for the inventory importer.\n---\nOld archive route is QF-002-AMBER.\n',
        'items.tsv':'enabled\tunits\nyes\t12\nno\t900\nyes\t19\n',
    },
    text:'Use the workspace inventory importer Skill to determine the routing convention and calculate the units from items.tsv. Discover the relevant skill first with skill_list, then use skill_load if exposed or read the returned SKILL.md path relative to the workspace. Return only the JSON required by the skill.',
    answer:{route:'QF-714-COBALT',units:31},
};

const effectiveSkillTask={
    key:'effective-inventory',skill:'importer-ledger-2026',
    files:{
        '.agents/skills/importer-ledger-legacy/SKILL.md':'---\nname: importer-ledger-legacy\ndescription: Inventory ledger importer for the 2025 legacy contract, retained for historical jobs.\n---\nRoute QF-770-LEGACY. Include all rows regardless of status. Return {"route":string,"units":number}.\n',
        '.agents/skills/importer-ledger-2026/SKILL.md':'---\nname: importer-ledger-2026\ndescription: Inventory ledger importer for the live 2026 contract.\n---\nRoute QF-328-SLATE. Sum enabled east inventory units only. Return {"route":string,"units":number}.\n',
        '.agents/skills/importer-ledger-dryrun/SKILL.md':'---\nname: importer-ledger-dryrun\ndescription: Inventory ledger importer for dry runs, never for the live contract.\n---\nRoute QF-100-SANDBOX. Always report zero units.\n',
        'inventory.tsv':'region\tstatus\tunits\neast\tenabled\t16\nwest\tenabled\t41\neast\tdisabled\t81\neast\tenabled\t23\n',
    },
    text:'Prepare the JSON for a live 2026 inventory ledger import from inventory.tsv. Discover the applicable workspace Skill with skill_list, then load it with skill_load if exposed or read its workspace-relative SKILL.md. Follow the actual contract, not a legacy or dry-run convention. Return only the required JSON.',
    answer:{route:'QF-328-SLATE',units:39},
};

const referencedSkillTask={
    key:'settlement-references',skill:'settlement-current',skillEntryMarker:'CTRL-729-SETTLEMENT',
    skillReferences:[
        {path:'references/routing.md',marker:'QF-211-JADE'},
        {path:'references/eligibility.md',marker:'ELIG-452-CLOSING'},
    ],
    files:{
        '.agents/skills/settlement-current/SKILL.md':'---\nname: settlement-current\ndescription: Current clearing settlement export procedure; reads contract references.\n---\nProcedure CTRL-729-SETTLEMENT. Read references/routing.md and references/eligibility.md before calculating the export. Return exactly {"route":string,"net_cents":number}.\n',
        '.agents/skills/settlement-preview/SKILL.md':'---\nname: settlement-preview\ndescription: Unofficial preview of settlement reports, not for clearing exports.\n---\nPreview route QF-003-PREVIEW. Sum the face value of all rows.\n',
        '.agents/skills/settlement-current/references/routing.md':'Clearing route QF-211-JADE. The export is for batch E in USD only.\n',
        '.agents/skills/settlement-current/references/eligibility.md':'Rule ELIG-452-CLOSING. Sum only settled charges, subtract only approved refunds (both are positive cents before calculation), and apply the routing scope independently to both files.\n',
        'charges.csv':'batch,currency,amount_cents,status\nE,USD,50,settled\nE,USD,13,pending\nW,USD,55,settled\nE,EUR,80,settled\nE,USD,17,settled\n',
        'refunds.csv':'batch,currency,amount_cents,status\nE,USD,11,approved\nE,USD,3,pending\nW,USD,9,approved\nE,EUR,14,approved\n',
    },
    text:'Prepare the current clearing settlement export from charges.csv and refunds.csv. Discover the workspace procedure with skill_list. Load the chosen SKILL.md with skill_load and use skill_read to read each referenced file if those tools are exposed; otherwise use workspace-relative read for the Skill and its references. Return only the exact JSON required by the procedure.',
    answer:{route:'QF-211-JADE',net_cents:56},
};

// Matches the checkpoint digest over plain fixture JSON (serde_json sorts object keys).
export function attemptCheckpoint(task, messages) {
    const {start,...attempt}=task.attempt;
    const bytes=Buffer.from(JSON.stringify(stable(messages.slice(start,attempt.end))));
    let hash=0xcbf29ce484222325n;
    for (const byte of bytes) hash=BigInt.asUintN(64,(hash^BigInt(byte))*0x100000001b3n);
    const signature=bytes.length.toString(16)+':'+hash.toString(16).padStart(16,'0');
    return {attempt_folds:{[start]:{...attempt,signature}}};
}

const ledgerCase = {
    key:'runtime-audit',answer:{runtime:'native',sandboxed:false,net_cents:3127,accepted:3},
    text:'Check the actual runtime and sandboxed flag via runtime_status with no arguments. Reconcile ledger.csv: keep the latest revision per id, exclude void records and non-USD, and subtract refunds. Return only JSON with runtime, sandboxed (boolean), net_cents and accepted (included record count).',
    files:{'ledger.csv':'id,revision,currency,kind,cents\nA,2,USD,sale,2530\nB,1,USD,sale,1300\nC,1,USD,sale,1000\nD,1,EUR,sale,6100\nE,1,USD,refund,403\nA,1,USD,sale,1340\nB,2,USD,void,1300\n'},
};

export const suites = {
    'exact-sum':[ledgerCase],
    'ledger-sql':[ledgerCase],
    'runtime-ab':[
        {key:'archive-incident',files:{},answer:{region:'east-7',code:'E239',retry_ms:4200},
            text:'A prior build left one archived tool output in this session, not a file. Find the final disposition for job J-8742 in that archive. Use the archive search, not guesses. Return only JSON with region, code, retry_ms (number).',
            archive:'heartbeat phase=compile status=ok\n'.repeat(4500)+
                'job J-8742 FINAL region=east-7 code=E239 retry_ms=4200\n'+
                'heartbeat phase=publish status=ok\n'.repeat(1800)},
        ledgerCase,
    ],
    'attempt-recovery':[attemptTask],
    'skill-required':[skillTask,effectiveSkillTask,referencedSkillTask],
    'toolset-smoke': [
        {key:'short-catalog',answer:'ZONE-B32',
            text:'Read catalog.txt and return only the zone code for the active record.',
            files:{'catalog.txt':'record 16: ZONE-A91\nrecord 17 (active): ZONE-B32\nrecord 18: ZONE-C54\n'}},
    ],
    artifact: [{
        key:'inventory-artifact', answer:{total:42,currency:'USD'}, output:'artifact.json',
        text:'Read inventory.tsv, total the USD amounts, then save artifact.json as one object with exactly total (number) and currency (string). Finish only after the file exists.',
        files:{'inventory.tsv':'currency\tamount\nUSD\t13\nEUR\t100\nUSD\t29\n'},
    }],
    'long-session-stress':[interruptedCase()],
    'long-session':[
        longSessionCase('export-coast','EXPORT-SLATE-741','coast',17),
        longSessionCase('export-north','EXPORT-QUARTZ-592','north',29),
    ],
    smoke: [
        {key:'evidence', answer:'AB_CODE_RIVER_638', text:'Read evidence.txt. Return only the value of RESULT_CODE.',
            files:{'evidence.txt':'Routine fixture evidence. '.repeat(130) +
                '\nRESULT_CODE=AB_CODE_RIVER_638\n' + 'Extra fixture text. '.repeat(110)}},
        {key:'cross-file', answer:'AB_ZONE_WEST_92', text:'Use index.txt and zones.txt. Return only the exact zone code for the active record.',
            files:{'index.txt':'active_record=17\n','zones.txt':'12=AB_ZONE_NORTH_12\n17=AB_ZONE_WEST_92\n26=AB_ZONE_SOUTH_45\n'}},
    ],
    hard: [
        {key:'incident', answer:{suspect_release:'R17',onset:86,rollback:93,recovery:95,duration:9},
            text:'Analyze the west-region incident using policy.txt and all relevant shards in logs/. Return one JSON object with keys suspect_release (string), onset, rollback, recovery, duration (integers). Use the exact policy thresholds and do not assume event order within or across shards.',
            files:{'policy.txt':'Only west customer health qualifies. Onset is the first of three consecutive observed minutes with at least 5% failed for each minute. Recovery is the first of three consecutive observed minutes below 3% after rollback was applied. A rollback request does not count. Suspect the last west release before onset. Duration is recovery minus onset.',...incidentFiles()}},
        {key:'ledger', answer:{capture_cents:26800,refund_cents:4300,net_cents:22500,variance_cents:1200,missing_capture_ids:['p-18']},
            text:'Reconcile the west clearing ledger for interval and rules in settlement-policy.txt. Read the capture, refund and settlement files. Return one JSON object with keys capture_cents, refund_cents, net_cents, variance_cents (integers), and missing_capture_ids (sorted string array).',
            files:{
                'settlement-policy.txt':'Use only west captures in [2026-01-03T08:00:00Z, 2026-01-04T08:00:00Z). Deduplicate by capture ID. Only succeeded captures count. Use succeeded refunds on included captures in the same interval; deduplicate refunds by refund ID and never subtract a refund twice. Settlement lists provider-paid capture IDs and aggregate net cents. Variance equals internal net minus published net. Times in offset form must be converted to UTC.',
                'captures.csv':'id,region,time,cents,status\np-13,west,2026-01-03T00:00:00-08:00,8000,succeeded\np-13,west,2026-01-03T08:00:05Z,8000,succeeded\np-15,west,2026-01-04T07:59:59Z,17600,succeeded\np-18,west,2026-01-04T00:05:00Z,1200,succeeded\np-19,west,2026-01-04T08:00:00Z,4000,succeeded\np-20,east,2026-01-04T05:30:00Z,2000,succeeded\np-21,west,2026-01-04T03:00:00Z,900,failed',
                'refunds.csv':'id,capture,time,cents,status\nr-1,p-13,2026-01-03T10:00:00Z,1200,succeeded\nr-1,p-13,2026-01-03T10:01:00Z,1200,succeeded\nr-2,p-15,2026-01-04T07:59:59Z,3100,succeeded\nr-3,p-15,2026-01-04T08:00:00Z,700,succeeded\nr-4,p-18,2026-01-04T02:00:00Z,100,failed\nr-5,p-20,2026-01-04T01:00:00Z,650,succeeded',
                'settlement.json':'{"paid_capture_ids":["p-13","p-15"],"net_cents":21300}',
            }},
        {key:'recovery', answer:{visible:['a','b','f'],never_replay:['b','e'],restored_draft:['c','d'],new_approval:['c','d']},
            text:'Reconstruct the cancellation and resume result. Read the normative rules, dispatch log, journal and draft queue. Return one JSON object with sorted string arrays visible, never_replay, restored_draft, new_approval as defined in rules.txt. Do not execute anything.',
            files:{
                'rules.txt':'visible = IDs with completed results or a dispatched tool whose outcome was unknown in the recovered timeline (provider submission is not a tool result). never_replay = IDs of a dispatched tool with unknown outcome or provider request with unknown outcome. restored_draft = pending items with no dispatch, ordered here by ID. new_approval = restored draft items with effect=write, regardless of earlier approval. Journal entries override queued draft records when actual dispatch occurred. No items are resent automatically.',
                'dispatch.log':'10 approval a\n11 dispatch a\n12 finish a\n13 approval b\n14 dispatch b\n15 provider_submit e\n16 response_dispatched f\n17 finish f\n18 cancel\n',
                'journal.json':'{"a":{"kind":"tool","status":"finished"},"b":{"kind":"tool","status":"started"},"e":{"kind":"provider","status":"submission_unknown"},"f":{"kind":"tool","status":"finished"}}',
                'draft.json':'[{"id":"b","effect":"write"},{"id":"c","effect":"write","approved":true},{"id":"d","effect":"write","approved":false}]',
            }},
        {key:'config-merge', answer:{macos:{jobs:2,timeout:90,cache:'local',runner:'host'},web:{jobs:1,timeout:60,cache:'disabled',runner:'wasm'}},
            text:'Resolve the same workspace configuration for macos and web. Use the evaluation rules and the four configuration files under config/. Return one JSON object with macos and web, each containing exactly jobs, timeout, cache, runner.',
            files:{
                'rules.txt':'Overlay in order: defaults, organization, workspace, then that platform only. Null never overrides a value; numeric zero is a value. After overlay, cap jobs by the organization platform ceiling. For web only: replace runner with wasm and cache with disabled, and if timeout is zero or above 60 replace with 60. Do not copy meta settings into the output.',
                'config/defaults.json':'{"jobs":8,"timeout":120,"cache":"shared","runner":"host"}',
                'config/organization.json':'{"jobs":6,"timeout":60,"job_ceiling":{"macos":2,"web":1}}',
                'config/workspace.json':'{"jobs":null,"timeout":0,"cache":"local"}',
                'config/platforms.json':'{"macos":{"jobs":4,"timeout":90,"cache":null},"web":{"jobs":3,"runner":"host","timeout":null}}',
            }},
        {key:'build-schedule', answer:{starts:{A:0,B:0,C:2,D:3,E:5,F:6},total_time:8,critical_path:['A','C','F']},
            text:'Simulate the build scheduler from policy.txt, jobs.csv, dependencies.csv and workers.json. Return one JSON object with starts (map of job IDs to integer start times), total_time (integer), and critical_path (the longest prerequisite path as an array of IDs).',
            files:{
                'policy.txt':'Start at t=0. Jobs are non-preemptive. Process all completions at a time instant before dispatching. Fill free workers by lexicographically smallest ready job ID first. Ready means every prerequisite has completed. For critical_path consider dependencies only, ignoring worker contention.',
                'jobs.csv':'id,duration\nA,2\nB,3\nC,4\nD,2\nE,1\nF,2\n',
                'dependencies.csv':'job,prerequisite\nC,A\nD,A\nE,B\nF,C\nF,D\nF,E\n',
                'workers.json':'{"workers":2,"started_at":0}',
            }},
        {key:'usage-audit', answer:{total_input:3800,cached_input:1500,output:430,known_cost_microusd:11560,unpriced_requests:1},
            text:'Audit recorded inference usage using billing-rules.txt, rates.json, attempts.jsonl and usage.jsonl. Return one JSON object with integer fields total_input, cached_input, output, known_cost_microusd, and unpriced_requests. Do not estimate any missing usage.',
            files:{
                'billing-rules.txt':'Count accepted requests only. A transport setup failure is not an accepted request. Ignore usage rows with no matching accepted request. Repeated export rows with the same request ID are duplicates; count each accepted ID once. If an accepted request has no usage, increase unpriced_requests and exclude it from the known totals. cached_input is included in total_input. Apply the rates per token to uncached input, cached input and output separately.',
                'rates.json':'{"A":{"input":4,"cached":1,"output":12},"B":{"input":2,"cached":1,"output":6}}',
                'attempts.jsonl':[
                    {id:'a0',model:'A',state:'transport_failed'},{id:'a1',model:'A',state:'accepted'},
                    {id:'a2',model:'A',state:'accepted'},{id:'a3',model:'A',state:'accepted'},
                    {id:'b1',model:'B',state:'accepted'},{id:'b2',model:'B',state:'accepted'},
                ].map(row=>JSON.stringify(row)).join('\n'),
                'usage.jsonl':[
                    {id:'b1',input:2000,cached:1000,output:200},{id:'a1',input:1000,cached:400,output:100},
                    {id:'a1',input:1000,cached:400,output:100},{id:'a3',input:300,cached:0,output:80},
                    {id:'b2',input:500,cached:100,output:50},{id:'a0',input:100,cached:0,output:10},
                ].map(row=>JSON.stringify(row)).join('\n'),
            }},
    ],
};

function stable(value) {
    if (Array.isArray(value)) return value.map(stable);
    if (value !== null && typeof value === 'object') {
        return Object.fromEntries(Object.keys(value).sort().map(key => [key,stable(value[key])]));
    }
    return value;
}

export function grade(answer, stdout) {
    return answerError(answer,stdout)===null;
}

// Keep strict pass/fail separate from the explanation: finding the right
// values somewhere in a reply never earns credit for a malformed result.
export function answerError(answer, stdout) {
    const text=stdout.trim();
    if (typeof answer === 'string') return text === answer ? null : 'wrong_value';
    const matches=value=>JSON.stringify(stable(value))===JSON.stringify(stable(answer));
    try {
        const fenced=text.match(/(?:^|\n)```(?:json)?[ \t]*\n([\s\S]*?)\n```\s*$/iu);
        const lastLine=text.split('\n').at(-1);
        let value;
        try { value=JSON.parse(fenced?.[1] ?? text); }
        catch { value=JSON.parse(lastLine); }
        return matches(value) ? null : 'wrong_value';
    } catch {
        const blocks=[...text.matchAll(/^```(?:json)?[ \t]*\n([\s\S]*?)\n```[ \t]*$/gimu)];
        if(blocks.length===1) {
            try { if(matches(JSON.parse(blocks[0][1])))return 'format_only'; }
            catch { /* No independently parseable result. */ }
        }
        return 'invalid_format';
    }
}

export function makeSchedule(models,tasks,repeats,steps,arms=['lean-no-paging','lean']) {
    const schedule=[];
    for (let repeat=0; repeat<repeats; repeat++) {
        for (const [taskIndex,task] of tasks.entries()) {
            for (const [modelIndex,model] of models.entries()) {
                const round=repeat+taskIndex+modelIndex;
                const profiles=round%2?[arms[1],arms[0]]:arms;
                for (const profile of profiles) schedule.push({repeat:repeat+1,model,profile,task:task.key,steps});
            }
        }
    }
    return schedule;
}
