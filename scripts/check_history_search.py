"""Exercise the local history CLI with synthetic messages only."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile


def check(binary, profile=None):
    with tempfile.TemporaryDirectory() as tmp:
        workspace = Path(tmp).resolve()
        session = workspace/'test.json'
        env = {'HOME': str(workspace), 'TMPDIR': str(workspace)}
        if profile:
            env['LLVM_PROFILE_FILE'] = profile
        messages = [
            {'role': 'user', 'content': '前目标'},
            {'role': 'user', 'content': [
                {'type': 'text', 'text': ''}, {'type': 'text', 'text': '甲'},
                {'type': 'image_url', 'text': 'hidden', 'image_url': {'url': 'hidden'}},
                {'type': 'input_text', 'text': '乙目标'}, {'type': 'text', 'text': '目标'}]},
            {'role': 'assistant', 'content': [{'type': 'output_text', 'text': '目标'+'字'*150}],
             'tool_calls': [{'function': {'name': 'ignored', 'arguments': 'hidden'}}]},
            {'role': 'assistant', 'content': None},
            {'role': 'user', 'content': [{'type': 'text', 'text': 3}, {'text': 'hidden'}]},
        ] + [{'role': 'user', 'content': [{'type': 'text', 'text': '目标'}]}]*49
        snapshot = json.dumps(dict(version=1, workspace=str(workspace), messages=messages)).encode()
        session.write_bytes(snapshot)

        def search(query, start=0):
            cmd = [binary, '--session', session, '--sessions', 'search', '--history-query', query,
                   '--history-start', str(start)]
            proc = subprocess.run(cmd, check=True, capture_output=True, cwd=workspace, env=env,
                                  stdin=subprocess.DEVNULL, timeout=15)
            assert session.read_bytes() == snapshot
            return list(map(json.loads, proc.stdout.splitlines())), proc.stderr

        page, cursor = search('目标')
        assert page[:3] == [[0, 'user', 3, '目标'], [1, 'user', 7, '目标'],
                            [2, 'assistant', 0, '目标'+'字'*126]], page[:3]
        assert len(page) == 50 and b'--history-start 52' in cursor
        tail, cursor = search('目标', 52)
        assert [hit[0] for hit in tail] == [52, 53] and b'--history-start' not in cursor
        assert not search('hidden')[0] and not search('甲\n乙')[0]
        print('history search: text parts, offsets, clipping, exclusions, cursor, snapshot PASS')


if __name__ == '__main__':
    check(Path(sys.argv[1]).resolve(), *sys.argv[2:])
