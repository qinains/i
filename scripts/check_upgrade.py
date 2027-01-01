#!/usr/bin/env python3
"""Rehearse upgrade and rollback with two trusted local bundled executables."""
import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def restore_binary(backup, installed, old_hash, new_hash):
    # Windows can briefly deny replacement just after the reopened CLI exits.
    # Only retry the rename, never an install, model request or session restore.
    waits = (0.05, 0.15, 0.4)
    for attempt in range(len(waits) + 1):
        if digest(backup) != old_hash or digest(installed) != new_hash:
            raise RuntimeError('rollback files changed; refusing replacement')
        try:
            backup.replace(installed)
            return
        except PermissionError as error:
            if getattr(error, 'winerror', None) not in (5, 32) or attempt == len(waits):
                raise
            time.sleep(waits[attempt])


def exercise(old, new, root, server):
    state = root / 'state'
    state.mkdir()
    project = root / 'project'
    project.mkdir()
    installed = root / 'bin' / ('i.exe' if os.name == 'nt' else 'i')
    installed.parent.mkdir()
    shutil.copy2(old, installed)
    if digest(old) == digest(new):
        raise ValueError('Two distinct builds required')
    env = {k: os.environ[k] for k in ('PATH', 'SystemRoot', 'WINDIR', 'PATHEXT') if k in os.environ}
    for key in ('HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP', 'TMPDIR'):
        env[key] = str(state)
    for key in ('CONFIG', 'DATA', 'CACHE', 'RUNTIME'):
        env[f'I_{key}_DIR'] = str(state / key.lower())
    env['NO_PROXY'] = env['no_proxy'] = '127.0.0.1'

    def run(*argv, success=True):
        result = subprocess.run(argv, cwd=root, env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, timeout=45)
        if (result.returncode == 0) != success:
            raise RuntimeError(f'{argv[0]} returned {result.returncode}: {result.stderr[-1000:]!r}')
        return result.stdout

    def turn(text, expected):
        before = len(server.requests)
        output = run(installed, '-C', project, '--session', state / 'history.json',
                     '--base-url', f'http://127.0.0.1:{server.server_port}',
                     '--model', 'test-model', text)
        assert len(server.requests) == before + 1 and f'answer-{before}'.encode() in output
        history = [(m['role'], m['content']) for m in server.requests[-1]['messages']
                   if m['role'] in ('user', 'assistant')]
        assert history == expected + [('user', text)], history

    turn('before', [])
    original = [('user', 'before'), ('assistant', 'answer-0')]
    snapshot = root / 'snapshot'
    shutil.copytree(state, snapshot)
    install = [new, 'install', '--bin-dir', installed.parent, '--replace', '--sha256']
    run(*install, '0' * 64, success=False)
    assert digest(installed) == digest(old)
    run(*install, digest(new))
    backup, = installed.parent.glob(installed.name + '.backup-*')
    assert digest(backup) == digest(old) and digest(installed) == digest(new)
    turn('upgraded', original)
    turn('reopen', original + [('user', 'upgraded'), ('assistant', 'answer-1')])

    # Never open newer session data with an older executable.
    state.rename(root / 'post-upgrade')
    snapshot.rename(state)
    restore_binary(backup, installed, digest(old), digest(new))
    assert digest(installed) == digest(old)
    turn('rolled-back', original)
    print(f'PASS: {digest(old)[:12]} -> {digest(new)[:12]} -> restored; 4 local requests')


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        message = {'role': 'assistant', 'content': f'answer-{len(self.server.requests)}'}
        self.server.requests.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
        body = json.dumps({'choices': [{'message': message, 'finish_reason': 'stop'}]}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('old', type=Path)
    parser.add_argument('new', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='i-upgrade-') as tmp, ThreadingHTTPServer(('127.0.0.1', 0), Fixture) as server:
        server.requests = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            exercise(args.old.resolve(strict=True), args.new.resolve(strict=True), Path(tmp).resolve(), server)
        finally:
            server.shutdown()
            thread.join()
