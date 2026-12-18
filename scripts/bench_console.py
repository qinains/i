"""Offline Unix PTY benchmark for the release CLI. Uses disposable sessions only."""
import argparse
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import select
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import time

if sys.platform == "darwin":
    import ctypes as ct

    # sys/resource.h, rusage_info_v0. ps rounds CPU time to centiseconds,
    # too coarse to measure a 0.5% threshold over a short idle interval.
    class RUsageV0(ct.Structure):
        _fields_ = [("uuid", ct.c_uint8 * 16)] + [
            (field, ct.c_uint64) for field in (
                "user", "system", "idle_wakeups", "interrupt_wakeups",
                "pageins", "wired", "resident", "footprint", "start", "exit"
            )
        ]

    system = ct.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    timebase = (ct.c_uint32 * 2)()
    if system.mach_timebase_info(timebase) or not timebase[1]:
        raise RuntimeError("cannot read Mach clock timebase")
    seconds_per_tick = timebase[0] / timebase[1] / 1e9
    system.proc_pid_rusage.argtypes = [ct.c_int, ct.c_int, ct.POINTER(RUsageV0)]

    class RUsageV2(RUsageV0):
        _fields_ = [("children", ct.c_uint64 * 6), ("read_bytes", ct.c_uint64),
                    ("write_bytes", ct.c_uint64)]


def disk_counter(pid):
    """OS-attributed writes of this process only, not device NAND writes."""
    if sys.platform == "darwin":
        usage = RUsageV2()
        if not system.proc_pid_rusage(pid, 2, ct.byref(usage)):
            return usage.write_bytes
    elif sys.platform.startswith("linux"):
        try:
            for line in Path(f"/proc/{pid}/io").read_text().splitlines():
                if line.startswith("write_bytes:"):
                    return int(line.split()[1])
        except OSError:
            pass
    return None


def fixture(root, turns, steps, payload):
    rows = []
    for turn in range(turns):
        rows.append(dict(role="user", content=f"request-{turn}"))
        for step in range(steps):
            key = f"call-{turn}-{step}"
            call = dict(id=key, type="function", function=dict(name="read", arguments="{}"))
            rows.append(dict(role="assistant", tool_calls=[call]))
            rows.append(dict(role="tool", tool_call_id=key, content="x" * payload))
        rows.append(dict(role="assistant", content=f"reply-{turn}"))
    return json.dumps(dict(version=1, workspace=str(root), messages=rows), sort_keys=True)


def linux_sample(stat, ticks, page_size):
    # The parenthesized comm field itself may contain spaces and ')' characters.
    fields = stat.rsplit(b") ", 1)[1].split()  # starts at field 3 (state)
    seconds = (int(fields[11]) + int(fields[12])) / ticks
    return int(fields[21]) * page_size / (1024 * 1024), seconds


def sample(pid):
    if sys.platform == "darwin":
        usage = RUsageV0()
        if system.proc_pid_rusage(pid, 0, ct.byref(usage)):
            raise OSError(ct.get_errno(), "proc_pid_rusage failed")
        return usage.resident / (1024 * 1024), (usage.user + usage.system) * seconds_per_tick
    if sys.platform.startswith("linux"):
        # procps TIME rounds away subsecond CPU use during short idle probes.
        return linux_sample(Path(f"/proc/{pid}/stat").read_bytes(),
                            os.sysconf("SC_CLK_TCK"), os.sysconf("SC_PAGE_SIZE"))
    rss, cpu = subprocess.check_output(
        ["ps", "-o", "rss=", "-o", "time=", "-p", str(pid)], text=True
    ).split()
    seconds = 0
    for field in cpu.split(":"):
        seconds = seconds * 60 + float(field)
    return int(rss) / 1024, seconds


def idle_probe(proc, master, duration):
    _, cpu = sample(proc.pid)
    start = time.monotonic()
    sent = 0
    while (remaining := duration - (time.monotonic() - start)) > 0:
        if select.select([master], [], [], min(1, remaining))[0]:
            sent += len(os.read(master, 65536))
        if proc.poll() is not None:
            raise RuntimeError("console exited during idle probe")
    rss, end_cpu = sample(proc.pid)
    elapsed = time.monotonic() - start
    return rss, sent, 100 * (end_cpu - cpu) / elapsed


def run(binary, root, session, idle, turns=0, soak=0, interval=60, probes=0):
    master, slave = os.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 112, 0, 0))
    env = dict(PATH=os.defpath, HOME=str(root), TERM="xterm-256color",
               I_FIXED_COMPOSER="1", I_NO_DESKTOP_NOTIFICATIONS="1")
    for key in ("DATA", "CONFIG", "RUNTIME", "CACHE"):
        env[f"I_{key}_DIR"] = str(root / key.lower())
    start = time.monotonic()
    proc = subprocess.Popen([binary, "--runtime", "console", "--no-logo",
                             f"--dir={root}", f"--session-name={session}"],
                            stdin=slave, stdout=slave, stderr=slave, cwd=root,
                            env=env, start_new_session=True)

    def wait(marker):
        output = bytearray()
        deadline = time.monotonic() + 15
        while marker not in output:
            if proc.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError(f"missing {marker!r}: {output[-400:]!r}")
            if select.select([master], [], [], .05)[0]:
                output.extend(os.read(master, 65536))
        return time.monotonic()

    try:
        ready = wait(f"reply-{turns-1}".encode() if turns else b"> ")
        os.write(master, b"probe123")
        typed = wait(b"probe123")
        rss, _ = sample(proc.pid)
        metrics = dict(start_ms=1000 * (ready - start), input_ms=1000 * (typed - ready), rss_mib=rss)
        if probes:
            latencies = []
            for i in range(probes):
                marker = f"typing-{i:06d}".encode()
                begin = time.monotonic()
                os.write(master, b"\x15" + marker)
                latencies.append(1000 * (wait(marker) - begin))
            metrics["steady_samples"] = latencies
            os.write(master, b"\x15probe123")
            wait(b"probe123")
        if turns:
            def recall(key, marker):
                begin = time.monotonic()
                os.write(master, key)
                return 1000 * (wait(marker) - begin)

            # Exercise the full editor ring, including the transition back to the draft.
            depth = min(turns, probes or 1, 50)
            markers = [f"request-{turns-i-1}".encode() for i in range(depth)]
            history = [recall(b"\x1b[A", marker) for marker in markers]
            metrics["history_ms"] = history[0]
            history.extend(recall(b"\x1b[B", marker) for marker in reversed(markers[:-1]))
            history.append(recall(b"\x1b[B", b"probe123"))
            if probes:
                metrics["recall_samples"] = history
        if idle:
            before = disk_counter(proc.pid)
            _, metrics["idle_bytes"], metrics["idle_cpu_pct"] = idle_probe(proc, master, idle)
            after = disk_counter(proc.pid)
            if before is not None and after is not None:
                metrics["idle_disk_write_bytes"] = after - before
        if soak:
            samples = []
            begin = time.monotonic()
            deadline = begin + soak
            while time.monotonic() < deadline:
                # Exercise the same history/draft transition in one long-lived process.
                os.write(master, b"\x1b[A")
                wait(f"request-{turns-1}".encode())
                os.write(master, b"\x1b[B")
                wait(b"probe123")
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    if not samples:
                        raise RuntimeError("no idle interval remained after history recall")
                    break
                rss, sent, cpu_pct = idle_probe(proc, master, min(interval, remaining))
                samples.append(rss)
                print(json.dumps(dict(pid=proc.pid, seconds=round(time.monotonic()-begin, 2),
                                      disk_write_bytes=disk_counter(proc.pid),
                                      rss_mib=rss, idle_bytes=sent,
                                      idle_cpu_pct=round(cpu_pct, 4))), flush=True)
            metrics["soak_peak_mib"] = max(samples)
            window = max(1, len(samples)//8)
            metrics["soak_delta_mib"] = statistics.median(samples[-window:]) - statistics.median(samples[:window])
        os.write(master, b"\x15/exit\r")
        deadline = time.monotonic() + 5
        while proc.poll() is None and time.monotonic() < deadline:
            if select.select([master], [], [], .01)[0]:
                os.read(master, 65536)
        if proc.wait(timeout=.5):
            raise RuntimeError("unexpected console exit")
        return metrics
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        os.close(master)
        os.close(slave)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--idle", type=float, default=3)
    parser.add_argument("--soak", type=int, default=0, help="sample a live 50k-call PTY for N seconds")
    parser.add_argument("--interval", type=int, default=60, help="seconds between soak probes")
    parser.add_argument("--probes", type=int, default=0, help="measure additional draft changes after startup")
    parser.add_argument("--check", action="store_true", help="enforce release smoke budgets")
    parser.add_argument("--strict", action="store_true", help="check local latency and idle goals, including stress cases")
    parser.add_argument("--stress", action="store_true", help="also restore 50k calls across 500 turns and one turn")
    args = parser.parse_args()
    if args.check and args.soak:
        parser.error("--check requires the latency fixtures, not --soak")
    if args.strict:
        if args.soak or args.runs < 20 or args.idle < 3 or args.probes < 20:
            parser.error("--strict requires >=20 runs, >=20 probes, >=3 seconds idle and no --soak")
        args.stress = True
    if args.soak < 0 or args.probes < 0 or args.interval < 1:
        parser.error("soak and probes must be nonnegative and interval must be positive")
    if args.runs < 1 or not math.isfinite(args.idle) or args.idle < 0:
        parser.error("runs must be positive and idle must be finite and nonnegative")
    binary = args.binary.resolve(strict=True)
    with binary.open("rb") as stream:
        digest = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    result = {"binary_bytes": binary.stat().st_size, "binary_sha256": digest.hexdigest()}
    with tempfile.TemporaryDirectory(prefix="i-perf-") as tmp:
        root = Path(tmp).resolve()
        run(binary, root, "warmup", 0)
        store, = (root / "data/workspaces").iterdir()
        sessions = store / "sessions"
        sessions.mkdir(exist_ok=True)
        if args.soak:
            (sessions / "soak.json").write_text(fixture(root, 500, 100, 128))
            result.update(run(binary, root, "soak", 0, 500, args.soak, args.interval))
            print(json.dumps(result), flush=True)
            return
        cases = {"empty": (0, 0, 0), "long": (120, 40, 2048)}
        if args.stress:
            cases.update(many=(500, 100, 128), dense=(1, 50000, 128))
        for name, (turns, steps, payload) in cases.items():
            if turns:
                (sessions / f"{name}.json").write_text(fixture(root, turns, steps, payload))
            runs = [run(binary, root, name, args.idle if i == 0 else 0, turns,
                        probes=args.probes) for i in range(args.runs)]
            steady = sorted(ms for r in runs for ms in r.pop("steady_samples", ()))
            recall = sorted(ms for r in runs for ms in r.pop("recall_samples", ()))
            result[name] = {key: round(statistics.median(r[key] for r in runs if key in r), 3)
                            for key in runs[0]}
            if steady:
                # Median of per-process percentiles hides bursts in slower runs.
                result[name]["steady_input_p95_ms"] = round(steady[math.ceil(.95 * len(steady))-1], 3)
                result[name]["steady_samples"] = len(steady)
            if recall:
                result[name]["recall_p95_ms"] = round(recall[math.ceil(.95 * len(recall))-1], 3)
                result[name]["recall_samples"] = len(recall)
            for key in ("input_ms", "history_ms"):
                if key in runs[0]:
                    result[name][key + "_p95"] = round(sorted(r[key] for r in runs)[math.ceil(.95 * len(runs))-1], 3)
    print(json.dumps(result, indent=2))
    if args.strict:
        for case, startup in dict(empty=30, long=50, many=300, dense=300).items():
            limits = dict(start_ms=startup, input_ms_p95=16, steady_input_p95_ms=16,
                          idle_cpu_pct=0.5, idle_bytes=1)
            if case != "empty":
                limits["history_ms_p95"] = 10
                limits["recall_p95_ms"] = 10
            for name, limit in limits.items():
                if not 0 <= result[case][name] < limit:
                    raise SystemExit(f"{case}.{name} must be below {limit}")
    if args.check:
        limits = {"empty": {"start_ms": 500}, "long": {"start_ms": 3000,
                  "history_ms": 1000, "rss_mib": 256}}
        if args.stress:
            for name in ("many", "dense"):
                limits[name] = {"start_ms": 5000, "history_ms": 100, "rss_mib": 256}
        for case, metrics in limits.items():
            # Shared runners get headroom for scheduling, not repeated redraws.
            if args.idle:
                metrics.update(idle_bytes=0, idle_cpu_pct=5)
            if args.probes:
                metrics["steady_input_p95_ms"] = 50
                if case != "empty":
                    metrics["recall_p95_ms"] = 50
            for name, limit in metrics.items():
                if result[case][name] > limit:
                    raise SystemExit(f"{case}.{name} exceeds {limit}")


if __name__ == "__main__":
    main()
