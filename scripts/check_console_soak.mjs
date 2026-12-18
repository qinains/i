import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {readFileSync} from "node:fs";
import {pathToFileURL} from "node:url";

function median(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

export function audit(rows, expectedHash) {
  const summary = rows.at(-1);
  assert.ok(Number.isFinite(summary?.soak_delta_mib), "missing clean exit summary");
  if (expectedHash !== undefined) {
    assert.equal(summary.binary_sha256, expectedHash, "soak binary differs from requested build");
  }
  const samples = rows.slice(0, -1);
  const pid = samples[0]?.pid;
  assert.ok(Number.isInteger(pid) && pid > 0);
  let seconds = 0;
  for (const row of samples) {
    assert.equal(row.pid, pid);
    assert.ok(Number.isFinite(row.seconds) && row.seconds > seconds && row.seconds - seconds <= 90, "invalid sample interval");
    seconds = row.seconds;
    assert.equal(row.idle_bytes, 0, "unexpected idle output");
    assert.ok(Number.isFinite(row.idle_cpu_pct) && row.idle_cpu_pct >= 0 && row.idle_cpu_pct < 0.5, "idle CPU budget");
    assert.ok(Number.isFinite(row.rss_mib) && row.rss_mib > 0);
  }
  assert.ok(seconds >= 28800, "incomplete eight-hour run");
  const rss = samples.map(r => r.rss_mib);
  const window = Math.floor(samples.length / 8);
  const delta = median(rss.slice(-window)) - median(rss.slice(0, window));
  assert.equal(summary.soak_delta_mib, delta);
  assert.equal(summary.soak_peak_mib, Math.max(...rss));
  // Anchor at shutdown so longer runs don't merge all later hours into hour eight.
  const hourly = Array.from({length: 8}, (_, i) =>
    median(samples.filter(r => Math.floor((seconds - r.seconds) / 3600) === 7 - i).map(r => r.rss_mib)));
  // Page allocation can plateau briefly even during sustained growth.
  const late = hourly.slice(-5);
  const rises = late.slice(1).filter((v, i) => v > late[i]).length;
  const sustained = rises >= 3 && late.every((v, i) => !i || v >= late[i - 1]);
  assert.ok(delta <= 1 && late.at(-1) - late[0] <= 1 && !sustained,
    "inspect RSS trend: " + hourly.join(", "));
  return {pid, binary_sha256: summary.binary_sha256, seconds, samples: samples.length, hourly_mib: hourly, delta_mib: delta,
    peak_mib: summary.soak_peak_mib, max_cpu_pct: Math.max(...samples.map(r => r.idle_cpu_pct))};
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  const expected = process.argv[3] && createHash("sha256").update(readFileSync(process.argv[3])).digest("hex");
  const rows = readFileSync(process.argv[2], "utf8").trim().split("\n").map(line => JSON.parse(line));
  console.log(JSON.stringify(audit(rows, expected)));
}
