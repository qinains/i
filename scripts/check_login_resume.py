"""macOS login recovery using a disposable HOME, PTY and loopback model."""
import fcntl
import http.server
import json
import os
from pathlib import Path
import select
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time


def check(binary, root, scenario):
    goal = scenario == "goal"
    shell = scenario in ("finished", "uncertain")
    requests = []
    release = threading.Event()
    expected_requests = 1 if scenario == "uncertain" else 2 + shell + 2 * goal

    def tool(call_id, name, args):
        return {"role": "assistant", "tool_calls": [{"id": call_id, "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)}}]}

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append(request["messages"])
            if shell and len(requests) == 1:
                cmd = "echo once >> evidence"
                if scenario == "uncertain":
                    cmd += "; sleep 20"
                message = tool("once", "shell", {"command": cmd})
                reason = "tool_calls"
            elif len(requests) == 1 + shell:
                release.wait(20)
                return
            elif goal and len(requests) == 2:
                # Completion needs fresh work after login, not a text control marker.
                reason = "tool_calls"
                message = tool("inspect", "read", {"files": [{"path": "checkpoint.txt"}]})
            elif goal and len(requests) == 3:
                reason = "tool_calls"
                message = tool("save", "update_goal", {
                    "status": "complete", "evidence": "Read checkpoint.txt after login",
                    "tasks": [{"id": 0, "task": "Inspect checkpoint", "status": "done",
                               "note": "Verified fixture", "depends_on": []}],
                    "review": ["Verified the recovered goal against the checkpoint"],
                })
            else:
                reason = "stop"
                message = {"role": "assistant", "content": "FIXTURE_DONE"}
            body = json.dumps({"choices": [{"finish_reason": reason, "message": message}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    agent = root / "Library/LaunchAgents/com.lninl.i.resume.plist"
    env = dict(HOME=str(root), TERM="xterm-256color", PATH=str(binary.parent)+":"+os.defpath, I_FIXED_COMPOSER="1",
               I_NO_DESKTOP_NOTIFICATIONS="1", API_KEY="fixture", API_MODEL="offline-test",
               API_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1", NO_PROXY="127.0.0.1")
    installer = Path(__file__).with_name("login_resume_macos.py")
    subprocess.run([sys.executable, installer, "enable", binary], env=env, check=True)
    subprocess.run(["/usr/bin/plutil", "-lint", agent], check=True)
    tickets = root / ".i/data/login-recovery"
    work = root / "project with 'spaces'"
    work.mkdir()
    if goal:
        (work / "checkpoint.txt").write_text("login-fixture-readback")

    def run(args, scenario):
        master, slave = os.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 28, 120, 0, 0))
        process = subprocess.Popen([binary, *args], env=env, cwd=work, stdin=slave,
                                   stdout=slave, stderr=slave, start_new_session=True)
        output = bytearray()

        def wait(condition):
            end = time.monotonic() + 12
            while not condition():
                if select.select([master], [], [], .03)[0]:
                    output.extend(os.read(master, 65536))
                if time.monotonic() > end or (process.poll() is not None and not condition()):
                    raise AssertionError((args, output[-1200:], len(requests)))

        try:
            return scenario(process, output, wait, master)
        finally:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)
            os.close(slave)
            os.close(master)

    def interrupt(proc, out, wait, fd):
        wait(lambda: b"> " in out)
        os.write(fd, (b"/goal " if goal else b"") + b"private fixture input\r")
        if scenario == "uncertain":
            wait(lambda: (work / "evidence").exists())
        else:
            wait(lambda: len(requests) == 1 + shell)
        ticket, = tickets.glob("turn-*")
        assert b"private fixture" not in ticket.read_bytes()
        proc.kill()
        proc.wait(timeout=5)
        time.sleep(.6)
        return ticket

    def restore(proc, out, wait, fd):
        if scenario == "uncertain":
            wait(lambda: b"review /recover" in out)
            assert len(requests) == 1
        else:
            wait(lambda: b"FIXTURE_DONE" in out and b"state=done" in out)
            assert b"approvals required" in out and b"--allow-all" not in out
            assert len(requests) == expected_requests
            resumed = requests[1 + shell][-1]
            assert resumed["role"] == "user"
            if goal:
                assert "private fixture input" in resumed["content"]
                for messages, call_id, expected in ((requests[2], "inspect", "login-fixture-readback"),
                                                     (requests[3], "save", "Goal update staged")):
                    receipt = messages[-1]
                    assert receipt["role"] == "tool" and receipt["tool_call_id"] == call_id
                    assert expected in receipt["content"]
                assert b"Goal complete" in out
            else:
                assert "Continue the interrupted task" in resumed["content"]
        os.write(fd, b"/exit\r")
        wait(lambda: proc.poll() is not None)
        assert proc.returncode == 0
        assert not list(tickets.glob("turn-*"))

    try:
        ticket = run(["start", "--session-name", "fixture", "--allow-all"], interrupt)
        args = ["--runtime", "console", "--login-ticket=" + ticket.name]
        run(args, restore)
        assert run(args, lambda proc, *_: proc.wait(timeout=5)) != 0
        assert len(requests) == expected_requests
        if shell:
            assert (work / "evidence").read_text() == "once\n"
        subprocess.run([sys.executable, installer, "disable", binary], env=env, check=True)
        assert not agent.exists()
    finally:
        release.set()
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    for case in ("plain", "goal", "finished", "uncertain"):
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(sys.argv[1]).resolve(), Path(tmp).resolve(), case)
    print("PASS: login recovery after SIGKILL, plain and goal, ask policy, one-shot tickets")
