"""Optional offline stress check. Five separate sessions, not a 500k-call snapshot."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
import pty
import select
import time
from pathlib import Path
import subprocess
import sys
import tempfile
import threading

from bench_console import fixture, run


def check_oversize(binary, root):
    store, = (root / "data/workspaces").iterdir()
    path = store / "sessions/oversize.json"
    # Five independent 100k blocks with unique call IDs, without a 1M-row DOM.
    with path.open("w") as file:
        file.write('{"version":1,"workspace":' + json.dumps(str(root)) + ',"messages":[')
        for i in range(5):
            if i:
                file.write(',')
            block = fixture(root, 1000, 100, 128).split('[', 1)[1].rsplit(']', 1)[0]
            file.write(block.replace('call-', f'call-{i}-'))
        file.write(']}')
    def digest():
        h = hashlib.sha256()
        with path.open("rb") as file:
            for chunk in iter(lambda: file.read(1048576), b""):
                h.update(chunk)
        return h.digest()
    before = digest()
    env = dict(PATH=os.defpath, HOME=str(root), TERM="xterm-256color")
    for key in ("DATA", "CONFIG", "RUNTIME", "CACHE"):
        env[f"I_{key}_DIR"] = str(root / key.lower())
    master, slave = pty.openpty()
    output = bytearray()
    env.update(I_FIXED_COMPOSER="1", I_NO_DESKTOP_NOTIFICATIONS="1")
    try:
        proc = subprocess.Popen([binary, "--runtime", "console", "--no-logo", f"--dir={root}",
                                 "--session-name=oversize"], env=env, cwd=root,
                                stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        try:
            deadline = time.monotonic() + 10
            while proc.poll() is None and time.monotonic() < deadline:
                if select.select([master], [], [], .1)[0]:
                    output.extend(os.read(master, 65536))
                    if b"exceeds its size limit" in output and b"> " in output:
                        break
            os.write(master, b"\x03")
            deadline = time.monotonic() + 5
            while proc.poll() is None and time.monotonic() < deadline:
                if select.select([master], [], [], .05)[0]:
                    output.extend(os.read(master, 65536))
            if proc.poll() not in (0, 130):
                raise RuntimeError(f"unexpected console exit: {output[-800:]!r}")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    finally:
        os.close(master)
        os.close(slave)
    if b"exceeds its size limit" not in output or digest() != before:
        raise RuntimeError(f"oversized session not safely rejected: {output[-800:]!r}")
    print("500000 calls in one session: explicit size rejection, unchanged SHA-256")


def main(binary):
    gate = threading.Barrier(5, timeout=60)
    with tempfile.TemporaryDirectory(prefix="i-fleet-") as temp:
        roots = []
        for n in range(5):
            root = Path(temp).resolve() / str(n)
            root.mkdir()
            run(binary, root, "warmup", 0)
            store, = (root / "data/workspaces").iterdir()
            sessions = store / "sessions"
            sessions.mkdir(exist_ok=True)
            (sessions / "large.json").write_text(fixture(root, 1000, 100, 128))
            roots.append(root)

        def measure(root):
            gate.wait()
            result = run(binary, root, "large", 15, 1000, probes=100)
            result["typing_p95_ms"] = sorted(result.pop("steady_samples"))[94]
            result["recall_p95_ms"] = sorted(result.pop("recall_samples"))[94]
            return result

        single = run(binary, roots[0], "large", 3, 1000)
        with ThreadPoolExecutor(max_workers=5) as pool:
            results = list(pool.map(measure, roots))
        print(json.dumps(dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                              calls_per_session=100000, single=single, concurrent=results)))
        if any(r["idle_bytes"] or r["idle_cpu_pct"] >= .5 for r in [single, *results]):
            raise SystemExit("idle budget exceeded")
        check_oversize(binary, roots[0])


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
