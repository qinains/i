#!/usr/bin/env python3
"""POSIX pseudo-terminal regressions; production console uses no Python."""
import codecs
import fcntl
import json
import os
import re
from pathlib import Path
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unicodedata

BINARY = Path(sys.argv[1] if len(sys.argv) > 1 else 'target/debug/i').resolve()
class Screen:
    def __init__(self, columns=32, rows=10):
        self.columns, self.rows = columns, rows
        self.lines = [[' '] * columns for _ in range(rows)]
        self.x = self.y = 0
        self.escape = ''
        self.decoder = codecs.getincrementaldecoder('utf8')('strict')
        self.full_clears = 0
    def down(self):
        self.y += 1
        if self.y == self.rows:
            self.lines.pop(0); self.lines.append([' '] * self.columns); self.y -= 1
    def put(self, c):
        width = 2 if unicodedata.east_asian_width(c) in ('W','F') else 1
        if self.x + width > self.columns:
            self.x = 0; self.down()
        self.lines[self.y][self.x] = c
        if width == 2: self.lines[self.y][self.x+1] = ''
        self.x += width
    def feed(self, data):
        for c in self.decoder.decode(data):
            if self.escape:
                self.escape += c
                if self.escape.startswith('\x1b]'):
                    if c == '\x07' or self.escape.endswith('\x1b\\'): self.escape = ''
                    continue
                if self.escape == '\x1b[': continue
                if len(self.escape) > 2 and '@' <= c <= '~':
                    value = self.escape[2:-1]
                    if c == 'K':
                        if value == '2': start, end = 0, self.columns
                        elif value == '1': start, end = 0, min(self.x + 1, self.columns)
                        else: start, end = min(self.x, self.columns), self.columns
                        self.lines[self.y][start:end] = [' '] * (end - start)
                    elif c == 'J':
                        if value == '2': self.full_clears += 1
                        self.lines[self.y][min(self.x,self.columns):] = [' '] * (self.columns-min(self.x,self.columns))
                        for row in range(self.y+1,self.rows): self.lines[row] = [' '] * self.columns
                    elif c == 'G': self.x = int(value or '1')-1
                    elif c == 'H' and ';' in value:
                        row,col=map(int,value.split(';'))
                        self.y,self.x=min(self.rows,row)-1,min(self.columns,col)-1
                    elif c == 'A': self.y = max(0,self.y-int(value or '1'))
                    self.escape = ''
                continue
            if c == '\x1b': self.escape = c
            elif c == '\r': self.x = 0
            elif c == '\n': self.down()
            else: self.put(c)
    def line(self): return ''.join(self.lines[self.y]).rstrip()
    def resize(self, columns):
        # Reflow preceding rows as well: the timing header and output can acquire extra rows.
        lines = [''.join(row).rstrip() for row in self.lines[:self.y + 1]]
        cursor, old_y, height = self.x, self.y, self.rows
        self.columns, self.rows = columns, 1
        self.lines = [[' '] * columns]
        self.x = self.y = 0
        location = None
        for i, line in enumerate(lines):
            cells = 0
            for c in line:
                if i == old_y and cells == cursor: location = (self.x, self.y)
                width = 2 if unicodedata.east_asian_width(c) in ('W','F') else 1
                if self.x + width > columns:
                    self.lines.append([' '] * columns); self.rows += 1
                self.put(c); cells += width
            if i != old_y:
                self.lines.append([' '] * columns); self.rows += 1
                self.down(); self.x = 0
        x, y = location or (self.x + max(0, cursor - cells), self.y)
        removed = max(0, self.rows - height)
        self.lines = self.lines[removed:] + [[' '] * columns for _ in range(max(0, height - self.rows))]
        self.rows = height
        self.x, self.y = x, max(0, y - removed)

class Console:
    def __init__(self, root, backend, session='pty', extra=(), share_fixture=False, quota_fixture=False, auto_screen=False, terminal=None):
        self.root = root; self.screen = Screen(); self.data = bytearray()
        self.master,self.slave = os.openpty()
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH',10,32,0,0))
        self.original = termios.tcgetattr(self.slave)
        env = os.environ.copy()
        env["I_LANG"] = "zh-CN"
        for key in ('API_KEY','DEEPSEEK_API_KEY','DEEPSEEK_TEST_API_KEY','OPENAI_API_KEY'):
            env.pop(key,None)
        env.update(TERM='xterm-256color', I_FIXED_COMPOSER='0', UI_TEST_ROOT=str(root), PYTHONIOENCODING='utf-8')
        env['I_NO_DESKTOP_NOTIFICATIONS']='1'
        env['I_OFFLINE_RATES']='1'
        if session=='theme':
            env.pop('NO_COLOR',None)
        if session=='apple-paste':
            env['HOME']=str(root/'test-home')
        if session=='notify':
            for name in ('I_NO_DESKTOP_NOTIFICATIONS','TMUX','ZELLIJ'): env.pop(name,None)
            env['TERM_PROGRAM']='ghostty'
        if auto_screen:
            for name in ('I_FIXED_COMPOSER','ZELLIJ','TERM_PROGRAM'): env.pop(name,None)
        if terminal:
            env.pop('TMUX',None)
            env.update(terminal)
        env.update(NO_PROXY='127.0.0.1,localhost', no_proxy='127.0.0.1,localhost')
        for name in ('CONFIG','DATA','CACHE','RUNTIME'): env[f'I_{name}_DIR'] = str(root/name.lower())
        if share_fixture:
            env['I_SHARE_PLUGIN']=str(Path(__file__).resolve().with_name('fixture_share_approval.mjs'))
        if quota_fixture:
            self.screen = Screen(112)
            env['PATH']=str(root)+os.pathsep+env['PATH']
            fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH',10,112,0,0))
        self.child = subprocess.Popen([str(BINARY),'--runtime','console','--no-logo',*(() if quota_fixture else ('--no-statusline',)),
            '--allow-all' if share_fixture else '--ask',f'--bin={backend}',
            f'--dir={root}',f'--session-name={session}',*extra], stdin=self.slave,stdout=self.slave,stderr=self.slave,
            env=env,start_new_session=True)
        self.wait(lambda: b'\x1b[?2004h' in self.data and self.screen.line() == '>')
        assert not termios.tcgetattr(self.slave)[3] & (termios.ECHO | termios.ICANON)
    def pump(self, seconds=.1):
        until = time.monotonic()+seconds
        while time.monotonic() < until:
            if select.select([self.master],[],[],max(0,until-time.monotonic()))[0]:
                data = os.read(self.master,65536); self.data.extend(data); self.screen.feed(data)
    def wait(self, condition, timeout=8):
        until=time.monotonic()+timeout
        while not condition():
            if time.monotonic()>until: raise AssertionError(f'console timeout; screen={self.screen.line()!r}, tail={bytes(self.data[-1500:])!r}')
            self.pump(.03)
    def send(self, text):
        os.write(self.master,text.encode() if isinstance(text,str) else text); self.pump(.12)
    def records(self):
        path=self.root/'calls.jsonl'
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
    def finished(self, count):
        # A footer repaint can repeat the label without completing a new turn.
        return self.data.count(b'\x1b]7501;state=done:app=i\x1b\\') == count
    def finish(self, code, scenario='normal exit'):
        self.wait(lambda:self.child.poll() is not None); self.pump()
        assert self.child.returncode==code,(self.child.returncode,bytes(self.data[-1000:]))
        restored = termios.tcgetattr(self.slave)
        if sys.platform == 'darwin':
            # Darwin can set this kernel state bit when switching back to canonical mode.
            restored[3] &= ~termios.PENDIN
            self.original[3] &= ~termios.PENDIN
        assert restored==self.original, (scenario, 'terminal attributes not restored', self.original, restored, bytes(self.data[-400:]))
        assert b'\x1b[?2004l' in self.data, 'bracketed paste not disabled'
    def close(self):
        if self.child.poll() is None: self.child.kill(); self.child.wait()
        termios.tcsetattr(self.slave,termios.TCSANOW,self.original)
        os.close(self.master);os.close(self.slave)

def check_terminal_tool():
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from threading import Thread
    requests=[]
    class Fixture(BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def do_POST(self):
            requests.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
            actions=[None,dict(names=['background_terminal']),dict(action='start',command='read -r line && sleep 1 && echo seen:$line'),
                     dict(action='send',job=1,line='abc'),dict(action='wait',job=1),None,None]
            i=len(requests)-1
            action=actions[i] if i<len(actions) else None
            message={'role':'assistant','content':'fixture-complete'}
            if action:
                message={'role':'assistant','tool_calls':[{'id':'t'+str(i),'type':'function',
                    'function':{'name':'tools' if i==1 else 'background_terminal','arguments':json.dumps(action)}}]}
            data=json.dumps({'choices':[{'message':message,'finish_reason':'tool_calls' if action else 'stop'}]}).encode()
            self.send_response(200)
            self.send_header('Content-Type','application/json')
            self.end_headers()
            self.wfile.write(data)
    with tempfile.TemporaryDirectory(prefix='i-terminal-') as root, ThreadingHTTPServer(('127.0.0.1',0),Fixture) as server:
        Thread(target=server.serve_forever,daemon=True).start()
        console=Console(Path(root),BINARY,extra=['--base-url',f'http://127.0.0.1:{server.server_port}/v1','--protocol','openai','--model','offline-fixture'])
        try:
            console.send('before\r')
            console.wait(lambda:console.finished(1))
            console.send('/bg model on\r')
            console.send('interactive\r')
            for _ in range(6):
                console.wait(lambda:console.finished(2) or '[y/N]' in console.screen.line())
                if console.finished(2): break
                console.send('y\r')
            console.wait(lambda:console.finished(2))
            console.send('/bg model off\r')
            console.send('after\r')
            console.wait(lambda:console.finished(3))
            names=[[t['function']['name'] for t in r['tools']] for r in requests]
            minimal=['shell','read','tools']
            assert names==[minimal]*2+[minimal+['background_terminal']]*4+[minimal],names
            assert requests[2]['tools'][:3]==requests[1]['tools']
            result=requests[5]['messages'][-1]['content']
            assert 'seen:abc' in result and '#1 running' not in result, result
            console.send('/exit\r')
            console.finish(0)
        finally:
            console.close()
            server.shutdown()

def measure_startup():
    import resource
    with tempfile.TemporaryDirectory(prefix='i-startup-') as tmp:
        root = Path(tmp).resolve()
        path = root / 'history.json'
        turns = int(os.environ.get('I_BENCH_TURNS', '50000'))
        if not 1 <= turns <= 500000:
            raise ValueError('I_BENCH_TURNS must be 1..500000')
        with path.open('w') as f:
            f.write('{"version":1,"workspace":' + json.dumps(str(root)) + ',"messages":[{"role":"system","content":"test"}')
            for n in range(turns):
                f.write(',{"role":"user","content":"task-%d"},{"role":"assistant","content":"ok"}' % n)
            f.write(']}')
        samples = []
        for _ in range(3):
            start = time.monotonic()
            console = Console(root, '/usr/bin/false', extra=[f'--session={path}'])
            try:
                samples.append(round((time.monotonic()-start)*1000, 1))
                console.send(b'\x1b[A')
                console.wait(lambda: f'task-{turns-1}' in console.screen.line())
                console.send(b'\x15/exit\r')
                console.finish(0)
            finally:
                console.close()
        rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
        print(json.dumps(dict(turns=turns, bytes=path.stat().st_size, prompt_ms=samples,
                              peak_child_rss_bytes=rss if sys.platform=='darwin' else rss*1024)))

if sys.argv[2:] == ['--measure-startup']:
    measure_startup()
    sys.exit(0)

def check_prompt_editor():
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from threading import Thread
    requests=[]
    class Fixture(BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def do_POST(self):
            requests.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
            self.send_response(200)
            self.send_header('Content-Type','application/json')
            self.end_headers()
            self.wfile.write(b'{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"edited draft"}}]}')
    with tempfile.TemporaryDirectory() as root, ThreadingHTTPServer(('127.0.0.1',0),Fixture) as server:
        Thread(target=server.serve_forever,daemon=True).start()
        console=Console(Path(root),BINARY,quota_fixture=True,terminal={'I_PROMPT_MODEL':'advanced-fixture'},
            extra=['--base-url',f'http://127.0.0.1:{server.server_port}/v1','--protocol','openai','--model','offline-fixture'])
        try:
            console.send('original')
            console.wait(lambda:'Ctrl+P 完善提示词'.encode() in console.data)
            console.send(b'\x10')
            console.send(b'\x1b[B'*3+b'\r')
            # Session choices start with inherit, then the current chat model.
            console.send(b'\x1b[B'*2+b'\r')
            preferences=Path(root)/'config'/'session-prompt-models'
            console.wait(lambda:any(preferences.glob('*.json')))
            preference, = preferences.glob('*.json')
            assert not (Path(root)/'config'/'prompt-model.json').exists()
            assert json.loads(preference.read_text())=='advanced-fixture'
            console.send('\r')
            console.wait(lambda:b'edited draft' in console.data)
            console.send('\r')
            console.wait(lambda:console.screen.line()=='> edited draft')
            assert len(requests)==1 and requests[0]['model']=='advanced-fixture'
            assert not requests[0].get('tools')
            messages=requests[0]['messages']
            assert [m['role'] for m in messages]==['system','user'] and messages[-1]['content']=='original'
            console.send(b'\x10')
            console.send(b'\x1b[B'*4+b'\r')
            console.wait(lambda:console.screen.line()=='> original')
            console.send(b'\x15/exit\r')
            console.finish(0)
            assert len(requests)==1 and not list(Path(root).rglob('pty.json'))
        finally:
            console.close()
        console=Console(Path(root),BINARY,quota_fixture=True,extra=['--model','offline-fixture'])
        try:
            console.send('second')
            console.send(b'\x10')
            console.wait(lambda:b'advanced-fixture' in console.data)
            console.send(b'\x1b[B'*3+b'\r')
            console.send(b'\r')
            assert json.loads(preference.read_text())=='advanced-fixture'
            console.send(b'\x1b[B'*3+b'\r')
            console.send(b'\x1b[A\r')
            console.wait(lambda:json.loads(preference.read_text())=='')
        finally:
            console.close()

check_prompt_editor()
if sys.argv[2:] == ['--check-editor']:
    sys.exit(0)
check_terminal_tool()

def check_share_approval(mode):
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from threading import Thread
    calls=[]
    class Fixture(BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def do_POST(self):
            req=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            last=req['messages'][-1]
            message={'role':'assistant','content':'done'}
            if last['role']=='user':
                origin=last['content'].split()[0]
                calls.append(origin)
                tool,args=('shell',{'command':'echo ok > local.txt'}) if origin=='local' else ('write',{'path':'remote.txt','content':'ok'})
                message={'role':'assistant','tool_calls':[{'id':'call_'+origin,'type':'function',
                    'function':{'name':tool,'arguments':json.dumps(args)}}]}
            data=json.dumps({'choices':[{'message':message,'finish_reason':'tool_calls' if 'tool_calls' in message else 'stop'}]}).encode()
            self.send_response(200)
            self.send_header('Content-Type','application/json')
            self.end_headers()
            self.wfile.write(data)
    with tempfile.TemporaryDirectory(prefix='i-approval-') as tmp, ThreadingHTTPServer(('127.0.0.1',0),Fixture) as server:
        root=Path(tmp)
        Thread(target=server.serve_forever,daemon=True).start()
        console=Console(root,BINARY,share_fixture=True,extra=['--base-url',f'http://127.0.0.1:{server.server_port}/v1','--protocol','openai','--model','offline-fixture'])
        try:
            console.send('/share view\r' if mode=='view' else '/share\r')
            console.wait(lambda:b'127.0.0.1/offline' in console.data)
            console.wait(lambda:b'Ada joined' in console.data)
            # A failed bind must not stop the original bridge. The fixture
            # submits through that same bridge after the local task below.
            store=next((root/'data/workspaces').iterdir())
            (store/'sessions').mkdir(exist_ok=True)
            (store/'sessions/blocked.json').write_text('{}')
            (store/'.share-blocked').write_text('not a socket directory')
            console.send('/resume blocked\r')
            console.wait(lambda:b'Session unchanged:' in console.data)
            console.send('local task\r')
            if mode=='view':
                console.wait(lambda:console.finished(1) and (root/'denied').exists())
                assert calls==['local'], calls
            else:
                console.wait(lambda:console.finished(2))
                assert calls==['local','remote'], calls
            assert (root/'local.txt').exists()
            assert (root/'remote.txt').exists()==(mode=='control')
            if mode=='control':
                console.send('/approval ask\r')
                (root/'local.txt').unlink()
                console.send('local again\r')
                console.wait(lambda:'[y/N]' in console.screen.line())
                console.send('n\r')
                console.wait(lambda:console.finished(3))
                assert not (root/'local.txt').exists()
            console.send('/exit\r')
            console.finish(0)
        finally:
            console.close()
            server.shutdown()

for share_mode in ('view','control'):
    check_share_approval(share_mode)

def check_local_guests():
    from contextlib import ExitStack
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    import re
    import shlex
    from threading import Event, Thread
    calls=[]
    transcripts=[]
    release=Event()
    disconnected=Event()
    class Fixture(BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def do_POST(self):
            req=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            task=req['messages'][-1]['content']
            transcripts.append([(m['role'],m['content']) for m in req['messages'] if m['role']!='system'])
            calls.append(task)
            if task=='hold':
                release.wait(15)
            if task=='in-flight':
                self.connection.settimeout(6)
                try:
                    if not self.connection.recv(1):
                        disconnected.set()
                except ConnectionResetError:
                    disconnected.set()
                except TimeoutError:
                    pass
                return
            message={'role':'assistant','content':'ack-'+task}
            if task=='run-shell':
                probe="""import fcntl, os, time
assert 'I_CONSOLE_OWNER_LEASE' not in os.environ
with open('shell-probe', 'a') as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    print('started', file=lock, flush=True)
    time.sleep(20)
"""
                # The shell waits for a descendant so killing just the shell
                # cannot satisfy the lock-release assertion.
                command=shlex.join([sys.executable,'-c',probe])+' & wait'
                message={'role':'assistant','tool_calls':[{'id':'call_sleep','type':'function',
                    'function':{'name':'shell','arguments':json.dumps({'command':command})}}]}
            reason='tool_calls' if 'tool_calls' in message else 'stop'
            data=json.dumps({'choices':[{'message':message,'finish_reason':reason}]}).encode()
            self.send_response(200)
            self.send_header('Content-Type','application/json')
            self.end_headers()
            self.wfile.write(data)

    with tempfile.TemporaryDirectory(prefix='i-guests-') as tmp, ThreadingHTTPServer(('127.0.0.1',0),Fixture) as server, ExitStack() as stack:
        Thread(target=server.serve_forever,daemon=True).start()
        stack.callback(server.shutdown)
        def start(session='pty'):
            console=Console(Path(tmp),BINARY,session=session,extra=['--base-url',f'http://127.0.0.1:{server.server_port}/v1',
                                                   '--protocol','openai','--model','offline-fixture'])
            stack.callback(console.close)
            return console
        host=start()
        host.send('hold\r')
        host.wait(lambda:calls==['hold'])
        stack.callback(release.set)
        guests=[start(),start()]
        for guest in guests:
            guest.wait(lambda:b'shared session' in guest.data)
        # Don't pump between writes: either guest can win the first receipt.
        for guest,task in zip(guests,['alpha','beta']):
            os.write(guest.master,('/queue '+task+'\r').encode())
        receipts={}
        for guest,task in zip(guests,['alpha','beta']):
            guest.wait(lambda:b'[queued #' in guest.data)
            sequence=int(re.search(rb'\[queued #(\d+)\]',guest.data)[1])
            receipts[sequence]=task
        assert len(receipts)==2,receipts
        expected=['hold']+[receipts[k] for k in sorted(receipts)]
        guests[0].send('/leave\r')
        guests[0].finish(0)
        release.set()
        host.wait(lambda:host.finished(3))
        assert calls==expected,calls
        peer=start()
        peer.wait(lambda:b'shared session' in peer.data)
        for guest in [guests[1],peer]:
            guest.wait(lambda:all(('ack-'+task).encode() in guest.data for task in expected))
            positions=[guest.data.index(('ack-'+task).encode()) for task in expected]
            assert positions==sorted(positions), (expected,positions)
        peer.send('/queue rejoined\r')
        host.wait(lambda:host.finished(4))
        for guest in [guests[1],peer]:
            # Replayed history isn't a reliable count of live completion events.
            guest.wait(lambda:b'ack-rejoined' in guest.data and
                       b'\x1b]7501;state=done:app=i\x1b\\' in guest.data.split(b'ack-rejoined',1)[1])
        assert calls==expected+['rejoined'], calls
        host.send('/exit\r')
        host.finish(0)
        for guest in [guests[1],peer]:
            guest.finish(0,'host exit')
            assert b'Local session host closed' in guest.data
        assert calls==expected+['rejoined'],calls

        # A killed owner cannot publish a clean shutdown. Leave its endpoint
        # untouched and require the next owner to recover the same session.
        host=start()
        peer=start()
        peer.wait(lambda:b'shared session' in peer.data)
        peer.send('/queue before-crash\r')
        host.wait(lambda:host.finished(1))
        peer.wait(lambda:b'ack-before-crash' in peer.data and peer.finished(1))
        host.child.kill()
        host.child.wait(timeout=5)
        peer.finish(1,'host killed')
        assert b'check history before resending' in peer.data
        assert b'Local session host closed' not in peer.data
        recovered=start()
        recovered.wait(lambda:b'ack-before-crash' in recovered.data)
        assert b'shared session' not in recovered.data
        peer=start()
        peer.wait(lambda:b'shared session' in peer.data and b'ack-before-crash' in peer.data)
        peer.send('/queue after-crash\r')
        recovered.wait(lambda:recovered.finished(1))
        peer.wait(lambda:b'ack-after-crash' in peer.data and peer.finished(1))
        recovered.send('/exit\r')
        recovered.finish(0)
        peer.finish(0,'recovered host exit')
        assert calls==expected+['rejoined','before-crash','after-crash'],calls
        history=[]
        for task,transcript in zip(calls,transcripts):
            history.append(('user',task))
            assert transcript==history,(task,transcript)
            history.append(('assistant','ack-'+task))

        host=start()
        peer=start()
        peer.wait(lambda:b'shared session' in peer.data)
        host.send('in-flight\r')
        host.wait(lambda:calls[-1]=='in-flight')
        peer.send('/queue pending\r')
        peer.wait(lambda:b'[queued #' in peer.data)
        host.child.kill()
        host.child.wait(timeout=5)
        peer.finish(1,'host killed with pending work')
        assert disconnected.wait(5),'model request outlived console host'
        recovered=start()
        recovered.wait(lambda:b'/recover to inspect' in recovered.data and b'in-flight' in recovered.data)
        recovered.send('/exit\r')
        recovered.finish(0,'in-flight recovery')
        assert calls==expected+['rejoined','before-crash','after-crash','in-flight'],calls

        host=start('shell-crash')
        host.send('run-shell\r')
        host.wait(lambda:'[y/N]' in host.screen.line())
        host.send('y\r')
        marker=Path(tmp)/'shell-probe'
        host.wait(lambda:marker.exists() and marker.read_text()=='started\n')
        with marker.open() as lock:
            def released():
                try:
                    fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
                except BlockingIOError:
                    return False
                fcntl.flock(lock,fcntl.LOCK_UN)
                return True
            assert not released()
            host.child.kill()
            host.child.wait(timeout=5)
            host.wait(released,timeout=5)
        recovered=start('shell-crash')
        recovered.wait(lambda:b'/recover to inspect' in recovered.data)
        recovered.send('/exit\r')
        recovered.finish(0,'shell recovery')
        assert marker.read_text()=='started\n'
        assert calls==expected+['rejoined','before-crash','after-crash','in-flight','run-shell'],calls

check_local_guests()

def check_quota(root, backend):
    import hashlib
    root=root.resolve()
    config, data = root/'config', root/'data'
    config.mkdir(parents=True)
    (data/'login').mkdir(parents=True)
    (data/'login/accounts.json').write_text(json.dumps({'active':'mock','host':'test',
        'accounts':[{'id':'mock','issuer':'test','subject':'mock','client_id':'fake','credentials':{'scopes':[]}}]}))
    plugin = data/'account'
    plugin.write_text('''#!/usr/bin/env python3
import sys,time
if "models" in sys.argv:
    from pathlib import Path
    with Path(__file__).with_name('catalog-count').open('a') as f: f.write('x')
    time.sleep(.4)
print('{"models":[{"slug":"fixture-one"},{"slug":"fixture-two"}],"accounts":[{"active":true,"signed_in":true,"email":"test@example.invalid"}]}')
''')
    plugin.chmod(0o755)
    (config/'native-plugins.json').write_text(json.dumps({'chatgpt':{
        'enabled':True, 'executable':plugin.name, 'sha256':hashlib.sha256(plugin.read_bytes()).hexdigest()}}))
    (config/'config.json').write_text(json.dumps({'model':'fixture-one','provider':{
        'managed_connection':'chatgpt','exec':[str(plugin),'--data-dir',str(data/'login'),'worker']}}))
    codex = root/'codex'
    codex.write_text('''#!/usr/bin/env python3
import sys, json, os
from pathlib import Path
root = Path(os.environ['UI_TEST_ROOT'])
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request: continue
    result = {}
    if request['method']=='account/read':
        result = {'account':{'type':'chatgpt','planType':'plus','email':(root/'email').read_text()}}
    if request['method']=='account/rateLimits/read':
        result = {'rateLimits':{'primary':{'usedPercent':int((root/'used').read_text()),'windowDurationMins':300}}}
    print(json.dumps({'id':request['id'],'result':result}),flush=True)
''')
    codex.chmod(0o755)
    (root/'email').write_text('test@example.invalid')
    (root/'used').write_text('12')
    original=(config/'config.json').read_bytes()
    for fixed,model in [(True,'fixture-two'),(False,'fixture-one')]:
        console=Console(root,backend,quota_fixture=True,auto_screen=fixed,terminal={'TERM_PROGRAM':'zed','I_LANG':'en'})
        try:
            def click_field(label):
                row,col=next((i,line.index(label)+1) for i,cells in enumerate(console.screen.lines,1)
                             if label in (line:=''.join(cells)))
                console.data.clear()
                console.send(f'\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m')
                if not fixed:
                    console.wait(lambda:b'\x1b[6n' in console.data)
                    console.send(f'\x1b[{console.screen.y+1};3R')
            if fixed:
                console.send('upgrade-work\r')
                console.wait(lambda:b'WORK_WAIT' in console.data)
            console.send('中文草稿')
            click_field('fixture-one auto' if fixed else 'fixture-two auto')
            if fixed: console.wait(lambda:b'Loading models' in console.data)
            console.wait(lambda:b'Choose a model' in console.data and model.encode() in console.data)
            if fixed:
                catalog_calls = (data/'catalog-count').read_text()
                assert catalog_calls
            else:
                assert b'Loading models' not in console.data
                assert (data/'catalog-count').read_text() == catalog_calls
            click_field(model)
            console.wait(lambda:b'provider default' in console.data)
            click_field('provider default')
            console.wait(lambda:((f'fixture-one auto → {model} auto' if fixed else f'{model} auto').encode() in console.data))
            assert console.screen.line()=='> 中文草稿'
            click_field('[ask]')
            console.wait(lambda:b'confirm tool calls' in console.data)
            console.send(b'\x1b')
            assert (config/'config.json').read_bytes()==original
            assert console.records()==['upgrade-work']
            if fixed:
                assert not console.finished(1)
                (root/'release-work').touch()
                console.wait(lambda:console.finished(1))
            console.send(b'\x15/exit\r')
            console.finish(0,'clickable footer')
        finally: console.close()
    console=Console(root,backend,quota_fixture=True)
    try:
        (root/'used').write_text('23')
        console.send('quota-stream\r')
        console.wait(lambda:b'5h 77% left' in console.data)
        assert not console.finished(1)
        (root/'quota-release').touch()
        console.wait(lambda:console.finished(1))
        for used in (12,34):
            (root/'used').write_text(str(used))
            console.send('test\r')
            console.wait(lambda:f'5h {100-used}% left'.encode() in console.data)
        (root/'email').write_text('other@example.invalid')
        console.send('test\r')
        console.wait(lambda:console.finished(4))
        console.wait(lambda:b'Codex' not in console.data.rsplit(b'\x1b[0J',1)[-1])
        console.send('/exit\r')
        console.finish(0, 'quota refresh')
    finally: console.close()

with tempfile.TemporaryDirectory(prefix='i-console-check-') as temporary:
    root=Path(temporary)
    backend=root/'backend'
    backend.write_text('''#!/usr/bin/env python3
import json,os,subprocess,sys,time
from pathlib import Path
root=Path(os.environ['UI_TEST_ROOT']);task=sys.argv[-1]
def publish(name, text):
    # The PTY driver treats existence as the completion signal.
    pending = root/(name+'.pending')
    pending.write_text(text)
    pending.replace(root/name)
with (root/'calls.jsonl').open('a') as file: file.write(json.dumps(task,ensure_ascii=False)+'\\n')
if task.startswith('Session goal: switch-test'):
    if 'turn 1/2' in task:
        print('UPGRADE_WAIT',flush=True)
        for _ in range(400):
            if (root/'release-goal').exists(): break
            time.sleep(.05)
        path=next(root.glob('data/workspaces/*/sessions/upgrade.json'))
        rows=[dict(role='user',content=task),
              dict(role='assistant',tool_calls=[dict(id='one',type='function',function=dict(name='read',arguments='{}'))]),
              dict(role='tool',tool_call_id='one',content='checked file'),
              dict(role='assistant',content='GOAL_PROGRESS: inspected file')]
        path.write_text(json.dumps(dict(version=1,workspace=str(root.resolve()),messages=rows)))
    else:
        print('UPGRADE_NEXT',flush=True)
elif task=='upgrade-work':
    print('WORK_WAIT',flush=True)
    for _ in range(400):
        if (root/'release-work').exists(): break
        time.sleep(.05)
elif task.startswith('Session goal: slow'):
    print('GOAL_WAITING',flush=True)
    time.sleep(60)
elif task=='慢任务':
    time.sleep(.3)
    encoded='后台你好'.encode();sys.stdout.buffer.write(encoded[:1]);sys.stdout.buffer.flush()
    time.sleep(.2);sys.stderr.write('\\x1b[2J');sys.stderr.flush()
    sys.stdout.buffer.write(encoded[1:]+b'\\n');sys.stdout.buffer.flush()
    time.sleep(.4);print('后台完成',flush=True)
elif task=='retry-check':
    assert os.environ['I_CONSOLE_LIVE_RETRY']=='1'
    for stage in ('connection_setup','connect_interrupted'):
        prefix='\\x1e'+os.environ['I_APPROVAL_TOKEN']
        sys.stderr.write(prefix+':retry:20:'+stage+':1\\x1e')
        sys.stderr.flush()
        for _ in range(200):
            if (root/stage).exists(): break
            time.sleep(.05)
        sys.stderr.write(prefix+':retry-done\\x1e')
        sys.stderr.flush()
    print('RETRY_DONE',flush=True)
elif task=='quota-stream':
    prefix='\\x1e'+os.environ['I_APPROVAL_TOKEN']+':tool-view:'
    for n in range(10):
        sys.stderr.write(prefix+json.dumps(dict(type='tool_result',id=str(n),display=dict(output='ok')))+'\\x1e')
    sys.stderr.flush()
    while not (root/'quota-release').exists(): time.sleep(.02)
elif task=='tool-stream':
    prefix='\\x1e'+os.environ['I_APPROVAL_TOKEN']+':tool-view:'
    for n in range(1, 5001):
        for event in (dict(type='step', step=n),
                      dict(type='tool', id=str(n), name='shell', arguments='{}'),
                      dict(type='tool_result', id=str(n), display=dict(output='结果'*256))):
            sys.stderr.write(prefix+json.dumps(event)+'\\x1e')
        sys.stderr.flush()
        if n%10==0:
            if (root/'stop-stream').exists(): break
            time.sleep(.02)
    print('STREAM_DONE',flush=True)
elif task in ('mouse-check','focus-check'):
    for event in [{'type':'step','step':1},{'type':'tool','id':'one','name':'shell','arguments':'{}'},
                  {'type':'tool_result','id':'one','display':{'output':'ok'}}]:
        sys.stderr.write('\\x1e'+os.environ['I_APPROVAL_TOKEN']+':tool-view:'+json.dumps(event)+'\\x1e')
    sys.stderr.flush()
    if task=='focus-check':
        print('FOCUS_READY',flush=True)
        for _ in range(300):
            if (root/'focus-stream').exists() and not (root/'focus-sent').exists():
                for n in range(2,61):
                    for event in [dict(type='tool',id=str(n),name='shell',arguments='{}'),
                                  dict(type='tool_result',id=str(n),display={'output':'ok'})]:
                        sys.stderr.write('\x1e'+os.environ['I_APPROVAL_TOKEN']+':tool-view:'+json.dumps(event)+'\x1e')
                    sys.stderr.flush()
                (root/'focus-sent').touch()
            if (root/'finish-focus').exists(): break
            time.sleep(.05)
        print('FOCUS_DONE',flush=True)
    else:
        print('mouse ready')
elif task=='manual-reply':
    spec=json.dumps({'question':'Choose','options':list('abcdef')})
    sys.stderr.write('\\x1e'+os.environ['I_APPROVAL_TOKEN']+':question:'+spec+'\\x1e')
    sys.stderr.flush()
    publish('reply.json',sys.stdin.readline())
    print('ANSWERED',flush=True)
elif task=='审批':
    sys.stderr.write('\\x1e'+os.environ['I_APPROVAL_TOKEN']+'\\x1eAllow? [y/N] ');sys.stderr.flush()
    publish('approval.txt',sys.stdin.readline());print('APPROVED',flush=True)
elif task=='超限草稿':
    sys.stderr.write('\x1e'+os.environ['I_APPROVAL_TOKEN']+':draft-context-limit\x1e')
    sys.stderr.flush();sys.exit(1)
elif task=='模式':
    manifest=json.loads(Path(sys.argv[sys.argv.index('--plugins')+1]).read_text())
    hook=next(h for h in manifest['hooks'] if h.get('module')=='approval')
    mode=Path(hook['exec'][hook['exec'].index('--mode-file')+1])
    worker=subprocess.Popen(hook['exec'],cwd=hook['cwd'],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    try:
        for ident,expected in enumerate(('auto','ask','auto'),1):
            deadline=time.monotonic()+8
            while json.loads(mode.read_text())['mode']!=expected:
                assert time.monotonic()<deadline,'mode update timed out'
                time.sleep(.01)
            frame={'id':ident,'event':'tool_approval','workspace':str(root),
                   'data':{'name':'write','arguments':{},'external':False,'decision':'ask'}}
            worker.stdin.write(json.dumps(frame)+'\\n');worker.stdin.flush()
            reply=json.loads(worker.stdout.readline())
            assert reply['id']==ident and 'error' not in reply,reply
            publish('mode-'+str(ident)+'.json',json.dumps(reply['data']))
    finally:
        worker.stdin.close();worker.wait(timeout=3)
    print('MODE DONE',flush=True)
elif task=='等待':
    print('WAITING',flush=True);time.sleep(60)
else: print('任务完成',flush=True)
''')
    backend.chmod(0o755)
    import shutil
    if shutil.which('ffmpeg'):
        work=root/'video'
        work.mkdir()
        subprocess.run(['ffmpeg','-nostdin','-loglevel','error','-f','lavfi','-i',
                        'testsrc=size=128x96:rate=5:duration=9','-c:v','mpeg4',str(work/'test clip.mp4')],check=True)
        nested=work/'workspace'
        nested.mkdir()
        for cwd,clip in [(work,'test clip.mp4'),(nested,'../test clip.mp4'),
                         (nested,(work/'test clip.mp4').resolve())]:
            console=Console(cwd,backend,terminal={'I_FIXED_COMPOSER':'1'})
            try:
                console.send(f'/video --start 1 "{clip}"\r')
                console.wait(lambda:b'Frames ready' in console.data)
                assert b'[Image #6]' in console.data and b'[Image #7]' not in console.data
                assert not console.records()
                console.send(b'\x15/exit\r')
                console.finish(0,'local video staging')
            finally: console.close()
    for fixed in (True,False):
        work=root/f'stream-{fixed}'
        work.mkdir()
        console=Console(work,backend,auto_screen=fixed,terminal={'TERM_PROGRAM':'zed'})
        try:
            console.send('tool-stream\r')
            # At 32 columns the summary can truncate the tool name after the count.
            def latest_count():
                return max(map(int,re.findall(r'(\d+) 次工具调用'.encode(),console.data)),default=0)
            console.wait(lambda:latest_count()>0)
            assert (b'\x1b[?1049h' in console.data)==fixed
            initial=latest_count()
            times=[]
            for n in range(40):
                draft=f'草稿{n:02}'
                console.pump(.015)
                start=time.monotonic()
                os.write(console.master,b'\x15'+draft.encode())
                while console.screen.line()!='> '+draft:
                    assert time.monotonic()-start<2, console.screen.line()
                    console.pump(.001)
                times.append((time.monotonic()-start)*1000)
            assert latest_count()>initial, 'tool output stalled during editing'
            # A fixed sleep can sample an unrelated tool repaint mid-frame.
            for key, expected in [(b'\x1b[A', '> tool-stream'), (b'\x1b[B', '> '+draft)]:
                os.write(console.master,key)
                deadline=time.monotonic()+.12
                while console.screen.line()!=expected:
                    assert time.monotonic()<deadline, (expected,console.screen.line(),bytes(console.data[-400:]))
                    console.pump(.001)
            assert b'STREAM_DONE' not in console.data
            (work/'stop-stream').touch()
            console.wait(lambda:console.finished(1))
            assert b'STREAM_DONE' in console.data and console.screen.line()=='> '+draft
            assert console.records()==['tool-stream']
            print(f'tool stream fixed={fixed}: edit P95 {sorted(times)[37]:.2f} ms',flush=True)
            console.send(b'\x15/exit\r')
            console.finish(0,'tool stream')
        finally: console.close()
    restore=root/'restore'
    restore.mkdir()
    console=Console(restore,backend,session='restore')
    try:
        console.send('/exit\r');console.finish(0)
    finally: console.close()
    sessions=next((restore/'data/workspaces').iterdir())/'sessions'
    sessions.mkdir(exist_ok=True)
    (sessions/'restore.json').write_text(json.dumps({'version':1,'workspace':str(restore.resolve()),
        'messages':[{'role':'user','content':'saved question'},{'role':'assistant','content':'saved reply'}]}))
    for auto in (True,False):
        console=Console(restore,backend,session='restore',auto_screen=auto)
        try:
            console.wait(lambda:b'saved reply' in console.data)
            assert (b'\x1b[?1049h' in console.data)==auto
            assert b'saved question' in console.data
            console.send('/exit\r');console.finish(0,'restored transcript')
        finally: console.close()
    for fixed in (True, False):
        name=f'resume-tools-{int(fixed)}'
        messages=[dict(role='user',content='saved question')]
        for n in range(12):
            call=dict(id=f'saved-{n}',type='function',function=dict(name='shell',arguments='{}'))
            messages.extend([dict(role='assistant',tool_calls=[call]),
                             dict(role='tool',tool_call_id=call['id'],content='old output')])
        messages.append(dict(role='assistant',content='saved reply'))
        (sessions/f'{name}.json').write_text(json.dumps(dict(version=1,workspace=str(restore.resolve()),messages=messages)))
        console=Console(restore,backend,session=name,terminal={'I_FIXED_COMPOSER':str(int(fixed))})
        try:
            def rows():
                return [''.join(row).rstrip() for row in console.screen.lines]
            def check_gap(label):
                lines=rows()
                matches=[i for i,line in enumerate(lines) if label in line]
                assert len(matches)==1,(fixed,label,lines)
                gap=lines[matches[0]+1:console.screen.y]
                assert console.screen.y>matches[0] and not any(not a and not b for a,b in zip(gap,gap[1:])),(fixed,label,lines)
            console.wait(lambda:'12 次历史工具调用'.encode() in console.data)
            check_gap('saved reply')
            # Inline history already prints the inspection shortcut. Opening
            # the overlay must not add another copy to the transcript.
            shortcuts=sum('/tools saved 1' in line for line in rows())
            console.send('/tools saved 1\r')
            console.wait(lambda:any('▸ #12 shell' in line for line in rows()))
            console.send(b'\x1b')
            console.wait(lambda:not any('▸ #12 shell' in line for line in rows()))
            check_gap('saved reply')
            assert sum('/tools saved 1' in line for line in rows())<=shortcuts, rows()
            console.send('focus-check\r')
            console.wait(lambda:b'FOCUS_READY' in console.data)
            check_gap('FOCUS_READY')
            console.send('/')
            console.send(b'\x15')
            check_gap('FOCUS_READY')
            (restore/'finish-focus').touch()
            console.wait(lambda:console.finished(1))
            check_gap('FOCUS_DONE')
            console.send('/exit\r');console.finish(0,'resume tool layout')
        finally:
            console.close()
            (restore/'finish-focus').unlink(missing_ok=True)
    assert console.records()==['focus-check','focus-check']
    (sessions/'interrupted.json').write_text(json.dumps({'version':1,'workspace':str(restore.resolve()),
        'messages':[{'role':'user','content':'do not repeat'}]}))
    console=Console(restore,backend,session='interrupted')
    try:
        console.wait(lambda:b'Interrupted turn' in console.data)
        assert console.records()==['focus-check','focus-check']
        console.send('/exit\r');console.finish(0,'interrupted checkpoint')
    finally: console.close()
    for auto in (True, False):
        work=root/f'path-{auto}'
        work.mkdir()
        console=Console(work,backend,auto_screen=auto)
        try:
            console.send('/mistyped /tmp/example\r')
            console.wait(lambda:b'unknown or multiline' in console.data)
            question='/Users/test/repos/example.com/检查这个目录？'
            console.send(f'\x1b[200~{question}\x1b[201~\r')
            console.wait(lambda:console.records()==[question])
            console.wait(lambda:console.finished(1))
            console.send('/exit\r');console.finish(0)
        finally: console.close()
    # These are PTY environment profiles, not real emulator GUI tests.
    profiles = [dict(TERM_PROGRAM=name) for name in ('zed','iTerm.app','ghostty','vscode')]
    profiles += [dict(TERM='tmux-256color',TMUX='fixture'), dict(ZELLIJ='1'), dict(TERM='vt100')]
    for i,profile in enumerate(profiles):
        work=root/f'term-{i}'
        work.mkdir()
        console=Console(work,backend,auto_screen=True,terminal=profile)
        try:
            fixed='ZELLIJ' not in profile and profile.get('TERM')!='vt100'
            assert (b'\x1b[?1049h' in console.data)==fixed, profile
            console.send('甲丙')
            console.send(b'\x1b[D')
            console.send('乙\r')
            console.wait(lambda:console.records()==['甲乙丙'])
            console.wait(lambda:console.finished(1))
            console.send('/exit\r');console.finish(0,str(profile))
            assert (b'\x1b[?1049l' in console.data)==fixed, profile
        finally: console.close()
    upgrade=root/'upgrade'
    upgrade.mkdir()
    original=BINARY
    BINARY=upgrade/'i'
    shutil.copyfile(original,BINARY)
    BINARY.chmod(0o755)
    console=Console(upgrade,backend,session='upgrade')
    try:
        console.send('first\r')
        console.wait(lambda:console.finished(1))
        replacement=upgrade/'replacement'
        shutil.copyfile(original,replacement)
        replacement.chmod(0o755)
        replacement.replace(BINARY)
        console.wait(lambda:b'CLI updated' in console.data,12)
        console.send('draft')
        console.send(b'\x07')
        assert b'console busy' in console.data and console.screen.line().endswith('draft')
        console.send(b'\x15')
        console.data.clear()
        console.send(b'\x07')
        console.wait(lambda:b'\x1b[?2004h' in console.data)
        console.send('second\r')
        console.wait(lambda:console.finished(1))
        assert console.records()==['first','second']
        console.send('/goal auto 2 switch-test\r')
        console.wait(lambda:b'UPGRADE_WAIT' in console.data)
        console.data.clear()
        shutil.copyfile(original,replacement)
        replacement.chmod(0o755)
        replacement.replace(BINARY)
        console.wait(lambda:b'CLI updated' in console.data,12)
        console.send(b'\x07')
        console.wait(lambda:b'Upgrade scheduled' in console.data)
        assert b'\x1b[?2004h' not in console.data
        (upgrade/'release-goal').touch()
        console.wait(lambda:b'UPGRADE_NEXT' in console.data)
        assert b'\x1b[?2004h' in console.data and b'continuing goal' in console.data
        assert len(console.records())==4
        assert 'turn 1/2' in console.records()[2] and 'turn 2/2' in console.records()[3]
        console.wait(lambda:console.finished(2))
        console.data.clear()
        console.send('upgrade-work\r')
        console.wait(lambda:b'WORK_WAIT' in console.data)
        console.send('/queue next-message\r')
        shutil.copyfile(original,replacement)
        replacement.chmod(0o755)
        replacement.replace(BINARY)
        console.wait(lambda:b'CLI updated' in console.data,12)
        console.send(b'\x07')
        console.wait(lambda:b'Upgrade scheduled' in console.data)
        console.send(b'\x07')
        console.wait(lambda:b'Upgrade cancelled' in console.data)
        console.send(b'\x07')
        (upgrade/'release-work').touch()
        console.wait(lambda:b'\x1b[?2004h' in console.data)
        assert console.records()[4:]==['upgrade-work','next-message'],console.records()
        console.send('/exit\r');console.finish(0,'upgrade')
    finally:
        console.close()
        BINARY=original
    check_quota(root/'quota',backend)
    console=Console(root,backend)
    try:
        for _ in range(2):
            console.send('你好');assert console.screen.line()=='> 你好';assert console.screen.x==6
            console.send(b'\x7f');assert console.screen.line()=='> 你';assert console.screen.x==4
            console.send(b'\x7f');assert console.screen.line()=='>';assert console.screen.x==2
        console.send('“中文”—…《》')
        assert console.screen.line()=='> “中文”—…《》', console.screen.line()
        assert console.screen.x==14
        console.send(b'\x15');assert console.screen.line()=='>'
        console.send('甲丙');console.send(b'\x1b[D');console.send('乙');console.send(b'\x1b[3~\x1b[H\x1b[3~\x1b[F')
        console.send('好\r');console.wait(lambda:console.records()==['乙好'])
        console.wait(lambda:console.finished(1))
        pasted = '中文\n/exit\n代码'
        def paste_hint():
            return any('Enter 展开编辑，不发送' in ''.join(row) for row in console.screen.lines)
        console.send(f'\x1b[200~{pasted}\x1b[201~')
        assert not paste_hint()
        assert console.records()==['乙好'];assert console.child.poll() is None
        # The 32-column viewport clips the folded token; inspect both ends.
        console.send(b'\x1b[H')
        assert console.screen.line().startswith('> [粘贴内容 #1'), console.screen.line()
        assert paste_hint()
        console.send(b'\x1b[F')
        assert not paste_hint()
        assert console.screen.line().endswith('代码]'), console.screen.line()
        console.send(b'\x1b[D')
        assert console.screen.x==2
        assert paste_hint()
        console.send(b'\x1b[C\x1b[D\r')
        assert not paste_hint()
        assert '代码' in console.screen.line(),console.screen.line()
        assert console.records()==['乙好'];assert console.child.poll() is None
        console.send('\r');console.wait(lambda:len(console.records())==2)
        assert console.records()[1]==pasted
        console.wait(lambda:console.finished(2))
        console.send('慢任务\r');console.wait(lambda:len(console.records())==3)
        console.send('草稿中文');console.wait(lambda:'后台完成'.encode() in console.data)
        console.wait(lambda:console.finished(3) and console.screen.line()=='> 草稿中文')
        assert console.screen.line()=='> 草稿中文',console.screen.line()
        assert '\ufffd'.encode() not in console.data
        assert console.screen.full_clears==0,'backend escape sequence reached terminal'
        console.send('\r');console.wait(lambda:len(console.records())==4);assert console.records()[3]=='草稿中文'
        console.wait(lambda:console.finished(4))
        console.send(b'\x1b[O')
        console.send('审批\r');console.wait(lambda:b'[y/N]' in console.data)
        console.wait(lambda:'\x1b]0;🔐 i\x07'.encode() in console.data)
        assert console.data.count(b'\x07\x1b]7501;state=blocked:kind=permission')==1
        console.send('/approval auto\r');assert not (root/'approval.txt').exists(), 'mode bypassed a pending ask decision'
        console.send('/approval ask\r');assert not (root/'approval.txt').exists()
        console.send('y\r');console.wait(lambda:(root/'approval.txt').exists())
        assert (root/'approval.txt').read_text()=='y\n'
        console.wait(lambda:console.finished(5))
        assert console.data.count(b'\x07\x1b]7501;state=done')==1
        console.send(b'\x1b[I')
        console.send('未提交');console.send(b'\x1b[A');assert '审批' in console.screen.line()
        console.send(b'\x1b[B');assert '未提交' in console.screen.line();console.send(b'\x15')
        console.send('开头'+'很长中文'*6+'结尾')
        assert console.screen.line().endswith('结尾')
        assert ''.join(console.screen.lines[console.screen.y-1]).startswith('> 开头')
        console.send(b'\x1b[H');assert console.screen.line().startswith('> 开头');assert console.screen.x==2
        console.send(b'\x15')
        assert any(''.join(row).startswith('[本轮完成]') for row in console.screen.lines[:console.screen.y]), console.screen.lines
        console.send('很长中文'*3)
        console.screen.resize(20);fcntl.ioctl(console.slave,termios.TIOCSWINSZ,struct.pack('HHHH',10,20,0,0))
        console.pump(.3);assert console.screen.x<20
        console.send(b'\x15');assert console.screen.line()=='>'
        assert any(''.join(row).startswith('[本轮完成]') for row in console.screen.lines[:console.screen.y]), console.screen.lines
        console.send('/approval auto\r');console.send('模式\r')
        console.wait(lambda:(root/'mode-1.json').exists())
        assert json.loads((root/'mode-1.json').read_text())['decision']=='allow'
        console.send('/approval ask\r');console.wait(lambda:(root/'mode-2.json').exists())
        assert json.loads((root/'mode-2.json').read_text())['decision']=='ask'
        console.send('/approval auto\r');console.wait(lambda:(root/'mode-3.json').exists())
        assert json.loads((root/'mode-3.json').read_text())['decision']=='allow'
        console.wait(lambda:console.finished(6))
        console.send('/approval\r');console.send(b'\x1b')
        console.send('/approval status\r');console.send(b'\x1b')
        assert console.records()[-1]=='模式', 'mode commands leaked into task input'
        console.send('超限草稿\r')
        console.wait(lambda: '超限草稿' in console.screen.line())
        assert console.records().count('超限草稿') == 1
        console.send(b'\x15')
        console.send('/exit\r');console.finish(1, 'context-limited draft')
    finally: console.close()
    console=Console(root,backend)
    try:
        console.send('/bg run printf "bg-%s" ok; sleep 60\r')
        console.wait(lambda:'后台终端: 1 · /bg'.encode() in console.data)
        console.send('/bg tail 1\r')
        console.wait(lambda:b'bg-ok' in console.data)
        console.send('/bg pty test -t 0 && read -r line && echo answer:$line\r')
        console.wait(lambda:b'#2 running' in console.data)
        console.send('/bg follow 2\r')
        console.wait(lambda:b'#2 follow' in console.data)
        console.send('/bg send 2 hello\r')
        console.wait(lambda:b'answer:hello' in console.data)
        console.wait(lambda:b'#2 Success' in console.data)
        console.send('/new\r')
        console.wait(lambda:b'new session:' in console.data)
        console.send('/goal slow\r')
        console.wait(lambda:b'GOAL_WAITING' in console.data)
        console.send('/goal pause\r')
        console.wait(lambda:b'goal paused' in console.data)
        console.send('/bg stop 1\r')
        console.wait(lambda:b'#1 stopped' in console.data)
        console.send('/exit\r');console.finish(130, 'goal pause')
    finally: console.close()
    console=Console(root,backend,session='other',terminal={'I_LANG':'en'})
    try:
        before=console.records()
        console.send('/resume\r')
        console.wait(lambda:b'1. slow' in console.data)
        console.send('\r')
        console.wait(lambda:b'open goal:' in console.data)
        console.send('/goal\r')
        console.wait(lambda:b'Goal (open): slow' in console.data)
        assert console.records()==before, 'restoring an open goal replayed work'
        console.send('/goal resume\r')
        console.wait(lambda:b'GOAL_WAITING' in console.data)
        console.send(b'\x1b')
        console.wait(lambda:b'Esc again to stop' in console.data)
        assert b'goal paused' not in console.data
        console.send(b'\x1b')
        console.wait(lambda:b'goal paused' in console.data)
        console.send('/goal done\r')
        console.wait(lambda:b'Goal marked done' in console.data)
        console.send('/goal clear\r')
        console.wait(lambda:b'Goal cleared' in console.data)
        console.send('/exit\r');console.finish(130, 'goal restart')
    finally: console.close()
    console=Console(root,backend,session='local-shell')
    try:
        before=console.records()
        (root/'000-local-only').touch()
        console.send('!ls\r')
        console.wait(lambda:b'000-local-only' in console.data)
        console.send(b'\x1b')
        console.wait(lambda:console.screen.line()=='>')
        console.send('!printf err%s or >&2; exit 7\r')
        console.wait(lambda:b'error' in console.data and b'exit status: 7' in console.data)
        console.send(b'\x1b')
        console.pump(.4)
        assert console.records()==before, 'local command reached model backend'
        console.send('/exit\r');console.finish(0, 'local shell')
    finally: console.close()
    for host in ('Zed','Apple_Terminal','vscode','WarpTerminal','Alacritty','Windows_Terminal','tmux'):
        console=Console(root,backend,session='notify',terminal={'TERM_PROGRAM':host})
        try:
            console.send(b'\x1b[O')
            console.send('background\r')
            console.wait(lambda:console.finished(1))
            console.pump(.2)
            assert console.data.count(b'\x07\x1b]7501;state=done')==1
            console.send('/exit\r');console.finish(0,host+' terminal notification')
        finally: console.close()
    console=Console(root,backend,session='notify')
    try:
        console.send('foreground\r')
        console.wait(lambda:console.finished(1))
        assert b'\x1b]9;i ' not in console.data
        console.send(b'\x1b[O')
        console.send('manual-reply\r')
        console.wait(lambda:'\x1b]9;i · notify · 等待你的回答\x1b\\'.encode() in console.data)
        console.pump(.4)
        assert console.data.count(b'\x1b]9;i ')==1
        console.send('A\r')
        console.wait(lambda:console.finished(2))
        assert '\x1b]9;i · notify · 本轮已完成\x1b\\'.encode() in console.data
        assert b'\x07\x1b]7501;state=done' not in console.data
        console.send('/exit\r');console.finish(0,'background notifications')
        (root/'reply.json').unlink()
    finally: console.close()
    if sys.platform=='darwin':
        import base64
        item=root/'test-home/Library/Group Containers/group.com.apple.coreservices.useractivityd/shared-pasteboard/items/3293A804-15E3-4256-9CC3-9E6516741579/IMG_5241.jpeg'
        item.parent.mkdir(parents=True)
        source=root/'pixel.png'
        source.write_bytes(base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='))
        subprocess.run(['/usr/bin/sips','-s','format','jpeg',str(source),'--out',str(item)],check=True,stdout=subprocess.DEVNULL)
        console=Console(root,backend,session='apple-paste')
        try:
            console.send(f"\x1b[200~'{item}' \x1b[201~")
            console.wait(lambda:b'[Image #1]' in console.data)
            assert b'IMG_5241' not in console.data
            console.send(b'\x03')
            console.finish(130,'Universal Clipboard')
        finally: console.close()
    console=Console(root,backend,session='theme',auto_screen=True,terminal={'TERM_PROGRAM':'zed','I_LANG':'en'})
    try:
        probe=b'\x1b]11;?\x07'
        assert probe in console.data
        console.send(b'\x1b]11;rgb:ffff/ffff/ffff\x07')
        console.data.clear()
        console.pump(2.6)
        assert not console.data, f'idle after theme reply: {bytes(console.data[:100])!r}'
        # A lost mouse-up must not pin the viewport after returning to the app.
        console.send(b'\x1b[<0;2;2M\x1b[<32;6;2M')
        console.wait(lambda:b'Esc: cancel selection' in console.data)
        console.send(b'\x1b[O\x1b[I')
        console.wait(lambda:probe in console.data)
        assert console.data.count(probe)==1
        # Dragging from the composer must keep the recovery hint visible even
        # when the terminal loses mouse-up without sending a focus event.
        console.send(b'\x1b[<0;2;10M\x1b[<32;5;3M')
        console.wait(lambda:'Esc: cancel selection' in ''.join(console.screen.lines[0]))
        console.data.clear()
        console.send(b'\x1b[<32;6;3M')
        assert console.data.count(b'\x1b[2K')==1,bytes(console.data)
        console.data.clear()
        console.send(b'\x1b[<32;6;3M')
        console.pump(1.3)
        assert not console.data,bytes(console.data)
        console.send(b'\x1b')
        console.wait(lambda:not any('Esc: cancel selection' in ''.join(row) for row in console.screen.lines))
        assert b'Esc again to exit' not in console.data
        console.send('restored')
        assert console.screen.line()=='> restored',console.screen.line()
        console.send(b'\x15/exit\r');console.finish(0,'idle theme and drag recovery')
    finally: console.close()
    console=Console(root,backend,session='retry',quota_fixture=True,terminal={'I_FIXED_COMPOSER':'1','I_LANG':'en'})
    try:
        def visible_retry():
            return [''.join(row) for row in console.screen.lines if 'Retrying #' in ''.join(row)]
        console.send('retry-check\r')
        for stage,label in [('connection_setup','Connecting'),('connect_interrupted','TLS/proxy interrupted')]:
            console.wait(lambda:any(label in row for row in visible_retry()))
            assert len(visible_retry())==1 and 'Esc ×2' in visible_retry()[0],visible_retry()
            (root/stage).touch()
        console.wait(lambda:console.finished(1) and b'RETRY_DONE' in console.data)
        assert not visible_retry(),visible_retry()
        console.send('/exit\r');console.finish(0,'one transient retry status')
    finally: console.close()
    console=Console(root,backend,session='repeat-turns')
    try:
        before=console.records()
        console.send('/continue 是，继续 3\r')
        console.wait(lambda:console.finished(3))
        assert console.records()==before+['是，继续']*3
        console.send('慢任务\r')
        console.send('/continue keep going 一直回复\r')
        console.wait(lambda:len(console.records())>=len(before)+6)
        console.send('/continue stop\r')
        console.wait(lambda:b'/continue \xc2\xb7 off' in console.data)
        console.pump(.4)
        sent=console.records()[len(before)+4:]
        assert len(sent)>=2 and set(sent)=={'keep going'},sent
        console.send('/exit\r');console.finish(0,'finite and continuous replies')
        assert console.records()[len(before)+4:]==sent
    finally: console.close()
    console=Console(root,backend,session='split-tools',terminal={'I_FIXED_COMPOSER':'1','I_LANG':'en'})
    try:
        console.send('focus-check\r')
        console.wait(lambda:b'FOCUS_READY' in console.data and b'1 tool call' in console.data)
        console.send('second instruction\r')
        console.wait(lambda:b'User input' in console.data)
        (root/'focus-stream').touch()
        console.wait(lambda:b'59 tool calls' in console.data)
        screen='\n'.join(''.join(row) for row in console.screen.lines)
        assert screen.index('1 tool call') < screen.index('second instruction') < screen.index('59 tool calls'),screen
        (root/'finish-focus').touch()
        # The fixture does not consume steering. A fast follow-up can
        # complete in the same PTY read, so check the ordered first finish.
        console.wait(lambda:b'FOCUS_DONE' in console.data and
                     b'\x1b]7501;state=done:app=i\x1b\\' in console.data.split(b'FOCUS_DONE',1)[1])
        console.send('/exit\r');console.finish(0,'tool groups separated by steering')
    finally:
        console.close()
        for marker in ('focus-stream','focus-sent','finish-focus'):
            (root/marker).unlink(missing_ok=True)
    console=Console(root,backend,session='live-selection',terminal={'I_FIXED_COMPOSER':'1','I_LANG':'en'})
    try:
        def visible_rows():
            return [''.join(row) for row in console.screen.lines]
        console.send('focus-check\r')
        console.wait(lambda:any('FOCUS_READY' in row for row in visible_rows()) and b'1 tool call' in console.data)
        console.send('draft')
        row=next(n for n,line in enumerate(visible_rows(),1) if 'FOCUS_READY' in line)
        console.send(f'\x1b[<0;1;{row}M\x1b[<32;6;{row}M')
        console.wait(lambda:b'Esc: cancel selection' in console.data)
        frozen=visible_rows()
        (root/'focus-stream').touch()
        console.wait(lambda:(root/'focus-sent').exists())
        console.pump(1.3)
        assert visible_rows()==frozen,(frozen,visible_rows())
        console.send(b'\x1b')
        console.wait(lambda:any('60 tool calls' in line for line in visible_rows()))
        assert console.screen.line()=='> draft',visible_rows()
        assert not any('Esc: cancel selection' in line for line in visible_rows())
        (root/'finish-focus').touch()
        console.wait(lambda:b'FOCUS_DONE' in console.data and console.finished(1))
        console.send(b'\x15/exit\r');console.finish(0,'live selection')
    finally:
        console.close()
        for marker in ('focus-stream','focus-sent','finish-focus'):
            (root/marker).unlink(missing_ok=True)
    console=Console(root,backend,session='focus')
    try:
        console.send('focus-check\r')
        console.wait(lambda:b'FOCUS_READY' in console.data and '1 次工具调用'.encode() in console.data)
        console.send(b'\x1b[O')
        console.pump(.4)
        console.data.clear()
        # Cross a timing tick without model or tool events.
        console.pump(1.3)
        assert not console.data, f'unfocused timer output: {bytes(console.data[:300])!r}'
        (root/'focus-stream').touch()
        console.wait(lambda:(root/'focus-sent').exists())
        console.pump(.4)
        assert not console.data, f'unfocused tool output: {bytes(console.data[:300])!r}'
        console.send(b'\x1b[I')
        console.wait(lambda:'本轮'.encode() in console.data and b'\x1b[?1002h' in console.data and '60 次工具调用'.encode() in console.data)
        (root/'finish-focus').touch()
        console.wait(lambda:b'FOCUS_DONE' in console.data and console.finished(1))
        console.send('/exit\r');console.finish(0,'focus')
    finally: console.close()
    console=Console(root,backend,session='mouse',terminal={'I_LANG':'en'})
    try:
        console.send('mouse-check\r')
        console.wait(lambda:console.finished(1) and b'1 tool call' in console.data)
        assert b'\x1b[?1002h' in console.data
        console.data.clear()
        console.send(b'\x1b[<64;2;1M')
        console.wait(lambda:b'\x1b[6n' in console.data)
        console.send(b'\x1b[10;3R')
        console.send(b'\x1b[<65;2;1M')
        console.pump(1.3)  # Simulate a missing cursor report.
        assert b'Esc for mouse' not in console.data and b'\x1b[?1002l' not in console.data
        def click(label, expected):
            row=next(i for i,line in enumerate(console.screen.lines,1) if label in ''.join(line))
            console.data.clear()
            console.send(f'\x1b[<0;5;{row}M\x1b[<0;5;{row}m')
            console.wait(lambda:b'\x1b[6n' in console.data)
            console.send(f'\x1b[{console.screen.y+1};3R')
            console.wait(lambda:expected.encode() in console.data)
        click('1 tool call','▸ #1 shell')
        click('▸ #1 shell','Step 1')
        console.send('/exit\r');console.finish(0,'mouse')
    finally: console.close()
    console=Console(root,backend,session='manual')
    try:
        console.send('manual-reply\r')
        console.wait(lambda:b'A. a' in console.data)
        console.wait(lambda:'\x1b]0;❓ i\x07'.encode() in console.data)
        console.send(b'\x1b[B'*6+b'\r')
        console.wait(lambda:'提交原文'.encode() in console.data)
        console.send(b'!pwd\x1b')
        console.pump(.4)
        assert not (root/'reply.json').exists()
        console.send(b'\rA\r')
        console.wait(lambda:b'ANSWERED' in console.data)
        assert json.loads((root/'reply.json').read_text())=={'text':'A'}
        console.send('/exit\r');console.finish(0,'manual')
    finally: console.close()
    console=Console(root,backend,session='double-escape',terminal={'I_LANG':'en'})
    try:
        console.send(b'\x1b')
        console.wait(lambda:b'Esc again to exit' in console.data)
        console.send(b'a')
        console.wait(lambda:b'> a' in console.data)
        console.send(b'\x7f')
        console.send(b'\x1b\x1b')
        console.finish(0, 'double escape')
    finally: console.close()
    for action in ('ctrl-c','sigterm','error'):
        console=Console(root,root/'does-not-exist' if action=='error' else backend)
        try:
            if action=='error': console.send('测试失败\r');console.finish(1,action)
            else:
                console.send('等待\r');console.wait(lambda:b'WAITING' in console.data)
                if action=='ctrl-c':console.send(b'\x03')
                else: console.child.send_signal(signal.SIGTERM)
                console.finish(130,action)
        finally:console.close()
print('PASS: PTY Chinese editing/cursor, paste, history, resize, concurrent UTF-8 output, approvals, live plugin modes, context-limited draft, Ctrl-C/SIGTERM/error restoration')
