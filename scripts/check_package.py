#!/usr/bin/env python3
"""Offline integration check for a generated package; no real credentials or paid API."""
import hashlib
import glob
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import zipfile


def check_member(name, seen, size, total):
    parts = name.removesuffix('/').split('/')
    key = name.removesuffix('/').casefold()
    if (any(not part or part.endswith(('.', ' ')) for part in parts)
            or any(c in name for c in ('\\', ':', '\0'))
            or PureWindowsPath(name).drive or key in seen):
        raise ValueError(f'Unsafe or duplicate package member: {name!r}')
    seen.add(key)
    if len(seen) > 10000 or size < 0 or total + size > 512 * 1024 * 1024:
        raise ValueError('Package exceeds extraction limits')
    return total + size


def extract_package(archive, root):
    seen = set()
    total = 0
    if not zipfile.is_zipfile(archive):
        with tarfile.open(archive) as package:
            for entry in package:
                if not (entry.isfile() or entry.isdir()):
                    raise ValueError('Package links and special files are forbidden')
                total = check_member(entry.name, seen, entry.size, total)
            package.extractall(root, filter='data')
        return
    with zipfile.ZipFile(archive) as package:
        for entry in package.infolist():
            name = entry.orig_filename
            total = check_member(name, seen, entry.file_size, total)
            if stat.S_ISLNK(entry.external_attr >> 16) or entry.flag_bits & 1:
                raise ValueError(f'Unsafe ZIP member: {name!r}')
        for entry in package.infolist():
            target = root.joinpath(*PurePosixPath(entry.filename).parts)
            if entry.is_dir():
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with package.open(entry) as source, target.open('xb') as destination:
                    shutil.copyfileobj(source, destination)


def relocate_bundle(source, target):
    deadline = time.monotonic() + 3
    while True:
        try:
            source.rename(target)
            return
        except OSError as error:
            if getattr(error, 'winerror', None) not in (5, 32, 33) or time.monotonic() >= deadline:
                raise
            time.sleep(0.05)


def verify_manifest(bundle):
    remaining = {p.relative_to(bundle).as_posix(): p for p in bundle.rglob('*') if p.is_file()}
    manifest = remaining.pop('SHA256SUMS')
    for line in manifest.read_text(encoding='utf-8').splitlines():
        digest, name = line.split('  ', 1)
        path = remaining.pop(name, None)
        if path is None or hashlib.sha256(path.read_bytes()).hexdigest() != digest:
            raise ValueError(f'Invalid or duplicate checksum: {name!r}')
    if remaining:
        raise ValueError(f'Files missing from SHA256SUMS: {sorted(remaining)}')


def check(archive):
    sidecar = Path(str(archive) + '.sha256')
    if sidecar.read_text().split()[0] != hashlib.sha256(archive.read_bytes()).hexdigest():
        raise ValueError('Archive checksum mismatch')
    with tempfile.TemporaryDirectory(prefix='i-package-check-') as temporary:
        root = Path(temporary)
        extract_package(archive, root)
        bundle, = root.iterdir()
        verify_manifest(bundle)
        expected_notices = {
            'LICENSE.txt': 'LICENSE',
            'THIRD_PARTY_LICENSES.txt': 'THIRD_PARTY_LICENSES.txt',
        }
        for name, original in expected_notices.items():
            source = Path(__file__).resolve().parents[1] / original
            assert (bundle / name).read_bytes() == source.read_bytes(), name
        suffix = '.exe' if os.name == 'nt' else ''
        core = bundle / 'bin' / ('i' + suffix)
        helper = [core, '--runtime']
        metadata = json.loads((bundle / 'BUILD.json').read_text())
        assert metadata['layout'] == 'bundled'
        assert metadata['binary_total_bytes'] == core.stat().st_size
        assert len(list((bundle / 'bin').iterdir())) == 1
        if os.name != 'nt':
            subprocess.run([sys.executable, str(Path(__file__).with_name('check_tls.py')), str(core), '--web'],
                           check=True, timeout=45)
        environment = os.environ.copy()
        environment['I_PACKAGE_TEST_KEY'] = 'offline-fixture-only'
        environment['NO_PROXY'] = environment['no_proxy'] = '127.0.0.1,localhost'
        for name in ('CONFIG', 'DATA', 'CACHE', 'RUNTIME'):
            environment[f'I_{name}_DIR'] = str(root / name.lower())
        def run(argv, input_text=None):
            result = subprocess.run([str(value) for value in argv], env=environment, cwd=root,
                                    stdin=subprocess.DEVNULL if input_text is None else None,
                                    input=input_text, capture_output=True, text=True, timeout=45)
            assert result.returncode == 0, (result.args, result.returncode, result.stdout, result.stderr)
            return result
        assert run([core, '--version']).stdout.strip() == 'i ' + metadata['version']
        assert run([*helper, 'logo', '--svg']).stdout == (bundle / 'logo.svg').read_text(encoding='utf-8')
        run([*helper, 'init'])
        installed = root / 'installed/bin'
        run([core, 'install', '--bin-dir', installed])
        relocate_bundle(bundle, root / 'source-moved-away')
        core = installed / ('i' + suffix)
        helper = [core, '--runtime']
        doctor = json.loads(run([core, 'doctor']).stdout)
        assert doctor['generation_requests'] == 0 and doctor['catalog'] == 'not_requested', doctor
        manifest = json.loads(run([*helper, 'manifest']).stdout)
        for entry in manifest['tools'] + manifest['hooks'] + [manifest['provider']]:
            assert entry['exec'][0] == str(core) and entry['exec'][1] == '--runtime'
        workspace = root / 'project'
        workspace.mkdir()
        (workspace / 'unicode.txt').write_text('Hello 你好 Σ K\n', encoding='utf-8')
        for query, regex in [('hello', False), ('σ', False), (r'\p{Script=Han}+', True)]:
            frame = {'id': 1, 'event': 'tool', 'workspace': str(workspace),
                     'data': {'name': 'search', 'arguments': {'query': query, 'regex': regex}}}
            worker = subprocess.run([str(value) for value in [*helper, 'search']],
                                    input=json.dumps(frame) + '\n', env=environment, cwd=root,
                                    capture_output=True, text=True, timeout=20, check=True)
            reply = json.loads(worker.stdout)
            matches = json.loads(reply['data']['output'])['matches']
            assert len(matches) == 1 and matches[0]['path'] == 'unicode.txt', reply
        requests = []
        replacement = 'replacement-' + 'x' * 600
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass
            def do_POST(self):
                request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                requests.append(request)
                message = {'role':'assistant', 'content':'packaged-ok'}
                finish = 'stop'
                if len(requests) == 1:
                    message.update(content=None, tool_calls=[{'id':'package-call', 'type':'function',
                        'function':{'name':'edit','arguments':json.dumps({'path':'unicode.txt',
                            'edits':[{'old':'first\nsecond','new':replacement,'line_number':2}]})}}])
                    finish = 'tool_calls'
                elif len(requests) == 2:
                    message.update(content=None, tool_calls=[{'id':'discover-files', 'type':'function',
                        'function':{'name':'runtime_status','arguments':json.dumps({'file_tools':True})}}])
                    finish = 'tool_calls'
                response = json.dumps({'choices':[{'message':message,'finish_reason':finish}],
                    'usage':{'prompt_tokens':256,'prompt_tokens_details':{'cached_tokens':0},'completion_tokens':4}}).encode()
                self.send_response(200)
                self.send_header('Content-Type','application/json')
                self.send_header('Content-Length',str(len(response)))
                self.end_headers()
                self.wfile.write(response)
        server = ThreadingHTTPServer(('127.0.0.1',0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            config = root / 'config/config.json'
            config.write_text(json.dumps({'protocol':'openai','base_url':f'http://127.0.0.1:{server.server_port}',
                'model':'package-fixture','api_key_env':'I_PACKAGE_TEST_KEY','max_tokens':64,'use_max_tokens':True,
                'plugins':'builtin.json','budget':{'context_window':16384}}))
            console = run([*helper,'console','--no-logo',f'--dir={workspace}','--session-name=check'])
            assert 'Type a task' in console.stderr
            (workspace / 'unicode.txt').write_text('heading\nfirst\nsecond\n', encoding='utf-8')
            task_report = root / 'task-report.json'
            result = run([*helper,'console','--no-logo','--config',config,'-C',workspace,'--max-steps','3','--dangerously-skip-permissions',
                          '--task-report',task_report,'--task=Edit the fixture file.'])
            assert 'packaged-ok' in result.stdout
            assert '...\n[truncated]' in result.stderr, result.stderr
            expected_tools = {'read', 'edit', 'shell', 'view_image', 'list', 'glob',
                              'runtime_status', 'context_history', 'read_tool_output',
                              'skill_list', 'skill_load', 'skill_read'}
            assert len(requests) == 3, len(requests)
            initial = requests[0]['tools']
            names = [tool['function']['name'] for tool in initial]
            assert len(names) == len(expected_tools) and set(names) == expected_tools, names
            assert requests[1]['tools'] == initial, 'Editing must not change the tool prefix'
            expanded = requests[2]['tools']
            assert expanded[:len(initial)] == initial, 'Discovery must preserve the tool prefix'
            added = [tool['function']['name'] for tool in expanded[len(initial):]]
            assert sorted(added) == ['download', 'search', 'write'], added
            assert any(message.get('role')=='tool' for message in requests[1]['messages'])
            assert (workspace / 'unicode.txt').read_text(encoding='utf-8') == f'heading\n{replacement}\n'
            workspace_data = Path(json.loads(run([*helper,'paths','-C',workspace]).stdout)['workspace_data'])
            recovery = workspace_data / 'sessions' / 'recovery.json'
            recovery.write_text(json.dumps({'version':1,'workspace':str(workspace.resolve()),'messages':[],
                'journal':{'assistant':{'role':'assistant','tool_calls':[
                    {'id':call_id,'type':'function','function':{'name':'write',
                    'arguments':json.dumps({'path':'no-replay.txt','content':'unexpected'})}}
                    for call_id in ('pending','running')]},
                    'calls':[{'id':'pending','status':'waiting_approval'},
                             {'id':'running','status':'executing'}]}}), encoding='utf-8')
            resumed = run([*helper,'console','--no-logo','-C',workspace], '/resume recovery\n/exit\n')
            assert '1 not executed, 1 outcome(s) unknown' in resumed.stderr, resumed.stderr
            assert len(requests) == 3, 'Resume must not send a model request'
            assert not (workspace / 'no-replay.txt').exists()
            usage = json.loads(task_report.read_text())['usage']
            assert usage['resources']['requests'] == 3
            assert usage['cached_input'] == {'tokens':0, 'reported_responses':3}, usage
            print(f'{archive.name}: PASS — hashes, self-install/source relocation, portable bindings, single executable, doctor, console task, Lean tools, exact edit, recovery without replay, Unicode search, usage-based budget, cache accounting')
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)


if __name__ == '__main__':
    if len(sys.argv) < 2:
        raise SystemExit('Usage: python3 scripts/check_package.py dist/PACKAGE.{zip,tar.xz,tar.gz} [...]')
    for argument in sys.argv[1:]:
        matches = glob.glob(argument)
        if not matches:
            raise SystemExit(f'No archives match: {argument}')
        for match in sorted(matches):
            check(Path(match).resolve())
