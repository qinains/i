"""Offline unit coverage for i-protocol only. Nothing here deletes source files."""
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
import sys

gate = len(sys.argv) == 3 and sys.argv[1] == '--gate'
root = Path(sys.argv[2]).resolve() if gate else Path(__file__).resolve().parents[1]
out = root.parent/'report' if gate else Path(tempfile.mkdtemp(prefix='i-protocol-coverage-')).resolve()
out.mkdir(exist_ok=True)
print(out, flush=True)
env = dict(os.environ, CARGO_PROFILE_DEV_DEBUG='0', LLVM_PROFILE_FILE=str(out/'run-%p.profraw'))
if 'CARGO_TARGET_DIR' not in env:
    env['CARGO_TARGET_DIR'] = str(out/'target')


def run(*args, **kwargs):
    return sp.run(args, cwd=root, env=env, check=True, **kwargs)


base = ['cargo', 'rustc', '--locked', '--offline', '-p', 'i-protocol', '--lib']
# Check the non-test compilation too: test references can hide unused functions.
run(*base, '--', '--force-warn', 'dead_code')
result = run(*base, '--profile', 'test', '--message-format=json-render-diagnostics',
             '--', '-C', 'instrument-coverage', stdout=sp.PIPE)
[binary] = [v['executable'] for v in map(json.loads, result.stdout.splitlines())
            if v.get('executable') and v['profile']['test']]
run(binary, '--quiet')
profile = out/'run.profdata'
run('llvm-profdata', 'merge', '-sparse', *out.glob('run-*.profraw'), '-o', profile)
args = [binary, f'-instr-profile={profile}']
run('llvm-cov', 'report', *args)
if not gate:
    run('llvm-cov', 'show', *args, '-format=html', f'-output-dir={out}/html')
report = run('llvm-cov', 'export', *args, stdout=sp.PIPE).stdout
(out/'coverage.json').write_bytes(report)
if gate:
    with (out/'lines.info').open('wb') as stream:
        run('llvm-cov', 'export', *args, '-format=lcov', stdout=stream)
    sys.exit(0)
rows = set()
for group in json.loads(report)['data']:
    for fn in group['functions']:
        if fn['count'] == 0 and fn['regions']:
            line, col, _, _, _, file_id, *_ = fn['regions'][0]
            rows.add((fn['filenames'][file_id], line, col))
with (out/'unhit.txt').open('w') as f:
    for name, line, col in sorted(rows):
        print(f'{name}:{line}:{col}', file=f)
print('Review only (includes tests, closures and generated code):', out/'unhit.txt')
print(out/'html/index.html')
