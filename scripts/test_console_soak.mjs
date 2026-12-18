import assert from "node:assert/strict";
import test from "node:test";
import {audit} from "./check_console_soak.mjs";

test("soak checks continuity, clean shutdown, idle limits and late growth", () => {
  const samples = Array.from({length: 480}, (_, i) => ({
    pid: 7, seconds: (i+1)*60, rss_mib: 8, idle_bytes: 0, idle_cpu_pct: 0.02
  }));
  const end = {soak_peak_mib: 8, soak_delta_mib: 0};
  assert.equal(audit([...samples, end]).seconds, 28800);
  const digest = "a".repeat(64);
  const rows = [...samples, {...end, binary_sha256: digest}];
  assert.equal(audit(rows, digest).binary_sha256, digest);
  assert.throws(() => audit(rows, "b".repeat(64)), /differs/);
  assert.throws(() => audit([...samples, end], digest), /differs/);
  assert.throws(() => audit(samples));
  assert.throws(() => audit([...samples.slice(0,-1), end]));
  assert.throws(() => audit([...samples.slice(1), end]));
  for (const change of [{pid: 8}, {idle_bytes: 1}, {idle_cpu_pct: 0.5}, {rss_mib: NaN},
                        {seconds: "60"}, {idle_cpu_pct: null}, {idle_cpu_pct: "0"}]) {
    assert.throws(() => audit([{...samples[0], ...change}, ...samples.slice(1), end]));
  }
  const growing = samples.map((r,i) => ({...r, rss_mib: 8 + Math.floor(i/60)/8}));
  assert.throws(() => audit([...growing, {soak_peak_mib: 8.875, soak_delta_mib: 0.875}]), /RSS trend/);
  function trend(hours) {
    const rows = hours.flatMap((rss_mib, h) => samples.slice(0, 60).map(r =>
      ({...r, seconds: h * 3600 + r.seconds, rss_mib})));
    return audit([...rows, {soak_peak_mib: Math.max(...hours), soak_delta_mib: hours.at(-1) - hours[0]}]);
  }
  assert.throws(() => trend([12, 8, 8, 8, 8.25, 8.25, 8.5, 8.75]), /RSS trend/);
  assert.throws(() => trend([12, 8, 8, 8, 9, 8.75, 9.25, 10]), /RSS trend/);
  assert.throws(() => trend([12, 8, 8, 8, 8, 8, 8.25, 8.5, 8.75, 9]), /RSS trend/);
  assert.deepEqual(trend([12, 8, 8, 8, 8.25, 8.25, 8.25, 8.25]).hourly_mib,
                   [12, 8, 8, 8, 8.25, 8.25, 8.25, 8.25]);
});
