// Trusted host adapter for one --fleet pool frame. No retries, tools or provider
// credentials here. Only the projected input crosses the analyst boundary.
// Optional share(scope) returns a nonempty host-approved cohort, never an LLM hint.
import assert from 'node:assert/strict';

export async function dispatchWave(frame, request, share = () => undefined) {
    const {graph, context, origin, jobs, evidence} = frame;
    assert(typeof context === 'string' && Array.isArray(jobs) && jobs.length >= 1 && jobs.length <= 16);
    const groups = new Map(), ids = new Set();
    for (const [index, job] of jobs.entries()) {
        const {ticket, instruction, input, previous_answer} = job;
        const {id, epoch} = ticket;
        // Never round a SQLite i64 to another task's ID in JavaScript.
        assert(Number.isSafeInteger(id) && Number.isSafeInteger(epoch) && !ids.has(id));
        ids.add(id);
        const dependencies = job.dependencies.map(key => {
            assert(Number.isSafeInteger(key) && Object.hasOwn(evidence, key)
                && typeof evidence[key] === 'string', 'missing authorized evidence');
            return [key, evidence[key]];
        });
        // A retry or a prior review is private even for a normally shared cohort.
        const cohort = epoch === 1 && previous_answer === null
            ? share({graph, origin, context, id, instruction, input, dependencies}) : undefined;
        const key = typeof cohort === 'string' && cohort.length
            ? JSON.stringify([cohort, job.dependencies]) : index;
        if (!groups.has(key)) groups.set(key, {dependencies, indices: [], items: []});
        const group = groups.get(key);
        group.indices.push(index);
        group.items.push({item: group.indices.length, instruction, input, previous_answer});
    }

    // Validate all inputs before the first send. A dropped response cannot
    // erase an independent sibling's known answer or trigger a replacement.
    const answers = new Map();
    const results = await Promise.allSettled([...groups.values()].map(async ({dependencies, indices, items}) => {
        const rows = await request({context, dependencies, items});
        assert(Array.isArray(rows) && rows.length === indices.length, 'incomplete analyst response');
        for (const [i, row] of rows.entries()) {
            assert(row.item === i + 1 && typeof row.answer === 'string' && row.answer.trim()
                && Buffer.byteLength(row.answer) <= 8192, 'invalid analyst response');
        }
        indices.forEach((index, i) => answers.set(index, rows[i].answer));
    }));
    const receipts = [], unconfirmed = [];
    for (const [i, {ticket}] of jobs.entries()) {
        if (answers.has(i)) receipts.push({ticket, answer: answers.get(i)});
        else unconfirmed.push(ticket);
    }
    const errors = results.filter(r => r.status === 'rejected').map(r => r.reason);
    return {receipts, unconfirmed, errors};
}
