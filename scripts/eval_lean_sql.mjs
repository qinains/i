import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
import {suites} from './eval_lean_cases.mjs';

export const executor=fileURLToPath(new URL('./eval_sqlite.py',import.meta.url));
const csv=suites['ledger-sql'][0].files['ledger.csv'];
const maxBytes=4096;

export function sqlTool(exec) {
    return {
        name:'query_sql',
        description:'Run a read-only SQLite SELECT (WITH allowed) on ledger.csv, available as ledger(id TEXT, revision INTEGER, currency TEXT, kind TEXT, cents INTEGER). Returns columns and up to 64 rows.',
        parameters:{type:'object',properties:{sql:{type:'string',minLength:1,maxLength:maxBytes}},
            required:['sql'],additionalProperties:false},
        exec,
    };
}

export function validSqlCall({name,arguments:args}) {
    return name==='query_sql' && typeof args?.sql==='string' && Object.keys(args).length===1
        && Buffer.byteLength(args.sql)<=maxBytes && args.sql.trim().length>0 && !args.sql.includes('\0');
}

// Only the statement comes from the model. Never resolve a model-supplied path
// or forward the parent environment to the disposable SQLite process.
export function queryFixture(sql,ledger=csv) {
    const windows=process.platform==='win32';
    const child=spawnSync(windows?'python':'python3',['-I','-S','-B',executor],{
        input:JSON.stringify({sql,csv:ledger}),encoding:'utf8',timeout:windows?15000:3000,killSignal:'SIGKILL',
        env:{PATH:process.env.PATH,...(windows?{SystemRoot:process.env.SystemRoot}:{})},
        maxBuffer:32*1024,windowsHide:true,
    });
    const output=child.stdout?.trim();
    if(!child.error && output && !/[\r\n]/u.test(output) &&
        (child.status===0 || (child.status===1 && output.startsWith('ERROR:')))) return output;
    return 'ERROR: SQLite fixture process unavailable or limit exceeded';
}

export function checkSqlFixture() {
    const result=queryFixture('SELECT COUNT(*) FROM ledger');
    if(result.startsWith('ERROR:') || JSON.parse(result)?.rows?.[0]?.[0]!==csv.trim().split('\n').length-1)
        throw Error('Read-only SQL fixture unavailable; check Python 3.11+ and SQLite limits before running either arm');
}
