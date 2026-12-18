// Local fixtures only. A task report may be supplied for observed usage; never submit a task.
import {spawnSync} from "node:child_process";
import {readFileSync} from "node:fs";
import {readTaskUsage} from "./eval_lean_summary.mjs";

function run(command, args) {
  const child = spawnSync(command, args, {encoding:"utf8",
    env:{...process.env, LC_ALL:"C", I_BENCH_MESSAGES:process.env.I_BENCH_MESSAGES || "100000"}});
  if (child.status !== 0) throw child.error ?? new Error(child.stderr + child.stdout);
  return child.stdout + child.stderr;
}
const binary = process.env.I_BENCH_BINARY || "target/debug/i";
const times = Array.from({length:9}, () => {
  const start = performance.now();
  run(binary, ["--version"]);
  return performance.now() - start;
}).sort((a,b)=>a-b);
const mac = process.platform === "darwin";
const timer = ["/usr/bin/time",mac?"-l":"-v"];
function peakBytes(output) {
  const rss = mac ? output.match(/(\d+)\s+maximum resident set size/) :
    output.match(/Maximum resident set size \(kbytes\): (\d+)/);
  if (!rss) throw Error("missing peak RSS from /usr/bin/time");
  return Number(rss[1])*(mac?1:1024);
}
function measure(pkg, name, pattern, ignored=false) {
  // Time the isolated test executable, not Cargo, rustc or the linker.
  const result = run("cargo",["test","--locked","--config",
    'target."cfg(all())".runner = '+JSON.stringify(timer),"-p",pkg,"--lib",name,"--quiet","--",
    ...(ignored?["--ignored"]:[]),"--nocapture"]);
  const match = result.match(pattern);
  if (!match) throw Error("missing measurement for "+name+": "+result);
  return {...Object.fromEntries(Object.entries(match.groups).map(([k,v])=>[k, Number.isNaN(+v)?v:+v])),
    peak_rss_bytes:peakBytes(result)};
}
let usage = null;
if (process.argv[2]) {
  const report = JSON.parse(readFileSync(process.argv[2],"utf8"));
  usage = readTaskUsage(report,report.model);
  if (!usage) throw Error("Invalid task usage report");
}
console.log(JSON.stringify({
  version:1, platform:process.platform, arch:process.arch,
  version_median_ms:times[4], version_peak_rss_bytes:peakBytes(run(timer[0],[timer[1],binary,"--version"])),
  restore:measure("i-session","measure_session_restore",/messages=(?<messages>\d+) write=(?<write>\S+) first=(?<first>\S+) reuse=(?<reuse>\S+) retained_spans=(?<span_bytes>\d+) logical_read=(?<logical_read_bytes>\d+) logical_written=(?<logical_written_bytes>\d+) shared_reads_256_us=(?<shared_reads_256_us>\d+) user_positions=(?<user_positions>\d+) user_index_bytes=(?<user_index_bytes>\d+)/,true),
  journal:measure("i-session","legacy_snapshot_rotates",/written=(?<written_bytes>\d+) full_message_bytes=(?<full_bytes>\d+) elapsed_ms=(?<elapsed_ms>\d+)/),
  projection:measure("i-services","measure_long_prefix",/reuse=false median_us=(?<cold_us>\d+)\s+budget reuse=true median_us=(?<warm_us>\d+)/,true),
  folds:measure("i-agent","measure_sparse_tool_projection",/payload=(?<payload_bytes>\d+) visible=(?<visible_bytes>\d+) clone_replace_us=(?<clone_replace_us>\d+) projected_us=(?<projected_us>\d+)/,true),
  terminal:measure("i-terminal","clock_repaint_only",/full=(?<full_bytes>\d+) tick=(?<tick_bytes>\d+)/),
  usage,
},null,2));
