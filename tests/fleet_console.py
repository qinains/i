#!/usr/bin/env python3
"""python3 tests/fleet_console.py target/debug/i (Unix, /usr/bin/screen)."""
import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time


COMMAND = [shutil.which("node"), str(Path(__file__).resolve().parents[1] / "scripts/fleet_console.mjs")]


class Terminal:
    def __init__(self, cwd, env, action):
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(cwd)
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
            os.execve(COMMAND[0], COMMAND + [action, "demo"], env)
        self.data = b""

    def wait(self, check, timeout=15):
        until = time.monotonic() + timeout
        while not check():
            assert time.monotonic() < until, self.data[-1500:]
            if select.select([self.fd], [], [], .05)[0]:
                try:
                    chunk = os.read(self.fd, 65536)
                except OSError:
                    chunk = b""
                if not chunk:
                    time.sleep(.01)
                self.data += chunk

    def send(self, data):
        os.write(self.fd, data)

    def finished(self, success=True):
        def ended():
            if hasattr(self, "code"):
                return True
            pid, code = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.code = code
            return hasattr(self, "code")
        self.wait(ended)
        os.close(self.fd)
        assert (self.code == 0) == success, (self.code, self.data[-1500:])


class Vendor(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        assert self.path == "/v1/chat/completions"
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(request)
        n = len(self.server.requests)
        if n in (1, 3):
            name = "result.txt" if n == 1 else "denied.txt"
            message = dict(role="assistant", content=None, tool_calls=[dict(
                id=f"change-{n}", type="function", function=dict(name="write", arguments=json.dumps(
                    dict(path=name, content="confirmed locally"))))])
        else:
            message = dict(role="assistant", content=f"received-confirmation-{n}")
        reason = "tool_calls" if "tool_calls" in message else "stop"
        body = json.dumps(dict(choices=[dict(message=message, finish_reason=reason)])).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def test(root, server, binary):
    home = root / "home"
    work = root / "work"
    home.mkdir()
    work.mkdir()
    (root / "alias").symlink_to(work)
    (root / "i").symlink_to(binary)
    (home / ".screenrc").write_text("setenv API_MODEL ignored-by-isolation\n")
    env = dict(PATH=f"{root}:/usr/bin:/bin", HOME=str(home), TERM="xterm-256color",
               LC_ALL="en_US.UTF-8", I_LANG="en", I_FIXED_COMPOSER="0",
               I_NO_DESKTOP_NOTIFICATIONS="1", I_OFFLINE_RATES="1",
               API_MODEL="fixture", API_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1")
    for kind in ("CONFIG", "DATA", "CACHE", "RUNTIME"):
        env[f"I_{kind}_DIR"] = str(root / kind.lower())
    if "NODE_V8_COVERAGE" in os.environ:
        env["NODE_V8_COVERAGE"] = os.environ["NODE_V8_COVERAGE"]

    def run(*args, cwd=work, variables=env, ok=True):
        p = subprocess.run(COMMAND + list(args), cwd=cwd, env=variables, capture_output=True,
                           stdin=subprocess.DEVNULL, text=True)
        assert (p.returncode == 0) == ok, (args, p.stdout, p.stderr)
        return p.stdout.split()

    def status(expected):
        result = run("status", "demo")
        assert result[:2] == ["demo", expected], result
        return result[2]

    for args in [("status",), ("status", "--ask"), ("status", "../x"), ("status", "s"*65),
                 ("status", "demo", "task"), ("start", "demo"), ("send", "demo")]:
        run(*args, ok=False)
    for bad in [{"HOME": ""}, {"HOME": "."}, {"I_CONSOLE_SHARED_TASK": "guest"}, {"I_APPROVAL_TOKEN": "fixture"}]:
        run("status", "demo", variables=env | bad, ok=False)
    private = home / ".i-screen"
    private.mkdir()
    private.chmod(0o755)
    run("status", "demo", ok=False)
    private.chmod(0o700)
    key = status("stopped")
    assert run("status", "demo", cwd=root / "alias")[2] == key
    assert run("status", "demo", cwd=root)[2] != key
    assert run("status", "other")[2] != key
    if sys.platform == "darwin":
        # Apple's screen uses named FIFOs. A stale socket must not cause a replacement or a wipe.
        stale = private / f"2000000000.{key}"
        os.mkfifo(stale, 0o600)
        run("status", "demo", ok=False)
        Terminal(work, env, "start").finished(False)
        assert stale.is_fifo()
        stale.unlink()
    Terminal(work, env, "attach").finished(False)
    Terminal(work, env, "takeover").finished(False)
    Terminal(work, env | {"PATH": str(home)}, "start").finished(False)
    Terminal(work, env | {"PATH": ""}, "start").finished(False)
    for term_type in ["", "dumb"]:
        Terminal(work, env | {"TERM": term_type}, "start").finished(False)
    assert status("stopped") == key
    result = work / "result.txt"
    server.requests = []
    pending = lambda: bool(select.select([server], [], [], 0)[0])
    term = Terminal(work, env, "start")
    try:
        term.wait(lambda: b">" in term.data)
        socket = status("attached")
        assert socket.endswith("." + key)
        for action in ["start", "attach"]:
            Terminal(work, env, action).finished(False)
        assert not pending()
        term.send(b"write a confirmation\r")
        term.wait(pending)
        term.send(b"\x01d")
        term.finished()
        assert status("detached") == socket
        server.handle_request()
        assert server.requests[0]["model"] == "fixture"
        term = Terminal(work, env, "attach")
        term.wait(lambda: b"[y/N]" in term.data)
        previous = term
        term = Terminal(work, env, "takeover")
        previous.finished()
        term.wait(lambda: b"[y/N]" in term.data)
        assert status("attached") == socket
        assert not pending() and not result.exists()
        term.send(b"/approve\r")
        term.wait(pending)
        server.handle_request()
        term.wait(lambda: b"received-confirmation-2" in term.data and b"[Turn finished]" in term.data)
        assert result.read_text() == "confirmed locally"
        assert [m["tool_call_id"] for m in server.requests[1]["messages"] if m["role"] == "tool"] == ["change-1"]
        assert len(server.requests) == 2 and not pending()
        term.data = b""
        term.send(b"try another file\r")
        term.wait(pending)
        server.handle_request()
        term.wait(lambda: b"[y/N]" in term.data)
        term.send(b"/deny\r")
        term.wait(pending)
        server.handle_request()
        term.wait(lambda: b"received-confirmation-4" in term.data and b"[Turn finished]" in term.data)
        assert not (work / "denied.txt").exists()
        term.send(b"/exit\r")
        term.finished()
        assert status("stopped") == key
        assert len(server.requests) == 4 and not pending()
    finally:
        if run("status", "demo")[1] != "stopped":
            if hasattr(term, "code"):
                term = Terminal(work, env, "attach")
                term.wait(lambda: b">" in term.data or b"[y/N]" in term.data)
            term.send(b"\x15/exit\r")
            term.finished()


if __name__ == "__main__":
    with http.server.HTTPServer(("127.0.0.1", 0), Vendor) as server, tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        test(Path(tmp).resolve(), server, Path(sys.argv[1]).resolve(strict=True))
    print("PASS: screen detach, attach, explicit takeover, local approval, no duplicate POST")
