import assert from 'node:assert/strict';

export const rates={input:2,cached:1,output:4,cache_write:3};
export const samples=[
    {prompt_cache_hit_tokens:10,prompt_cache_miss_tokens:100},
    {prompt_tokens_details:{cached_tokens:0}},
    {prompt_tokens_details:{cached_tokens:10,cache_write_tokens:20,image_tokens:30}},
    {prompt_tokens_details:{cached_tokens:90,cache_write_tokens:11}},
    {}
].map(fields=>({prompt_tokens:100,completion_tokens:5,...fields}));

export function verifyMeter(rows) {
    assert.equal(rows.length,samples.length);
    for (const i of [0,3,4]) {
        assert.equal(rows[i].model.cache_basis_points,null);
        assert.equal(rows[i].model.cache_zero_reads,0);
        assert.equal(rows[i].priced_responses,0);
        assert.equal(rows[i].estimated_usd,null);
    }
    assert.equal(rows[1].model.cache_basis_points,0);
    assert.equal(rows[1].model.cache_zero_reads,1);
    assert.equal(rows[1].priced_responses,1);
    assert.equal(rows[2].model.cache_basis_points,1000);
    assert.equal(rows[2].reported_image_input.tokens,30);
    // Image tokens are a subset of input, not a second charge.
    assert.deepEqual(rows[2].estimated_usd_breakdown,{
        uncached_input:140/1e6,cached_input:10/1e6,cache_write:60/1e6,output:20/1e6
    });
    assert.ok(Math.abs(rows[2].estimated_usd-230/1e6)<1e-12);
}
