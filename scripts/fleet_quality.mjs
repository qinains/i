// Offline only: node scripts/fleet_quality.mjs REPORT.json [REPORT.json ...]
// Supply one --task-report per attempt, including failures. No directory scans.
import {readFileSync, statSync} from 'node:fs';

const fields = ['corroborated', 'not_observed', 'duplicate', 'unverified'];
const count = n => Number.isSafeInteger(n) && n >= 0;
const measure = n => Number.isFinite(n) && n >= 0 && n <= Number.MAX_SAFE_INTEGER;

// An incomplete metric stays unknown even when subsequent reports are complete.
function add(total, value, valid = count) {
    return total !== null && valid(value) && valid(total + value) ? total + value : null;
}

function tokens(usage, lanes, key) {
    const total = usage[key];
    if (total?.reported_responses !== usage.responses || !count(total.tokens)) return null;
    let sum = 0;
    for (const lane of lanes) {
        const part = lane[key];
        if (part?.reported_responses !== lane.responses) return null;
        // Rust exports null, not a measured zero, for an unused lane.
        if (lane.responses === 0 && part.tokens === null) continue;
        sum = add(sum, part.tokens);
    }
    return sum === total.tokens ? sum : null;
}

function pricesMatch(r, lanes) {
    let sum = 0;
    for (const lane of lanes) {
        if (lane.priced_responses !== lane.requests) return false;
        if (!lane.requests && lane.estimated_usd === null) continue;
        if (!measure(lane.estimated_usd) || (!lane.requests && lane.estimated_usd !== 0)) return false;
        sum += lane.estimated_usd;
    }
    // Rust sums the same charges in different orders. Allow rounding noise
    // proportional to the additions, never more than half a microdollar.
    const tolerance = Number.EPSILON * (r.requests + lanes.length) * Math.max(sum,r.estimated_usd);
    return Math.abs(sum - r.estimated_usd) <= Math.min(tolerance,0.5e-6);
}

export function summarize(reports) {
    if (!Array.isArray(reports)) throw new Error('expected task reports');
    const seen = new Set();
    let accepted = 0, requests = 0, children = 0, unknownCosts = 0, findingReports = 0;
    let input = 0, output = 0, micros = 0, ms = 0;
    const findings = Object.fromEntries(fields.map(key => [key, 0]));
    for (const row of reports) {
        if (row?.version !== 1 || !['completed','failed'].includes(row.status)) {
            throw new Error('invalid v1 task report');
        }
        const {delivery, usage, attempt_id:id} = row;
        if (Object.hasOwn(row,'attempt_id')) {
            if (typeof id !== 'string' || !/^[0-9a-f]{32}$/.test(id)) throw new Error('invalid attempt ID');
            if (seen.has(id)) throw new Error('duplicate attempt ID');
            seen.add(id);
        }
        if (row.status === 'completed' && delivery?.status === 'verified' && delivery.verification === 'passed') {
            accepted++;
        }
        // usage already includes child, summary and repair traffic. Do not add lanes twice.
        const r = usage?.resources;
        const lanes = [r?.model,r?.summary,r?.cache_refresh,r?.delegate];
        const accounted = count(r?.requests) && lanes.reduce((n,l) => add(n,l?.requests),0) === r.requests;
        requests = add(requests, accounted ? r.requests : null);
        children = add(children, accounted ? r.delegate.requests : null);
        ms = add(ms, row.timing?.elapsed_ms, measure);
        const complete = accounted && usage.responses === r.requests
            && lanes.every(l => l.responses === l.requests)
            && r.delegate.pending === 0 && r.delegate.reserved_micros === 0
            && ['verified','failed','blocked','unverified'].includes(delivery?.status);
        input = add(input, complete ? tokens(usage,lanes,'input') : null);
        output = add(output, complete ? tokens(usage,lanes,'output') : null);
        if (complete && r.unpriced_requests === 0 && r.priced_responses === r.requests
            && delivery?.cost_source === 'local_estimate' && measure(r.estimated_usd)
            && delivery.estimated_usd === r.estimated_usd && pricesMatch(r,lanes)) {
            micros = add(micros, r.estimated_usd * 1e6, measure);
        } else {
            unknownCosts++;
            micros = null;
        }
        const review = row.agent?.review_findings;
        if (review != null) {
            findingReports++;
            for (const key of fields) findings[key] = add(findings[key], review[key]);
        }
    }
    if (!findingReports) for (const key of fields) findings[key] = null;
    const per = total => accepted && total !== null ? total / accepted : null;
    return {attempts:reports.length, unidentifiedAttempts:reports.length-seen.size,
        accepted, requests, children, unknownCosts, findingReports, findings,
        perAccepted:{input:per(input), output:per(output), micros:per(micros === null ? null : Math.round(micros)), ms:per(ms)}};
}

if (import.meta.main) {
    const paths = process.argv.slice(2);
    const seen = new Set();
    try {
        if (!paths.length) throw new Error();
        const reports = paths.map(path => {
            const stat = statSync(path, {bigint:true});
            const id = stat.dev + ':' + stat.ino;
            if (!stat.isFile() || seen.has(id)) throw new Error();
            seen.add(id);
            return JSON.parse(readFileSync(path, 'utf8'));
        });
        console.log(JSON.stringify(summarize(reports)));
    } catch {
        // Native filesystem and JSON errors can contain private paths or excerpts.
        console.error('Expected one or more distinct, readable v1 task reports.');
        process.exitCode = 1;
    }
}
