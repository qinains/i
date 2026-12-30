"""Offline pre-commit check. Work on an index snapshot, never stash user files."""
import json
import os
from pathlib import Path
import re
import subprocess as sp
import sys
import tempfile

MODULE = 'crates/protocol/'
PATCH_MIN = 90


def git(*args):
    return sp.check_output(['git', *args])


def changed_lines(patch):
    for match in re.finditer(rb'^@@ -[0-9,]+ \+(\d+)(?:,(\d+))? @@', patch, re.M):
        start = int(match[1])
        yield from range(start, start + int(match[2] or 1))


def hits(text, root):
    result = {}
    for line in text.splitlines():
        if line.startswith('SF:'):
            path = Path(line[3:]).resolve().relative_to(root).as_posix()
        elif line.startswith('DA:'):
            number, count, *_ = line[3:].split(',')
            key = path, int(number)
            result[key] = result.get(key, False) or int(count) > 0
    if not result:
        raise ValueError('empty LLVM line map')
    return result


def check(label, covered, count, minimum):
    if not count:
        raise ValueError(f'{label}: empty denominator')
    passed = 100 * covered >= minimum * count
    print(f'{label}: {covered}/{count} ({100*covered/count:.2f}%), minimum {minimum}%:',
          'PASS' if passed else 'FAIL')
    return passed


def main():
    diff = ['diff', '--cached', '--no-renames', '--no-ext-diff', '--no-textconv']
    tree = git('write-tree')
    paths = git(*diff, '--name-only', '-z').split(b'\0')
    files = [os.fsdecode(p) for p in paths if p.startswith(MODULE.encode())]
    if not any(path.endswith('.rs') for path in files):
        print('i-protocol: no staged Rust changes; skipped')
        return 0
    changes = {}
    for path in files:
        if path.endswith('.rs'):
            patch = git(*diff, '-U0', '--inter-hunk-context=0', '--', ':(literal)' + path)
            changes[path] = set(changed_lines(patch))
    with tempfile.TemporaryDirectory(prefix='i-coverage-gate-') as tmp:
        base = Path(tmp).resolve()
        root = base/'source'
        root.mkdir()
        git('checkout-index', '--all', '--prefix=' + root.as_posix() + '/')
        if git('write-tree') != tree:
            raise SystemExit('Index changed; retry the coverage check.')
        env = os.environ.copy()
        for name in git('rev-parse', '--local-env-vars').decode().splitlines():
            env.pop(name, None)
        env['CARGO_TARGET_DIR'] = str(base/'target')
        env['CARGO_INCREMENTAL'] = '0'
        script = Path(__file__).resolve().with_name('protocol_coverage.py')
        sp.run([sys.executable, '-I', script, '--gate', root], cwd=root, env=env, check=True)
        report = base/'report'
        data = json.loads((report/'coverage.json').read_bytes())['data']
        totals = data[0]['totals']['lines']
        print(f"i-protocol (informational): {totals['covered']}/{totals['count']}")
        ok = True
        lines = hits((report/'lines.info').read_text(), root)
        patch = {(p, n) for p, nums in changes.items() for n in nums if (p, n) in lines}
        if patch:
            missed = sorted(k for k in patch if not lines[k])
            ok &= check('Changed lines', len(patch)-len(missed), len(patch), PATCH_MIN)
            for path, number in missed[:25]:
                print(f'  unhit: {path}:{number}')
        else:
            print('Changed lines: N/A (no mapped additions)')
        for path, nums in changes.items():
            if nums and not any(p == path for p, _ in lines):
                print(f'Not instrumented (unable to verify): {path}')
                ok = False
        if git('write-tree') != tree:
            raise SystemExit('Index changed during testing; retry.')
        return int(not ok)


if __name__ == '__main__':
    sys.exit(main())
