#!/usr/bin/env python3
"""POSIX pseudo-terminal regressions; production console uses no Python."""
import codecs
import fcntl
import json
import os
from pathlib import Path
import select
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
    def __init__(self, root, backend, session='pty', extra=(), share_fixture=False, quota_fixture=False):
        self.root = root; self.screen = Screen(); self.data = bytearray()
        self.master,self.slave = os.openpty()
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH',10,32,0,0))
        self.original = termios.tcgetattr(self.slave)
        env = os.environ.copy()
        for key in ('API_KEY','DEEPSEEK_API_KEY','DEEPSEEK_TEST_API_KEY','OPENAI_API_KEY'):
            env.pop(key,None)
        env.update(TERM='xterm-256color', I_FIXED_COMPOSER='0', UI_TEST_ROOT=str(root), PYTHONIOENCODING='utf-8')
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
            actions=[None,dict(action='start',command='read -r line && sleep 1 && echo seen:$line'),
                     dict(action='send',job=1,line='abc'),dict(action='wait',job=1),None,None]
            i=len(requests)-1
            action=actions[i] if i<len(actions) else None
            message={'role':'assistant','content':'fixture-complete'}
            if action:
                message={'role':'assistant','tool_calls':[{'id':'t'+str(i),'type':'function',
                    'function':{'name':'background_terminal','arguments':json.dumps(action)}}]}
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
            assert [any(t['function']['name']=='background_terminal' for t in r['tools']) for r in requests]==[False,True,True,True,True,False]
            result=requests[4]['messages'][-1]['content']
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

def check_quota(root, backend):
    import hashlib
    config, data = root/'config', root/'data'
    config.mkdir(parents=True)
    (data/'login').mkdir(parents=True)
    plugin = data/'account'
    plugin.write_text('''#!/usr/bin/env python3
print('{"accounts":[{"active":true,"signed_in":true,"email":"test@example.invalid"}]}')
''')
    plugin.chmod(0o755)
    (config/'native-plugins.json').write_text(json.dumps({'chatgpt':{
        'enabled':True, 'executable':plugin.name, 'sha256':hashlib.sha256(plugin.read_bytes()).hexdigest()}}))
    (config/'config.json').write_text(json.dumps({'provider':{
        'managed_connection':'chatgpt','exec':[str(plugin),'--data-dir',str(data/'login')]}}))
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
    console=Console(root,backend,quota_fixture=True)
    try:
        for used in (12,34):
            (root/'used').write_text(str(used))
            console.send('test\r')
            console.wait(lambda:f'Codex 5h {100-used}% left'.encode() in console.data)
        (root/'email').write_text('other@example.invalid')
        console.send('test\r')
        console.wait(lambda:console.finished(3))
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
if task.startswith('Session goal: slow'):
    print('GOAL_WAITING',flush=True)
    time.sleep(60)
elif task=='慢任务':
    time.sleep(.3)
    encoded='后台你好'.encode();sys.stdout.buffer.write(encoded[:1]);sys.stdout.buffer.flush()
    time.sleep(.2);sys.stderr.write('\\x1b[2J');sys.stderr.flush()
    sys.stdout.buffer.write(encoded[1:]+b'\\n');sys.stdout.buffer.flush()
    time.sleep(.4);print('后台完成',flush=True)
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
        console.send(f'\x1b[200~{pasted}\x1b[201~')
        assert console.records()==['乙好'];assert console.child.poll() is None
        # The 32-column viewport clips the folded token; inspect both ends.
        console.send(b'\x1b[H')
        assert console.screen.line().startswith('> [Pasted Content #1'), console.screen.line()
        console.send(b'\x1b[F')
        assert console.screen.line().endswith(f'#1 {len(pasted)} chars]'), console.screen.line()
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
        console.send('审批\r');console.wait(lambda:b'[y/N]' in console.data)
        console.send('/approval auto\r');assert not (root/'approval.txt').exists(), 'mode bypassed a pending ask decision'
        console.send('/approval ask\r');assert not (root/'approval.txt').exists()
        console.send('y\r');console.wait(lambda:(root/'approval.txt').exists())
        assert (root/'approval.txt').read_text()=='y\n'
        console.wait(lambda:console.finished(5))
        console.send('未提交');console.send(b'\x1b[A');assert '审批' in console.screen.line()
        console.send(b'\x1b[B');assert '未提交' in console.screen.line();console.send(b'\x15')
        console.send('开头'+'很长中文'*6+'结尾')
        assert console.screen.line().endswith('结尾')
        assert ''.join(console.screen.lines[console.screen.y-1]).startswith('> 开头')
        console.send(b'\x1b[H');assert console.screen.line().startswith('> 开头');assert console.screen.x==2
        console.send(b'\x15')
        assert any(''.join(row).rstrip() == '[task finished]' for row in console.screen.lines[:console.screen.y])
        console.send('很长中文'*3)
        console.screen.resize(20);fcntl.ioctl(console.slave,termios.TIOCSWINSZ,struct.pack('HHHH',10,20,0,0))
        console.pump(.3);assert console.screen.x<20
        console.send(b'\x15');assert console.screen.line()=='>'
        assert any(''.join(row).rstrip() == '[task finished]' for row in console.screen.lines[:console.screen.y])
        console.send('/approval auto\r');console.send('模式\r')
        console.wait(lambda:(root/'mode-1.json').exists())
        assert json.loads((root/'mode-1.json').read_text())['decision']=='allow'
        console.send('/approval ask\r');console.wait(lambda:(root/'mode-2.json').exists())
        assert json.loads((root/'mode-2.json').read_text())['decision']=='ask'
        console.send('/approval auto\r');console.wait(lambda:(root/'mode-3.json').exists())
        assert json.loads((root/'mode-3.json').read_text())['decision']=='allow'
        console.wait(lambda:console.finished(6))
        console.send('/approval\r');console.send('/approval status\r')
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
        console.wait(lambda:b'background terminal running' in console.data)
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
    console=Console(root,backend,session='other')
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
    console=Console(root,backend,session='double-escape')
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
