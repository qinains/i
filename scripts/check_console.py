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

# Fake workers that model a committed turn must persist the actual admission ID.
# Printing a reply alone intentionally leaves a draft and blocks session handoff.
SAVE_ADMISSION = """
def session_path():
    from pathlib import Path
    return Path(sys.argv[sys.argv.index('--session')+1] if '--session' in sys.argv else
                next(a.split('=',1)[1] for a in sys.argv if a.startswith('--session=')))
def save_admission():
    from pathlib import Path
    receipt=json.loads(Path(os.environ['I_CONSOLE_STEERING_INBOX']).read_text())['admission']
    assert receipt['text']==sys.argv[-1]
    path=session_path()
    rows=json.loads(path.read_text())['messages'] if receipt['start'] else []
    rows.append(dict(role='user',content=sys.argv[-1],_i_local_input=True,_i_admission_id=receipt['id']))
    path.write_text(json.dumps(dict(version=1,workspace=str(root.resolve()),messages=rows)))
"""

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
    def __init__(self, root, backend, session='pty', extra=(), share_fixture=False, quota_fixture=False, auto_screen=False, terminal=None, logo=False, rows=10):
        self.root = root; self.screen = Screen(rows=rows); self.data = bytearray()
        self.master,self.slave = os.openpty()
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH',rows,32,0,0))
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
        self.child = subprocess.Popen([str(BINARY),'--runtime','console',*(() if logo else ('--no-logo',)),*(() if quota_fixture else ('--no-statusline',)),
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

def check_resume_with_saved_input(fixed):
    import hashlib
    with tempfile.TemporaryDirectory(prefix='i-resume-') as tmp:
        root=Path(tmp).resolve()
        c=Console(root,'/usr/bin/false',session='fresh',rows=18,
                  terminal={'I_FIXED_COMPOSER':fixed,'I_LANG':'en'})
        try:
            workspace=next((root/'data/workspaces').iterdir())
            sessions=workspace/'sessions'
            sessions.mkdir(exist_ok=True)
            for name in ('alpha','beta'):
                path=sessions/(name+'.json')
                path.write_text(json.dumps(dict(version=1,workspace=str(root),messages=[
                    dict(role='user',content='question '+name),dict(role='assistant',content='reply '+name)])))
                if name=='beta':
                    old=time.time()-305
                    os.utime(path,(old,old))
            sid=hashlib.sha256(os.fsencode(sessions/'alpha.json')).hexdigest()
            inbox=workspace/'steering'/(sid+'.json')
            held=[dict(id='2'*32,text='SAVED-ONLY-A')]
            inbox.write_text(json.dumps(dict(events=dict(session_id=sid,sequence=0,rows=[]),items=[],held=held)))
            def expect(keys,marker):
                start=len(c.data)
                c.send(keys)
                c.wait(lambda:marker in c.data[start:])
            expect('/resume\r',b'2. beta')
            expect('\r',b'Saved local input')
            expect('/resume\r',b'2. beta')
            assert b'5m ago' in c.data
            expect('\x1b[B\r',b'session: beta;')
            assert json.loads(inbox.read_bytes())['held']==held
            assert b'SAVED-ONLY-A' not in c.data
            expect('/resume alpha\r',b'Saved local input')
            expect('/restore\r',b'SAVED-ONLY-A')
            assert c.records()==[]
            c.send('\x15/exit\r');c.finish(0,'resume with saved local input')
        finally:c.close()

def check_followup_recovery():
    import http.server
    import threading
    requests = []
    release = threading.Event()
    class Model(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args): pass
        def do_POST(self):
            requests.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
            if len(requests)==1:
                # The first console is interrupted before receiving a response.
                release.wait(25)
                return
            message = dict(role='assistant', content='done')
            body = json.dumps(dict(choices=[dict(message=message,finish_reason='stop')])).encode()
            self.send_response(200)
            self.send_header('Content-Type','application/json')
            self.send_header('Content-Length',str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with http.server.HTTPServer(('127.0.0.1',0),Model) as server, tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        threading.Thread(target=server.serve_forever,daemon=True).start()
        def reopen(backend=BINARY):
            return Console(root,backend,session='followup',
                extra=('--model','fixture','--base-url',f'http://127.0.0.1:{server.server_port}/v1'),
                terminal={'HOME':str(root),'I_LANG':'en'})
        console = reopen()
        try:
            console.send('first-task\r')
            console.wait(lambda: len(requests)==1,15)
            console.send('/queue review-me\r')
            console.send('/queue second\r')
            drafts = ['review-me', 'second']
            path = next(root.glob('data/workspaces/*/steering/*.json'))
            def saved(key):
                return [item['text'] for item in json.loads(path.read_text()).get(key, [])]
            console.wait(lambda: saved('followups')==drafts)
            ids = [row['id'] for row in json.loads(path.read_text())['followups']]
            console.send(b'\x03')
            console.finish(130, 'interrupt with durable follow-up')
            release.set()
            paused = root/'paused-worker'
            paused.write_text('#!/bin/sh\necho "$$" > "$UI_TEST_ROOT/worker-pid"\nexec sleep 25\n')
            paused.chmod(0o700)
            for attempt in range(2):
                console.close()
                console = reopen(paused if attempt else BINARY)
                console.wait(lambda: saved('held')==drafts)
                assert not saved('followups')
                console.send('/restore\r')
                console.wait(lambda: console.screen.line().endswith('second'))
                assert len(requests)==1 and saved('held')==drafts
                if attempt==0:
                    # SIGKILL after /restore but before Enter must not lose the draft.
                    console.child.kill()
                    console.child.wait()
            # Kill both processes after admission but before the first checkpoint.
            console.send('-edited\r')
            pid = root/'worker-pid'
            console.wait(lambda: pid.exists() and pid.read_text().strip())
            merged = 'review-me\n\nsecond-edited'
            try:
                journal = json.loads(path.read_text())
                assert journal['admission']['sources']==ids
                assert journal['admission']['text']==merged and not saved('held')
            finally:
                console.child.kill()
                console.child.wait()
                try: os.kill(int(pid.read_text()),signal.SIGKILL)
                except ProcessLookupError: pass
            console.close()
            console = reopen()
            console.wait(lambda: saved('held')==[merged])
            assert len(requests)==1
            console.send('/restore\r')
            console.wait(lambda: console.screen.line().endswith('second-edited'))
            console.send('\r')
            console.wait(lambda: len(requests)==2 and console.finished(1),15)
            assert requests[1]['messages'][-1]['content']==merged
            assert all('_i_admission_id' not in row and '_i_reviewed_inputs' not in row
                       for row in requests[1]['messages'])
            assert not saved('held')
            console.send('/exit\r')
            console.finish(0, 'commit reviewed follow-up')
            console.close()
            console = reopen()
            console.wait(lambda: b'Last recorded turn' in console.data, 2)
            assert b'fixture' in console.data and b'cost unknown' in console.data
            console.send('/exit\r')
            console.finish(0, 'reopen delivery without model or tools')
            assert len(requests)==2
        finally:
            release.set()
            console.close()
            server.shutdown()

if sys.argv[2:]==['--followup-recovery-only']:
    check_followup_recovery()
    print('PASS: merged follow-ups survive crashes before Enter and before checkpoint, without duplicates')
    sys.exit(0)

def host_command(root,method):
    inbox, = root.glob('data/workspaces/*/steering/*.json')
    stream = json.loads(inbox.read_text())['host']['stream']
    grant = root/'grant.json'
    access = dict(origin_id='mock', actor='operator', grant_id='one', stream_id=stream,
                  workspace_id='temporary', session_id=inbox.stem, inbox=str(inbox),
                  capabilities=['state.read','events.read','request.lookup'], expires_at=int(time.time())+60)
    hello = dict(type='hello', versions=['0.1'], want_role='worker', max_frame_bytes=262144,
                 capabilities=access['capabilities']+[method,'approval.decide'])
    launch = dict(args=[BINARY,'--runtime','host-protocol',grant],cwd=root,
                  env={'HOME':str(root),'PATH':'/usr/bin:/bin'})
    def exchange(*commands):
        body = ''.join(json.dumps(frame)+'\n' for frame in (hello,*commands))
        proc = subprocess.run(**launch,capture_output=True,text=True,input=body,timeout=5,check=True)
        assert not proc.stderr and 'Select database' not in proc.stdout
        welcome,*results=map(json.loads,proc.stdout.splitlines())
        assert welcome['type']=='welcome' and 'approval.decide' not in welcome['capabilities']
        assert len(results)==len(commands)
        return results
    grant.write_text(json.dumps(access))
    snapshot, = exchange(dict(type='command',method='state.read',request_id='view'))
    pull=dict(type='command',method='events.read',request_id='page',
              params=dict(origin_id='mock',stream_id=stream,after=0))
    page,again = exchange(pull,pull)
    assert page==again and page['next']==snapshot['high_water']
    assert [row['seq'] for row in page['events']]==list(range(1,page['next']+1))
    assert 'independent evidence' not in str(page)
    wrong=dict(pull,params=dict(pull['params'],stream_id='another'))
    assert exchange(wrong)[0]['code']=='snapshot_required'
    if method=='work.cancel':
        access.update(fence=snapshot['scope'],capabilities=hello['capabilities'][:-1])
        grant.write_text(json.dumps(access))
        cancel=dict(type='command',method=method,request_id='stop',scope=snapshot['scope'],params={})
        # A non-draining observer must not own the writer lock or the control pipe.
        with tempfile.TemporaryFile() as batch:
            batch.write((json.dumps(hello)+'\n').encode())
            batch.write((json.dumps(pull)+'\n').encode()*4096)
            end=batch.tell()
            batch.seek(0)
            observer=subprocess.Popen(**launch,stdin=batch,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
            try:
                assert select.select([observer.stdout],[],[],5)[0]
                first,second=exchange(cancel,cancel)
                assert observer.poll() is None and batch.tell()<end
            finally:
                if observer.poll() is None: observer.kill()
                observer.communicate(timeout=5)
        assert first==second and first['state']=='accepted'
        return
    if method=='work.start':
        import hashlib
        assert snapshot['state']=='idle'
        file=root/'fact.txt'
        job=dict(attempt_id='a',run_id='r',task_id='t',plan_rev=1,coordinator_id='host',
                 coordinator_epoch=1,binding_rev=4,sha256=hashlib.sha256(file.read_bytes()).hexdigest(),
                 max_bytes=1024,expected_lines=1)
        access.update(job=dict(**job,input=str(file)),fence=snapshot['scope'],
                      capabilities=hello['capabilities'][:-1]+['artifact.read'])
        hello['capabilities'].append('artifact.read')
        grant.write_text(json.dumps(access))
        start=dict(type='command',method=method,request_id='start',scope=snapshot['scope'],
                   params=dict(**job,action='count_lines',max_model_requests=0))
        exchange(start)
        assert file.read_text()=='independent evidence'
        file.unlink()
        receipt,evidence=exchange(start,dict(type='command',method='artifact.read',request_id='get',
                                             params=dict(request_id='start')))
        assert receipt['state']=='verified' and evidence['evidence']['lines']==1
        assert evidence['evidence']['model_requests']==0
        return
    pending, = snapshot['pending_questions']
    assert pending.pop('options')==2
    answer=dict(type='command',method='question.answer',request_id='answer',scope=snapshot['scope'],
                params=dict(**pending,option_id=1))
    assert exchange(answer)[0]['code']=='unsupported_capability'
    access.update(fence=snapshot['scope'],capabilities=hello['capabilities'][:-1])
    grant.write_text(json.dumps(access))
    first, = exchange(answer)
    assert first.get('state')=='accepted', (snapshot,first)
    assert exchange(answer)[0]==first

def check_async_questions(restart=False, synchronous=False, kind=None, host=False):
    import http.server
    import threading
    requests = []
    class Model(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args): pass
        def do_POST(self):
            requests.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
            step = len(requests)
            message = dict(role='assistant', content='done')
            if step <= (1 if synchronous else 2):
                name, args = (('ask_user' if synchronous else 'ask_user_async', dict(question='Select database?', options=['SQLite','Other']))
                              if step == 1 else ('read', dict(files=[dict(path='fact.txt')])))
                if step == 1 and kind:
                    args['kind'] = kind
                message = dict(role='assistant',content=None,tool_calls=[dict(id=f'q{step}',type='function',
                    function=dict(name=name,arguments=json.dumps(args)))])
                if step == 1 and kind == 'decision':
                    for tool, args in [('read',dict(files=[dict(path='fact.txt')])),('write',dict(path='stale',content='stale'))]:
                        message['tool_calls'].append(dict(id=tool,type='function',function=dict(name=tool,arguments=json.dumps(args))))
            body = json.dumps(dict(choices=[dict(message=message,
                finish_reason='tool_calls' if 'tool_calls' in message else 'stop')])).encode()
            self.send_response(200)
            self.send_header('Content-Type','application/json')
            self.send_header('Content-Length',str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with http.server.HTTPServer(('127.0.0.1',0),Model) as server, tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        (root/'fact.txt').write_text('independent evidence')
        threading.Thread(target=server.serve_forever,daemon=True).start()
        def reopen():
            return Console(root,BINARY,extra=('--model','fixture','--base-url',f'http://127.0.0.1:{server.server_port}/v1'),
                           terminal={'HOME':str(root),'I_LANG':'en'})
        def verify_dialogue(data):
            visible = re.sub(r'\x1b\[[0-9;?]*[A-Za-z]', '', data.decode('utf8', errors='replace'))
            prompt = visible.index('? Select database?')
            first = visible.index('A. SQLite', prompt)
            second = visible.index('B. Other', first)
            reply = visible.index('↪ Re: Select database?', second)
            assert 'SQLite' in visible[reply:] and 'question_answered' not in visible
        console = reopen()
        try:
            console.send('inspect\r')
            if kind:
                console.wait(lambda: b'/reply' in console.data or len(requests)>1, 15)
                console.pump(.4)
                assert b'/reply' in console.data, (kind, 'question was not registered')
                if kind != 'optional':
                    assert len(requests)==1, (kind, 'unexpected model step while waiting')
                    if host:
                        host_command(root,'question.answer')
                    else:
                        # Legacy terminals report Shift+Enter as a plain CR.
                        console.send(b'\r' if kind=='blocking' else b'\x1b[13;2u')
                        console.wait(lambda: b'> A. SQLite' in console.data)
                        assert len(requests)==1, 'opening a question must not answer it'
                        console.send(b'\r')
                console.wait(lambda: len(requests)==3 and console.finished(1),15)
                history = requests[1]['messages']
                if host:
                    verify_dialogue(console.data)
                if kind == 'optional':
                    assert not any('question_answered' in str(m) for m in history)
                else:
                    assert json.loads(history[-1]['content'])['choice']==1
                if kind == 'decision':
                    outputs = {m['tool_call_id']:m['content'] for m in history if m['role']=='tool'}
                    assert 'independent evidence' in outputs['read']
                    assert outputs['write'].startswith('SKIPPED:') and not (root/'stale').exists()
                    start = len(console.data)
                    console.send('/events\r')
                    console.wait(lambda: b'Harness events' in console.data[start:] and b'ToolFinished' in console.data[start:])
                    assert b'independent evidence' not in console.data[start:] and len(requests)==3
                    console.send(b'\x1b')
                    console.pump(.25)
                console.send('/exit\r')
                console.finish(0,kind)
                if host:
                    host_command(root,'work.start')
                    assert len(requests)==3
                state = json.loads(next(root.glob('data/workspaces/*/steering/*.json')).read_text())
                rows = state['events']['rows']
                assert rows[0]['kind']=='user_message' and all(e['consumed'] for e in rows)
                assert len({e['session_id'] for e in rows})==len({e['turn_id'] for e in rows})==1
                assert [e['sequence'] for e in rows]==list(range(1, len(rows)+1))
                assert len({e['event_id'] for e in rows})==len(rows)
                created, = [e for e in rows if e['kind']=='question_created']
                assert created['question_kind']==kind
                if kind != 'optional':
                    answered, = [e for e in rows if e['kind']=='question_answered']
                    assert answered['question_id']==created['question_id'] and answered['interrupts']
                if kind == 'decision':
                    tools = [e['kind'] for e in rows if e['call_id']=='write']
                    assert tools==['tool_skipped'], tools
                return
            if synchronous:
                console.wait(lambda: b'B. Other' in console.data,15)
                console.send('\r')
                console.wait(lambda: len(requests)==2 and console.finished(1),15)
                verify_dialogue(console.data)
                console.send('/exit\r')
                console.finish(0,'synchronous question and reply')
                return
            console.wait(lambda: len(requests) >= 3 and b'/reply' in console.data, 20)
            console.pump(.4)
            assert len(requests)==3 and 'independent evidence' in str(requests[2]['messages'])
            ack = json.loads(requests[1]['messages'][-1]['content'])
            if restart:
                console.send(b'\x03')
                console.finish(130,'interrupt with unanswered question')
                console.close()
                console = reopen()
                console.send('/questions\r')
                console.wait(lambda: b'Unanswered questions' in console.data and b'Select database?' in console.data)
                console.send(f"/reply {ack['question_id'][:8]} 1\r")
                console.wait(lambda: b'Response held locally' in console.data)
                console.send('/exit\r')
                console.finish(0,'restart with saved answer')
                console.close()
                console = reopen()
                console.send('/restore\r')
                console.wait(lambda: b'question_answered' in console.data)
                assert len(requests)==3 and b'Unanswered questions' not in console.data
                console.send('\r')
                console.wait(lambda: len(requests)==4 and console.finished(1),15)
                console.send('/exit\r')
                console.finish(0,'send reviewed answer')
                answer = json.loads(requests[3]['messages'][-1]['content'])
                assert answer == dict(type='question_answered',choice=1,question_id=ack['question_id'])
                console.close()
                console = reopen()
                verify_dialogue(console.data)
                console.send('/exit\r')
                console.finish(0,'restored reply history')
                return
            console.send('kept draft')
            console.send(b'\x0f')  # Ctrl+O works without extended key reporting.
            console.send(b'\r')
            console.wait(lambda: len(requests)==4 and console.finished(1),15)
            answer = json.loads(requests[3]['messages'][-1]['content'])
            assert answer == dict(type='question_answered',choice=1,question_id=ack['question_id'])
            assert console.screen.line()=='> kept draft'
            verify_dialogue(console.data)
            console.send(b'\x15/exit\r')
            console.finish(0,'async answer')
        finally:
            console.close()
            server.shutdown()

if sys.argv[2:]==['--question-gates-only']:
    for kind in ('blocking','decision','optional'):
        check_async_questions(kind=kind)
    print('PASS: blocking, decision, optional question gates')
    sys.exit(0)

if not sys.argv[2:] or sys.argv[2:]==['--resume-only']:
    for fixed in ('0','1'):
        check_resume_with_saved_input(fixed)
    if sys.argv[2:]:
        print('PASS: /resume keeps saved input local to its session')
        sys.exit(0)

if sys.argv[2:]==['--questions-only']:
    check_async_questions()
    check_async_questions(restart=True)
    check_async_questions(synchronous=True)
    print('PASS: asynchronous question, independent tools, draft preservation, restart and reviewed reply')
    sys.exit(0)

def check_read_group(mode):
    import http.server
    import threading
    requests = []
    files = {'parallel':'abcd', 'duplicate':'aa', 'gated':'ab'}[mode]
    def call(key, name, **args):
        return dict(id=key, type='function', function=dict(name=name, arguments=json.dumps(args)))
    calls = [call(f'r{i}', 'read', files=[dict(path=f'{name}.txt')]) for i,name in enumerate(files)]
    if mode=='parallel':
        calls.append(call('save','write',path='summary.txt',content='checked'))
    class Model(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args): pass
        def do_POST(self):
            requests.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
            first = len(requests)==1
            message = dict(role='assistant', content=None, tool_calls=calls) if first else dict(role='assistant',content='done')
            body = json.dumps(dict(choices=[dict(message=message,finish_reason='tool_calls' if first else 'stop')])).encode()
            self.send_response(200)
            self.send_header('Content-Type','application/json')
            self.send_header('Content-Length',str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with http.server.HTTPServer(('127.0.0.1',0),Model) as server, tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        for name in set(files):
            (root/f'{name}.txt').write_text(f'evidence-{name}')
        extra = ['--model','fixture','--base-url',f'http://127.0.0.1:{server.server_port}/v1']
        if mode=='gated':
            config = root/'policy.json'
            config.write_text(json.dumps({'tool_policy':{'require_confirmation':[{'tool':'read'}]}}))
            extra.extend(['--config',str(config)])
        threading.Thread(target=server.serve_forever,daemon=True).start()
        console = Console(root,BINARY,session='reads',extra=extra,terminal={'HOME':str(root),'I_LANG':'en'})
        def events():
            return json.loads(next(root.glob('data/workspaces/*/steering/*.json')).read_text())['events']['rows']
        def lifecycle():
            return [(e['kind'],e['call_id']) for e in events() if e['kind'].startswith('tool_')]
        try:
            console.send('inspect files\r')
            if mode=='parallel':
                console.wait(lambda: b'[y/N]' in console.data,15)
                assert len(requests)==1 and not (root/'summary.txt').exists()
                # Durable starts precede all finishes; no timing threshold or dependency on file size.
                assert lifecycle()==[(kind,f'r{i}') for kind in ('tool_started','tool_finished') for i in range(4)], lifecycle()
                console.send('/approve\r')
            elif mode=='gated':
                console.wait(lambda: b'[y/N]' in console.data,15)
                assert not lifecycle()
                offset = len(console.data)
                console.send('/deny\r')
                console.wait(lambda: b'[y/N]' in console.data[offset:])
                assert not any(kind=='tool_started' for kind,_ in lifecycle())
                console.send('/approve\r')
            console.wait(lambda: len(requests)==2 and console.finished(1),15)
            outputs = [m for m in requests[1]['messages'] if m['role']=='tool']
            assert [m['tool_call_id'] for m in outputs]==[c['id'] for c in calls], outputs
            if mode=='gated':
                assert 'evidence-a' not in outputs[0]['content'] and 'evidence-b' in outputs[1]['content']
                assert [key for kind,key in lifecycle() if kind=='tool_started']==['r1']
                assert [e['kind'] for e in events() if e['kind'].startswith('approval_')]==[
                    'approval_requested','approval_denied','approval_requested','approval_granted']
            elif mode=='duplicate':
                assert lifecycle()==[(kind,key) for key in ('r0','r1') for kind in ('tool_started','tool_finished')], lifecycle()
            else:
                assert all(f'evidence-{name}' in row['content'] for name,row in zip(files,outputs))
                assert lifecycle()[-2:]==[('tool_started','save'),('tool_finished','save')]
                assert (root/'summary.txt').read_text()=='checked'
            console.send('/exit\r')
            console.finish(0,mode)
        finally:
            console.close()
            server.shutdown()

if sys.argv[2:]==['--read-group-only']:
    for mode in ('duplicate','gated','parallel'):
        check_read_group(mode)
    print('PASS: ordered independent reads, serial duplicate paths and approval boundaries')
    sys.exit(0)

def check_goal_revision(wait_approval=False, steer=False, deny=False, host_cancel=False):
    import http.server
    import threading
    requests = []
    release = threading.Event()
    class Model(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args): pass
        def do_POST(self):
            requests.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
            message = dict(role='assistant', content='done')
            if len(requests) == 1:
                release.wait(15)
                args = json.dumps(dict(path='stale.txt', content='wrong version'))
                message = dict(role='assistant',content=None,tool_calls=[dict(id='old',type='function',
                    function=dict(name='write',arguments=args))])
            elif steer and len(requests) == 2:
                args = json.dumps(dict(path='fresh.txt', content='new version'))
                message = dict(role='assistant',content=None,tool_calls=[dict(id='fresh',type='function',
                    function=dict(name='write',arguments=args))])
            body = json.dumps(dict(choices=[dict(message=message,
                finish_reason='tool_calls' if 'tool_calls' in message else 'stop')])).encode()
            self.send_response(200)
            self.send_header('Content-Type','application/json')
            self.send_header('Content-Length',str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with http.server.HTTPServer(('127.0.0.1',0),Model) as server, tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        threading.Thread(target=server.serve_forever,daemon=True).start()
        console = Console(root,BINARY,session='revision',
                          extra=('--model','fixture','--base-url',f'http://127.0.0.1:{server.server_port}/v1'),
                          terminal={'HOME':str(root),'I_LANG':'en'})
        def verify_approvals(decisions):
            inbox = next(root.glob('data/workspaces/*/steering/*.json'))
            events = json.loads(inbox.read_text())['events']['rows']
            approvals = [event for event in events if event['kind'].startswith('approval_')]
            expected = [kind for decision in decisions for kind in ('approval_requested',decision)]
            assert [event['kind'] for event in approvals]==expected, approvals
            assert 'stale.txt' not in str(approvals) and 'fresh.txt' not in str(approvals)
            for idx in range(0,len(approvals),2):
                requested, resolved = approvals[idx:idx+2]
                assert requested['turn_id']==resolved['turn_id']
                assert requested['call_id'] and requested['call_id']==resolved['call_id']
            assert len({event['call_id'] for event in approvals})==len(decisions)
            assert [e['kind'] for e in events if e['call_id']=='old']==['tool_skipped']
            started = [e for e in events if e['kind']=='tool_started']
            if decisions[-1]=='approval_granted':
                assert len(started)==1 and started[0]['call_id']=='fresh'
                assert started[0]['tool_name']=='write' and started[0]['consumed']
                assert approvals[-1]['sequence'] < started[0]['sequence']
            else:
                assert not started
        try:
            console.send('original-task\r' if steer else '/goal original-task\r')
            console.wait(lambda: len(requests)==1,15)
            if wait_approval:
                release.set()
                console.wait(lambda: b'[y/N]' in console.data)
                if host_cancel:
                    host_command(root,'work.cancel')
                    inbox, = root.glob('data/workspaces/*/steering/*.json')
                    console.wait(lambda: not json.loads(inbox.read_text()).get('turn'),15)
                    events=json.loads(inbox.read_text())['events']['rows']
                    kinds=[e['kind'] for e in events]
                    assert kinds.count('cancellation_requested')==1 and 'approval_superseded' in kinds, kinds
                    assert 'tool_started' not in kinds and 'approval_granted' not in kinds
                    assert not (root/'stale.txt').exists() and len(requests)==1
                    console.send('/exit\r')
                    console.finish(1,'host cancellation')
                    return
                if steer:
                    console.send('/supplement more-info\r')
                    console.pump(.3)
                    assert len(requests)==1 and not (root/'stale.txt').exists()
            if steer:
                console.send('/steer use fresh.txt\r')
            else:
                console.send('/goal append-doc new-rule\r')
                console.wait(lambda: b'Appended v1' in console.data)
            release.set()
            console.wait(lambda: len(requests)>=2,20)
            history = requests[1]['messages']
            results = [m['content'] for m in history if m.get('tool_call_id')=='old']
            assert len(results)==1 and results[0].startswith('SKIPPED:')
            assert not (root/'stale.txt').exists()
            if wait_approval:
                assert b'Approval superseded' in console.data
            if steer:
                assert [row['content'] for row in history[-2:]] == ['more-info','use fresh.txt']
                console.wait(lambda: b'[y/N]' in console.data.split(b'Approval superseded')[-1])
                assert len(requests)==2 and not (root/'fresh.txt').exists()
                console.send('/deny\r' if deny else '/approve\r')
                console.wait(lambda: len(requests)==3 and console.finished(1),15)
                assert not (root/'stale.txt').exists()
                if deny:
                    assert not (root/'fresh.txt').exists()
                else:
                    assert (root/'fresh.txt').read_text()=='new version'
                verify_approvals(['approval_superseded','approval_denied' if deny else 'approval_granted'])
                console.send('/exit\r')
                console.finish(0,'superseded local approval')
                return
            assert 'through v1' in history[-1]['content'] and 'turn 2.' in history[-1]['content']
            goal = next(root.glob('data/workspaces/*/goals/revision.json'))
            assert json.loads(goal.read_text())['document_version']==1
            console.wait(lambda: b'missing committed update_goal' in console.data,15)
            assert len(requests)==2
            if wait_approval:
                verify_approvals(['approval_superseded'])
            console.send('/exit\r')
            console.finish(0,'revised goal')
            events = json.loads(next(root.glob('data/workspaces/*/steering/*.json')).read_text())['events']['rows']
            amendment, = [e for e in events if e['kind']=='goal_amended']
            assert amendment['goal_revision']==1 and amendment['goal_id']
            assert any(e['kind']=='goal_resumed' and e['turn_id']!=amendment['turn_id']
                       and e['goal_id']==amendment['goal_id'] and e['goal_revision']==1 for e in events)
        finally:
            release.set()
            console.close()
            server.shutdown()

def check_agent_controls(root, store, backend):
    env = dict(HOME=str(root), I_LANG='en')
    for kind in ('CONFIG','DATA','CACHE','RUNTIME'):
        env[f'I_{kind}_DIR'] = str(root/kind.lower())
    if 'LLVM_PROFILE_FILE' in os.environ:
        env['LLVM_PROFILE_FILE'] = os.environ['LLVM_PROFILE_FILE']
    def cli(*args, body=None):
        result = subprocess.run([BINARY,'--fleet',*args], cwd=root, env=env,
            input=json.dumps(body), text=True, capture_output=True, timeout=15)
        assert result.returncode==0, (args,result.stderr)
        return json.loads(result.stdout)
    cfg = root/'config'/'fleet.json'
    cfg.parent.mkdir(exist_ok=True)
    policy = dict(models={},min_quality=0,min_reliability=0,context_tokens=4096)
    policy['global'] = dict(collaboration=True,requests=12,concurrency=3)
    cfg.write_text(json.dumps(policy))
    sessions = store/'sessions'
    sessions.mkdir(exist_ok=True)
    (sessions/'crew.json').write_text(json.dumps(dict(version=1,workspace=str(root),
        message_runs=[[0,'60000000-0000-4000-8000-000000000001']],
        messages=[dict(role='user',content='private-parent-sentinel')],approval='untrusted')))
    tasks = [dict(id=i,op='agent',instruction=f'check-{i}') for i in range(1,5)]
    tasks[1]['depends_on'] = [1]
    plan = root/'work.json'
    plan.write_text(json.dumps(dict(version=1,parent='crew',budget=6,concurrency=3,tasks=tasks)))
    cli('init','team',plan)
    # Keep one real worker pipe open while the terminal edits only its branch.
    worker = subprocess.Popen([BINARY,'--fleet','stream','team','active'],cwd=root,env=env,
        stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    def frame():
        assert select.select([worker.stdout],[],[],10)[0], 'no worker frame'
        return json.loads(worker.stdout.readline())
    def start(session):
        console = Console(root,backend,session=session,terminal={'HOME':str(root), 'I_LANG':'en'},rows=44)
        console.screen.resize(150)
        fcntl.ioctl(console.slave,termios.TIOCSWINSZ,struct.pack('HHHH',44,150,0,0))
        return console
    def action(command, needle):
        pos = len(c.data)
        c.send('/agents '+command+'\r')
        c.wait(lambda: needle in c.data[pos:])
        if b'Enter / Esc close' in c.data[pos:]:
            c.send('\r')
    c = None
    try:
        dispatched = frame()
        assert dispatched['ticket']['id']==1
        c = start('outsider')
        action('inspect team 1',b'Agent unavailable')
        action('pause team 1 1',b'Agent unavailable')
        assert b'check-1' not in c.data and cli('status','team')['paused']==0
        c.send('/exit\r')
        c.finish(0)
        c.close()
        c = start('crew')
        action('inspect team',b'Fleet team')
        action('inspect team 1',b'check-1')
        action('pause team 1 1',b'"paused":true')
        action('steer team 1 1 preserve this amendment',b'"awaiting_receipt":true')
        action('cancel team 4 0',b'"action":"cancel"')
        other = cli('pull','team','independent')['ticket']
        assert other['id']==3
        cli('submit','team',body=dict(ticket=other,answer='independent-evidence'))
        action('fork team 3 1',b'/resume console-')
        fork, = sessions.glob('console-*.json')
        content = json.loads(fork.read_text())
        assert 'approval' not in content and 'private-parent-sentinel' not in fork.read_text()
        assert 'independent-evidence' in fork.read_text() and content['fork_origin']['agent']==3
        worker.stdin.write(json.dumps(dict(ticket=dispatched['ticket'],answer='obsolete'))+'\n')
        worker.stdin.flush()
        assert frame()['received']==1 and worker.wait(timeout=10)==0
        c.send('/exit\r')
        c.finish(0)
        c.close()
        c = start('crew')
        action('resume team 1 1',b'"paused":false')
        current = cli('pull','team','new')
        assert current['instruction'].count('preserve this amendment')==1
        assert current['ticket']['epoch']==2 and current['previous_answer'] is None
        action('cancel team 1 1',b'Agent unavailable')
        assert not cli('pull','team','unexpected')
        cli('submit','team',body=dict(ticket=current['ticket'],answer='new answer'))
        action('inspect team 1',b'new answer')
        assert b'obsolete' not in c.data
        c.send('/exit\r')
        c.finish(0)
        assert not (root/'dispatched').exists()
    finally:
        if c: c.close()
        if worker.poll() is None:
            worker.kill()
            worker.wait()

if sys.argv[2:]==['--fleet-goal-only']:
    import hashlib
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        scripts = Path(__file__).resolve().parent
        docs = scripts.parent / 'docs'
        if not docs.is_dir():
            docs = Path.cwd() / 'docs'
        plan = 'docs/fleet-autonomy.verify.json'
        (root/'docs').mkdir()
        shutil.copyfile(docs/Path(plan).name, root/plan)
        (root/'scripts').mkdir()
        for name in json.loads((root/plan).read_text())['pinned_files']:
            if name != 'scripts/' + Path(name).name or Path(name).name in ('', '.', '..'):
                raise ValueError('invalid Fleet fixture path')
            shutil.copyfile(scripts/Path(name).name, root/name)
        line, = [s for s in (docs/'fleet-autonomy.goal.md').read_text().splitlines()
                 if s.startswith('/goal verify ')]
        assert line.startswith(f'/goal verify {plan} ')
        backend = root/'unexpected-worker'
        backend.write_text('#!/bin/sh\ntouch "$UI_TEST_ROOT/dispatched"\nexit 1\n')
        backend.chmod(0o700)
        console = Console(root, backend, session='fleet', terminal={'HOME':str(root), 'I_LANG':'en'})
        try:
            console.send(line.replace('/goal verify ', '/goal --paused verify ', 1)+'\r')
            console.wait(lambda: any(root.glob('data/workspaces/*/goals/fleet.json')))
            path, = root.glob('data/workspaces/*/goals/fleet.json')
            saved = json.loads(path.read_text())
            assert saved['objective']==line.split(' ',3)[3]
            assert saved['verification']['digest']==hashlib.sha256((root/plan).read_bytes()).hexdigest()
            assert saved.get('instance_id'), 'a recreated goal needs an independent identity'
            sidecar = path.parent.parent/'sessions'/'fleet.json.agent-mode'
            console.send('/agent\r')
            console.wait(lambda: b'Session agent mode: auto' in console.data)
            console.send('/agent solo\r')
            console.wait(lambda: b'Session agent mode: solo' in console.data)
            assert json.loads(sidecar.read_text()) == {'agent_mode':'solo'}
            console.send('/agent auto\r')
            console.wait(lambda: not sidecar.exists())
            console.send('/agents\r')
            console.wait(lambda: b'No matching recent agents' in console.data)
            console.send('/events fleet\r')
            console.wait(lambda: b'No recent events' in console.data)
            (root/'scripts/verify_fleet.mjs').write_text('process.exit(0)')
            console.send('/goal resume\r')
            console.wait(lambda: b'pinned verifier changed' in console.data)
            console.send('/exit\r')
            console.finish(0, 'isolated Fleet goal')
            assert json.loads(path.read_text())==saved and not (root/'dispatched').exists()
        finally:
            console.close()
        check_agent_controls(root, path.parent.parent, backend)
    print('PASS: paused Fleet goal pins the unified plan; local inspection does not dispatch')
    sys.exit(0)

if sys.argv[2:]==['--goal-revision-only']:
    check_goal_revision()
    print('PASS: goal revision preempts stale tools and replans')
    sys.exit(0)

if sys.argv[2:]==['--host-protocol-only']:
    check_async_questions(kind='decision',host=True)
    check_goal_revision(wait_approval=True,host_cancel=True)
    print('PASS: host answer reaches worker once, cancellation fences write, verified read survives restart')
    sys.exit(0)

if sys.argv[2:]==['--approval-revision-only']:
    check_goal_revision(wait_approval=True, steer=True)
    check_goal_revision(wait_approval=True, steer=True, deny=True)
    check_goal_revision(wait_approval=True)
    print('PASS: steering and goal amendments supersede stale local approvals')
    sys.exit(0)

def check_running_clock():
    with tempfile.TemporaryDirectory(prefix='i-clock-') as tmp:
        root=Path(tmp).resolve()
        backend=root/'backend'
        backend.write_text(r"""#!/usr/bin/env python3
import json,os,sys,time,pathlib
root=pathlib.Path(os.environ['UI_TEST_ROOT'])
def emit(event):
    sys.stderr.write('\x1e'+os.environ['I_APPROVAL_TOKEN']+':'+event+'\x1e');sys.stderr.flush()
for item in [dict(type='step',step=23),dict(type='tool',id='one',name='shell',arguments='{}')]:
    emit('tool-view:'+json.dumps(item))
emit('shell:540');emit('shell-quiet')
for i in range(250):
    if (root/'resume').exists():break
    time.sleep(.05)
print('offline reply')
""")
        backend.chmod(0o700)
        c=Console(root,backend,quota_fixture=True)
        try:
            c.send('clock\r')
            c.wait(lambda:re.search(r'\[⏳ \d+:\d+/09:00 · #1 shell · Esc ×2\]',c.data.decode(errors='ignore')))
            assert '· 步骤 23'.encode() not in c.data
            (root/'resume').touch();c.wait(lambda:c.finished(1))
            c.send('/exit\r');c.finish(0)
        finally:c.close()

check_running_clock()

def check_notebook():
    with tempfile.TemporaryDirectory(prefix='i-notes-') as tmp:
        root=Path(tmp).resolve()
        backend=root/'backend'
        backend.write_text('''#!/usr/bin/env python3
import json,os,sys,time,pathlib
root=pathlib.Path(os.environ['UI_TEST_ROOT'])
'''+SAVE_ADMISSION+'''
save_admission()
with (root/'calls.jsonl').open('a') as out: print(json.dumps(sys.argv[-1]),file=out)
if sys.argv[-1]=='focus':
    for i in range(300):
        if (root/'resume').exists():break
        time.sleep(.05)
print('offline reply')
''')
        backend.chmod(0o700)
        c=Console(root,backend,session='focus',quota_fixture=True)
        try:
            c.wait(lambda:'Ctrl+P 打开笔记'.encode() in c.data,2)
            c.send('空闲草稿');c.send(b'\x10');c.wait(lambda:'加入笔记（仅文字）'.encode() in c.data,2)
            c.send(b'\x1b[6~\r');c.wait(lambda:'Enter 保存'.encode() in c.data,2)
            c.send('\r');c.send(b'\x1b');assert c.screen.line().endswith('空闲草稿')
            c.send(b'\x15');c.send(b'\x10');c.send(b'\x04\x04');c.send(b'\x1b')
            c.send('focus');c.wait(lambda:'Ctrl+P 完善提示词'.encode() in c.data,2)
            start=len(c.data);c.send('\r');c.wait(lambda:c.records()==['focus'])
            c.wait(lambda:'Ctrl+P 打开笔记'.encode() in c.data[start:],2)
            start=len(c.data);c.send('临时想法');c.wait(lambda:'Ctrl+P 完善提示词'.encode() in c.data[start:],2)
            c.send(b'\x10');c.wait(lambda:'加入笔记（仅文字）'.encode() in c.data[start:],2)
            assert c.records()==['focus'] and 'Enter 保存'.encode() not in c.data[start:]
            c.send(b'\x1b[6~\r');c.wait(lambda:'Enter 保存'.encode() in c.data[start:],2)
            c.send('！\r');c.send(b'\x1b');assert c.screen.line().endswith('临时想法')
            c.send(b'\x15');c.send(b'\x10');c.send(b'\x04\x04')
            c.send('灵感一\r');c.send('第二条\r');c.send(b'\t')
            c.wait(lambda:c.screen.line().endswith('第二条'))
            assert not c.finished(1) and c.records()==['focus']
            c.send(b'\x15');c.wait(lambda:c.screen.line()=='>');c.send(b'\x10')
            path=next(root.glob('data/workspaces/*/notes.json'))
            assert json.loads(path.read_text())==['第二条','灵感一'] and c.records()==['focus']
            assert path.stat().st_mode & 0o077==0
            c.send(b'\x1b[C');c.send('跨项目\r')
            c.wait(lambda:'全局笔记'.encode() in c.data)
            assert json.loads((root/'data/notes.json').read_text())==['跨项目']
            (root/'resume').touch();c.wait(lambda:c.finished(1))
            c.send(b'\x1b');c.send('/exit\r');c.finish(0)
        finally:c.close()
        c=Console(root,backend,session='later',auto_screen=True)
        try:
            c.send(b'\x10');c.wait(lambda:'灵感一'.encode() in c.data)
            c.send(b'\x1b[D');c.wait(lambda:'跨项目'.encode() in c.data)
            c.send(b'\x04\x04');assert json.loads((root/'data/notes.json').read_text())==[]
            c.send(b'\x1b[C');c.send(b'\x1b[B\r');c.send('！\r');c.send(b'\t')
            c.wait(lambda:c.screen.line().endswith('灵感一！'))
            assert c.records()==['focus']
            c.send('\r');c.wait(lambda:c.finished(1))
            assert c.records()==['focus','灵感一！'],c.records()
            exported=root/'ideas.json'
            c.send(b'\x10');c.send(b'\x10');c.send('e');c.send(str(exported)+'\r')
            c.wait(exported.exists,2);assert json.loads(exported.read_text())==['灵感一！','第二条']
            c.send(b'\x1b[C');c.send(b'\x10');c.send('i');c.send(str(exported)+'\r')
            c.wait(lambda:json.loads((root/'data/notes.json').read_text())==['灵感一！','第二条'])
            c.send(b'\x10m');c.send(b'\x1b[B');c.send(b'\x10m');c.send(b'\x10g')
            c.wait(lambda:b'/goal --paused' in c.data)
            assert not list(root.glob('data/workspaces/*/goals/later.json'))
            c.send('\r');c.wait(lambda:bool(list(root.glob('data/workspaces/*/goals/later.json'))))
            goal=json.loads(next(root.glob('data/workspaces/*/goals/later.json')).read_text())
            assert [t.get('depends_on',[]) for t in goal['checklist']]==[[],[1]] and goal['latest']['status']=='paused'
            c.send('/goal test-for 1 cargo test\r');c.wait(lambda:b'Test pinned' in c.data)
            persisted=json.loads(next(root.glob('data/workspaces/*/goals/later.json')).read_text())
            assert persisted['continuous']['task_tests']=={'1':'cargo test'}
            assert goal['objective'].endswith('["灵感一！","第二条"]'),goal
            assert c.records()==['focus','灵感一！']
            c.send('/goal append-doc \x1b[200~'+'\n'.join('item-%02d'%i for i in range(22))+'\x1b[201~\r')
            c.wait(lambda:b'Appended v' in c.data,2)
            snapshot=next(root.glob('data/workspaces/*/goals/later.json')).read_bytes()
            c.send('/goal requirements\r')
            for page,col,item in [(1,15,'item-19'),(2,7,'item-09')]:
                label=f'< 上页 | 下页 >  {page}/3'
                c.wait(lambda:any(label in ''.join(line) for line in c.screen.lines),2)
                row=next(i for i,line in enumerate(c.screen.lines,1) if label in ''.join(line))
                start=len(c.data);c.send(f'\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m')
                if b'\x1b[6n' in c.data[start:]:c.send(f'\x1b[{c.screen.y+1};{col}R')
                c.wait(lambda:item.encode() in c.data[start:],2)
            for key,page in [('C',2),('C',3),('D',2)]:
                start=len(c.data);c.send(f'\x1b[{key}')
                c.wait(lambda:f'< 上页 | 下页 >  {page}/3'.encode() in c.data[start:],2)
            assert snapshot==next(root.glob('data/workspaces/*/goals/later.json')).read_bytes()
            assert c.records()==['focus','灵感一！']
            c.send(b'\x1b')
            # The normal session picker must still map clicks by row, not page half.
            c.send('/resume\r')
            c.wait(lambda:any('2. focus' in ''.join(line) for line in c.screen.lines),2)
            row=next(i for i,line in enumerate(c.screen.lines,1) if '2. focus' in ''.join(line))
            start=len(c.data);c.send(f'\x1b[<0;4;{row}M\x1b[<0;4;{row}m')
            if b'\x1b[6n' in c.data[start:]:c.send(f'\x1b[{c.screen.y+1};4R')
            c.wait(lambda:b'focus' in c.data[start:],2)
            assert c.records()==['focus','灵感一！']
            c.send('/exit\r');c.finish(0)
        finally:c.close()

def check_goal_history_bar():
    with tempfile.TemporaryDirectory(prefix='i-history-bar-') as tmp:
        root=Path(tmp).resolve()
        c=Console(root,'/usr/bin/false',session='pages',terminal={'I_FIXED_COMPOSER':'1'})
        try:
            c.send('/goal --paused sample\r')
            c.send('/goal append short\r')
            for i in range(1,12):
                start=len(c.data);c.send(f'/goal append-doc change-{i}\r')
                c.wait(lambda:f'Appended v{i}'.encode() in c.data[start:],2)
            path=next(root.glob('data/workspaces/*/goals/pages.json'));saved=path.read_bytes()
            start=len(c.data);c.send('/goal history\r')
            c.wait(lambda:'< 上页 | 下页 >  1/2'.encode() in c.data[start:],2)
            # Narrow fixed composers paint only the last few wrapped rows.
            assert 'v9 ·'.encode() in c.data[start:] and 'v10 ·'.encode() not in c.data[start:]
            c.send(b'\x1b[D');start=len(c.data);c.send(b'\x1b[C')
            c.wait(lambda:'< 上页 | 下页 >  2/2'.encode() in c.data[start:],2)
            assert 'v11 ·'.encode() in c.data[start:]
            c.send(b'\x1b[C');start=len(c.data);c.send(b'\x1b[D')
            c.wait(lambda:'< 上页 | 下页 >  1/2'.encode() in c.data[start:],2)
            c.send(b'\x1b');start=len(c.data);c.send('/goal history --json\r')
            c.wait(lambda:b'"next": 9' in c.data[start:],2)
            assert path.read_bytes()==saved and not c.records()
            c.send('/exit\r');c.finish(0)
        finally:c.close()

def check_goal_steering_restart(fixed=False, narrow=False):
    # Only the offline worker fabricates committed input. All goal checkpoints,
    # document versions and resume decisions come from the actual console.
    with tempfile.TemporaryDirectory(prefix='i-steering-') as tmp:
        root=Path(tmp).resolve()
        backend=root/'backend'
        backend.write_text(r'''#!/usr/bin/env python3
import json,os,sys
from pathlib import Path
root=Path(os.environ['UI_TEST_ROOT'])
calls=root/'calls.jsonl'
task=sys.argv[-1]
with calls.open('a') as f: print(json.dumps(task),file=f)
n=len(calls.read_text().splitlines())
path=next(root.glob('data/workspaces/*/sessions/steer.json'))
rows=[dict(role='user',content=task)]
items=([f'inline-{i}' for i in range(128)] if n==1 else
       [f'document-{i}' for i in range(20)]+['末尾禁止外发'] if n==2 else [])
for i,item in enumerate(items):
    rows.append(dict(role='user',content=item,_steering_id=f'{n}-{i}',_i_local_input=True))
rows.append(dict(role='assistant',content='offline stop'))
previous=json.loads(path.read_text()).get('messages',[])
path.write_text(json.dumps(dict(version=1,workspace=str(root),messages=previous+rows)))
print('STEER_STOP',n,flush=True)
''')
        backend.chmod(0o700)
        def start():
            c=Console(root,backend,session='steer',terminal={'HOME':str(root),'I_FIXED_COMPOSER':str(int(fixed))})
            if fixed and not narrow:
                c.screen=Screen(112,32)
                fcntl.ioctl(c.slave,termios.TIOCSWINSZ,struct.pack('HHHH',32,112,0,0))
                os.kill(c.child.pid,signal.SIGWINCH)
                c.pump(.2)
            if c.records(): c.send(b'\x1b')  # dismiss the automatic resume menu
            return c
        c=start()
        try:
            c.send('/goal --paused original\r')
            c.wait(lambda:'目标已保存，尚未启动'.encode() in c.data)
            c.send('/goal append-doc baseline\r')
            c.wait(lambda:b'Appended v1' in c.data)
            path=next(root.glob('data/workspaces/*/goals/steer.json'))
            def goal(): return json.loads(path.read_text())
            c.send('/goal resume\r')
            c.wait(lambda:len(goal().get('constraints',[]))==128)
            db=path.with_suffix('.requirements-'+goal()['documents']+'.sqlite')
            baseline=db.read_bytes()
            c.send('/goal resume\r')
            c.wait(lambda:goal().get('document_version')==2)
            assert goal()['continuous']['instruction_anchor'][0]==2
            assert len(c.records())==2 and 'inline-127' in c.records()[1]
            c.send('/exit\r');c.finish(0)
        finally:c.close()
        checkpoint=path.read_bytes()
        current=db.read_bytes()
        db.write_bytes(baseline)
        c=start()
        try:
            c.send('/goal resume\r')
            c.wait(lambda:b'saved local instructions' in c.data and b'missing or changed' in c.data)
            c.send('/exit\r');c.finish(0)
            assert path.read_bytes()==checkpoint and len(c.records())==2
        finally:c.close()
        db.write_bytes(current)
        c=start()
        try:
            c.send('/goal review instructions 120\r')
            if narrow:
                for _ in range(6): c.send(b'\x1b[<64;2;1M')
                for _ in range(6): c.send(b'\x1b[<65;2;1M')
            c.wait(lambda:b'inline-127' in c.data and b'also_review_documents' in c.data)
            offset=len(c.data)
            c.send('/goal requirements --json 20\r')
            if narrow:
                for _ in range(10): c.send(b'\x1b[<64;2;1M')
                for _ in range(10): c.send(b'\x1b[<65;2;1M')
            c.wait(lambda:'末尾禁止外发'.encode() in c.data[offset:])
            assert path.read_bytes()==checkpoint and len(c.records())==2
            c.send('/goal resume\r')
            c.wait(lambda:b'STEER_STOP 3' in c.data)
            c.send('/exit\r');c.finish(0)
            assert len(c.records())==3 and 'through v2' in c.records()[2]
            assert 'Local instructions continue' in c.records()[2]
            assert goal()['document_version']==2 and len(goal()['constraints'])==128
        finally:c.close()

if sys.argv[2:]==['--goal-scale-only']:
    import hashlib, sqlite3
    with tempfile.TemporaryDirectory() as tmp:
        root=Path(tmp).resolve()
        backend=root/'offline'
        backend.write_text('#!/bin/sh\necho called >>"$UI_TEST_ROOT/count"\necho OFFLINE_ONLY\n')
        backend.chmod(0o700)
        c=Console(root,backend,session='scale')
        try:
            c.send('/goal --paused original\r')
            c.send('/goal append-doc first\r')
            c.wait(lambda:b'Appended v1' in c.data)
            c.send('/goal evidence 1 done first-checked\r')
            c.wait(lambda:b'recorded #1 done' in c.data)
            c.send('/goal append-doc second\r')
            c.wait(lambda:b'Appended v2' in c.data)
            path=next(root.glob('data/workspaces/*/goals/scale.json'))
            checkpoint=path.read_bytes()
            db=sqlite3.connect(next(path.parent.glob('scale.requirements-*.sqlite')))
            swap="UPDATE requirements SET version=3-version, body=CASE version WHEN 1 THEN 'second' ELSE 'first' END WHERE version<=2"
            with db: db.execute(swap)
            start=len(c.data);c.send('/goal resume\r')
            c.wait(lambda:b'numbering damaged' in c.data[start:])
            assert path.read_bytes()==checkpoint and not (root/'count').exists()
            with db:
                db.execute(swap)
                text='row\n'*99998
                layout=hashlib.sha256(struct.pack('>q',3))
                for entry in range(3,100001): layout.update(struct.pack('>qQ',entry,4))
                db.execute('INSERT INTO versions(digest,body,layout) VALUES(?,?,?)',(hashlib.sha256(text.encode()).hexdigest(),text,layout.hexdigest()))
                db.executemany('INSERT INTO requirements(version,body) VALUES(3,?)',(('row\n',) for _ in range(99998)))
                db.execute("UPDATE requirements SET body=CASE id WHEN 99999 THEN 'row' ELSE char(10)||'row'||char(10) END WHERE id>=99999")
            start=len(c.data);c.send('/goal resume\r')
            c.wait(lambda:b'boundaries damaged' in c.data[start:])
            assert path.read_bytes()==checkpoint and not (root/'count').exists()
            with db: db.execute("UPDATE requirements SET body='row'||char(10) WHERE id>=99999")
            db.close()
            t=time.monotonic();c.send('/goal resume\r');c.wait(lambda:b'OFFLINE_ONLY' in c.data)
            elapsed=time.monotonic()-t
            c.send('/exit\r');c.finish(0)
            assert json.loads(path.read_text())['document_version']==3
            assert (root/'count').read_text()=='called\n'
            print('PASS: rejected swap and boundary shift, unchanged checkpoint, 0 calls; repaired 100000 rows, v3, 1 mock call, observed %.3fs'%elapsed)
        finally:c.close()
    sys.exit(0)

if sys.argv[2:]==['--steering-only']:
    check_goal_steering_restart()
    check_goal_steering_restart(fixed=True)
    check_goal_steering_restart(fixed=True,narrow=True)
    print('PASS: offline steering restart (scrolling and fixed)');sys.exit(0)

if sys.argv[2:]==['--history-bar-only']:
    check_goal_history_bar();print('PASS: offline history bar');sys.exit(0)

if sys.argv[2:]==['--notebook-only']:
    check_notebook();print('PASS: offline notebook');sys.exit(0)

def check_long_promoted_goal():
    with tempfile.TemporaryDirectory(prefix='i-long-promote-') as tmp:
        root=Path(tmp).resolve()
        backend=root/'backend'
        backend.write_text("""#!/usr/bin/env python3
import json,os,sys
with open(os.path.join(os.environ['UI_TEST_ROOT'],'calls.jsonl'),'a') as out:
    print(json.dumps(sys.argv[-1]),file=out)
print('offline reply')
""")
        backend.chmod(0o700)
        c=Console(root,backend,session='promoted')
        try:
            text='verify missing.json '+'检查原始目标。'*500+'last-promoted-condition'
            c.send('\x1b[200~把'+text+'转为 /goal\x1b[201~\r')
            # The fake backend deliberately exits without committing a checkpoint.
            c.wait(lambda:b'goal paused: no checkpoint' in c.data and b'state=idle:app=i' in c.data)
            calls=c.records()
            assert len(calls)==1 and 'through v1' in calls[0] and 'last-promoted-condition' not in calls[0]
            path=next(root.glob('data/workspaces/*/goals/promoted.json'))
            saved=path.read_bytes()
            assert json.loads(saved)['document_version']==1
            c.data.clear()
            c.send('/goal requirements\r')
            c.wait(lambda:b'last-promoted-condition' in c.data)
            assert path.read_bytes()==saved and c.records()==calls
            c.send('/exit\r')
            c.finish(0,'promoted document')
        finally: c.close()

def check_long_initial_goal():
    with tempfile.TemporaryDirectory(prefix='i-long-initial-') as tmp:
        root=Path(tmp).resolve()
        backend=root/'backend'
        backend.write_text('#!/bin/sh\necho 1 >> "$UI_TEST_ROOT/calls.jsonl"\nexit 1\n')
        backend.chmod(0o700)
        text='检查原始目标。'*500+'last-condition'
        for restart in (False,True):
            c=Console(root,backend,session='initial')
            try:
                if not restart:
                    c.send('\x1b[200~/goal --paused budget 3 12000 - '+text+'\x1b[201~\r')
                    c.wait(lambda:'目标已保存，尚未启动'.encode() in c.data)
                    path=next(root.glob('data/workspaces/*/goals/initial.json'))
                    saved=path.read_bytes()
                    goal=json.loads(saved)
                    assert goal['document_version']==1 and goal['budget']['requests']==3
                    assert len(saved)<8192 and b'last-condition' not in saved
                c.send('/goal requirements\r')
                c.wait(lambda:b'last-condition' in c.data)
                assert path.read_bytes()==saved and not c.records()
                c.send('/exit\r')
                c.finish(0,'initial document')
            finally: c.close()

def check_plan_split():
    with tempfile.TemporaryDirectory(prefix='i-split-') as tmp:
        root=Path(tmp).resolve()
        backend=root/'backend'
        backend.write_text('#!/bin/sh\necho 1 >> "$UI_TEST_ROOT/calls.jsonl"\nexit 1\n')
        backend.chmod(0o700)
        console=Console(root,backend,session='split')
        try:
            console.send('/model fleet\r')
            console.wait(lambda:b'fleet.json not configured' in console.data)
            cfg=root/'config'/'fleet.json'
            assert not cfg.exists() and not console.records()
            cfg.parent.mkdir(exist_ok=True)
            cfg.write_text(json.dumps(dict(global_placeholder={}, models={'a'*64:'private-model'})))
            console.send('/model fleet\r')
            console.wait(lambda:b'fleet configuration unavailable' in console.data)
            cfg.write_text(json.dumps({'global':dict(routing=True,evaluation=True,collaboration=False,
                requests=12,concurrency=2,micros=6000,eval_requests=7,strategy='quality'),
                'workspaces':{str(root):dict(evaluation=False,requests=4,min_quality=60)},
                'models':{'a'*64:'private-model'},'min_quality':40,'min_reliability':30,'context_tokens':1500}))
            console.data.clear()
            console.send('/model fleet\r')
            console.wait(lambda:b'eval requests 7' in console.data)
            assert b'routing on' in console.data and b'evaluation off' in console.data and b'collaboration off' in console.data
            assert b'Quality' in console.data and b'quality >= 60' in console.data and b'requests 4 ' in console.data
            assert b'private-model' not in console.data and b'a'*64 not in console.data and not console.records()
            policy=json.loads(cfg.read_text())
            policy['global']['strategy']='manual'
            policy['workspaces'][str(root)]['strategy']='local'
            cfg.write_text(json.dumps(policy))
            console.data.clear()
            console.send('/model fleet\r')
            console.wait(lambda:b'eval requests 7' in console.data)
            assert b'Manual' in console.data and b'local only on' in console.data and not console.records()
            console.send('/goal --paused local-only\r')
            console.wait(lambda:bool(list(root.glob('data/workspaces/*/goals/split.json'))))
            path=next(root.glob('data/workspaces/*/goals/split.json'))
            old=path.read_bytes()
            console.send('/goal append-doc local-plan\r')
            console.wait(lambda:b'Appended v1' in console.data)
            console.send('/goal plan 1 2 0 offline-check\r')
            console.wait(lambda:b'planned #1' in console.data)
            console.send('/goal plan split 0\r')
            token=lambda:re.search(rb'"confirm":"([0-9a-f]{64})"',console.data)
            console.wait(token)
            confirm=token()[1].decode()
            assert path.read_bytes()==old
            console.send('/goal plan split 0 '+confirm+'\r')
            console.wait(lambda:b'"added":2' in console.data)
            tasks=json.loads(path.read_bytes())['checklist']
            assert [t['requirement_id'] for t in tasks]==[1,1]
            assert tasks[1]['depends_on']==[1] and all(t['status']=='todo' for t in tasks)
            # A later high-priority amendment outranks an older runnable task.
            console.data.clear()
            console.send('/goal append-doc urgent\r')
            console.wait(lambda:b'Appended v2' in console.data)
            console.send('/goal plan 2 0 0 urgent-check\r')
            console.wait(lambda:b'planned #2' in console.data)
            console.send('/goal plan split 0\r')
            console.wait(token)
            console.send('/goal plan split 0 '+token()[1].decode()+'\r')
            console.wait(lambda:b'"added":2' in console.data)
            saved=path.read_bytes()
            def check_queue(pattern):
                console.data.clear()
                console.send('/goal progress\r')
                console.wait(lambda:re.search(rb'"ready_task_ids":\s*\[\s*'+pattern+rb'\s*\]',console.data))
                assert path.read_bytes()==saved
            check_queue(rb'3,\s*1')
            console.send('/goal evidence 2 blocked unavailable\r')
            console.wait(lambda:b'recorded #2 blocked' in console.data)
            check_queue(rb'1')
            # A reported failure is data, never a request to execute its text.
            console.send('/goal append-doc repair\r')
            console.wait(lambda:b'Appended v3' in console.data)
            console.send('/goal plan 3 0 0 offline-check\r')
            console.wait(lambda:b'planned #3' in console.data)
            report=dict(test='not-an-executable',result='fail',location='fixture',note='failed')
            console.send('/goal evidence report 3 in_progress '+json.dumps(report)+'\r')
            console.wait(lambda:b'recorded #3 in_progress' in console.data)
            console.data.clear()
            console.send('/goal review 2\r')
            console.wait(lambda:b'"page_ready_ids"' in console.data)
            assert re.search(rb'"failure_report":\s*\{[^}]*"source":\s*"manual"',console.data)
            console.data.clear()
            console.send('/goal plan split 0\r')
            console.wait(token)
            assert path.read_bytes()==saved and b'not-an-executable' not in console.data
            console.send('/goal plan split 0 '+token()[1].decode()+'\r')
            console.wait(lambda:b'"added":2' in console.data)
            saved=path.read_bytes()
            tasks=json.loads(saved)['checklist']
            assert [t['failure_seq'] for t in tasks[4:]]==[2,2]
            assert tasks[5]['depends_on']==[5]
            check_queue(rb'5,\s*1')
            console.data.clear()
            console.send('/goal append-doc 共用。按以下阶段：①注册；②评估。③路由\r')
            console.wait(lambda:b'Appended v4' in console.data and b'3 entries' in console.data)
            console.send('/goal plan 6 0 4,5 offline-routing\r')
            console.wait(lambda:b'planned #6' in console.data)
            console.send('/goal evidence 6 done premature\r')
            console.wait(lambda:b'finish prerequisite first' in console.data)
            assert path.read_bytes()==saved
            console.data.clear()
            console.send('/goal append-doc ①a；②b；③urgent-late\r')
            console.wait(lambda:b'Appended v5' in console.data)
            console.send('/goal plan 9 0 0 late-check\r')
            console.wait(lambda:b'planned #9' in console.data)
            console.data.clear()
            console.send('/goal review p0 8\r')
            console.wait(lambda:b'"page_ready_ids"' in console.data and b'late-check' in console.data)
            assert re.search(rb'"page_ready_ids":\s*\[\s*9\s*\]',console.data)
            assert b'urgent-late' in console.data and path.read_bytes()==saved
            console.data.clear()
            console.send('/goal plan split seek 0\r')
            console.wait(token)
            assert b'"scanned_pages":2' in console.data and b'"split_after":8' in console.data
            assert b'"requirements":[9]' in console.data and path.read_bytes()==saved
            console.data.clear()
            console.send('/goal plan split p0 0\r')
            console.wait(token)
            assert b'"requirements":[9]' in console.data and path.read_bytes()==saved
            console.send('/goal plan split p0 0 '+token()[1].decode()+'\r')
            console.wait(lambda:b'"added":2' in console.data)
            tasks=json.loads(path.read_bytes())['checklist']
            assert [t['requirement_id'] for t in tasks[-2:]]==[9,9]
            saved=path.read_bytes()
            console.data.clear()
            console.send('/goal plan chain 7 8 1 0\r')
            console.wait(token)
            assert path.read_bytes()==saved
            console.send('/goal plan chain 7 8 1 0 '+token()[1].decode()+'\r')
            console.wait(lambda:b'planned #7..#8' in console.data)
            console.data.clear()
            console.send('/goal plan split p1 0\r')
            console.wait(token)
            assert b'"requirements":[7]' in console.data and path.read_bytes()==saved
            assert b'"8":[7]' in console.data and b'"skipped":' in console.data
            console.data.clear()
            console.send('/goal append-doc ①left；②right；③merge\r')
            console.wait(lambda:b'Appended v6' in console.data)
            console.send('/goal plan parallel 10 11 2 0\r')
            console.wait(token)
            console.send('/goal plan parallel 10 11 2 0 '+token()[1].decode()+'\r')
            console.wait(lambda:b'planned #10..#11' in console.data)
            console.send('/goal plan 12 2 10,11 merged\r')
            console.wait(lambda:b'planned #12' in console.data)
            console.data.clear()
            console.send('/goal plan split p2 0\r')
            console.wait(token)
            assert b'"requirements":[10,11]' in console.data and path.read_bytes()==saved
            # A second batch requires both parallel results, as shown on the review page.
            console.data.clear()
            console.send('/goal append-doc ①audit；②publish\r')
            console.wait(lambda:b'Appended v7' in console.data)
            console.send('/goal plan chain 13 14 3 10,11\r')
            console.wait(token)
            confirmation=token()[1].decode()
            assert b'"extra_dependencies":[11]' in console.data
            console.send('/goal plan chain 13 14 3 10 '+confirmation+'\r')
            console.wait(lambda:b'plan changed; preview again' in console.data)
            console.send('/goal plan chain 13 14 3 10,11 '+confirmation+'\r')
            console.wait(lambda:b'planned #13..#14' in console.data)
            console.send('/goal evidence 10 done verified\r')
            console.wait(lambda:b'recorded #10 done' in console.data)
            console.data.clear()
            console.send('/goal review 12\r')
            console.wait(lambda:re.search(rb'"waiting_on_requirements":\s*\[\s*11\s*\]',console.data))
            console.send('/goal evidence 13 done premature\r')
            console.wait(lambda:b'finish prerequisite first' in console.data)
            console.send('/goal evidence 11 done verified\r')
            console.wait(lambda:b'recorded #11 done' in console.data)
            console.data.clear()
            console.send('/goal plan split p3 12\r')
            console.wait(token)
            assert b'"requirements":[13]' in console.data and path.read_bytes()==saved
            console.data.clear()
            console.send('/goal append-doc ①left；②right；③merge\r')
            console.wait(lambda:b'Already appended v6' in console.data)
            console.send('/goal append-doc ①design；②audit；③combine\r')
            console.wait(lambda:b'Appended v8' in console.data)
            console.send('/goal plan join 15 17 2 0\r')
            console.wait(token)
            assert b'"extra_dependencies":[16]' in console.data
            console.send('/goal plan join 15 17 2 0 '+token()[1].decode()+'\r')
            console.wait(lambda:b'planned #15..#17' in console.data)
            console.data.clear()
            console.send('/goal plan split p2 14\r')
            console.wait(token)
            assert b'"requirements":[15,16]' in console.data and b'"17":[15,16]' in console.data
            console.data.clear()
            console.send('/goal append-doc After 15,16: verify both\r')
            console.wait(lambda:b'Appended v9' in console.data)
            console.send('/goal plan graph 18 18 0\r')
            console.wait(token)
            assert b'"extra_dependencies":[16]' in console.data
            console.send('/goal plan graph 18 18 0 '+token()[1].decode()+'\r')
            console.wait(lambda:b'planned #18..#18' in console.data)
            console.data.clear()
            console.send('/goal plan split p0 17\r')
            console.wait(lambda:b'"18":[15,16]' in console.data)
            import sqlite3
            from contextlib import closing
            console.send('/goal plan priority 18 0 2\r')
            console.wait(lambda:b'priority #18: 0 -> 2' in console.data)
            with closing(sqlite3.connect(next(path.parent.glob('*.requirements-*.sqlite')))) as db:
                db.execute('CREATE TRIGGER skip_log BEFORE INSERT ON priority_log BEGIN SELECT RAISE(IGNORE); END')
                console.send('/goal plan priority 18 2 3\r')
                console.wait(lambda:b'priority log not written' in console.data)
                assert db.execute('SELECT priority FROM plans WHERE entry=18').fetchone()==(2,)
                assert db.execute('SELECT entry,prior,priority FROM priority_log').fetchall()==[(18,0,2)]
            console.data.clear()
            console.send('/goal plan changes 0\r')
            console.wait(lambda:b'"entry":18' in console.data and b'"to":2' in console.data)
            console.send('/goal plan split p2 17\r')
            console.wait(lambda:b'"18":[15,16]' in console.data)
            console.data.clear()
            console.send('/goal plan require 18 12,13\r')
            console.wait(lambda:b'added prerequisites #18: 12,13' in console.data)
            with closing(sqlite3.connect(next(path.parent.glob('*.requirements-*.sqlite')))) as db:
                db.execute('CREATE TRIGGER skip_edge BEFORE INSERT ON dependency_log BEGIN SELECT RAISE(IGNORE); END')
                console.send('/goal plan require 18 14\r')
                console.wait(lambda:b'dependency log not written' in console.data)
                assert db.execute('SELECT dep FROM extra_dependencies WHERE entry=18 ORDER BY dep').fetchall()==[(12,),(13,),(16,)]
                assert db.execute('SELECT entry,added FROM dependency_log').fetchall()==[(18,'[12,13]')]
            console.data.clear()
            console.send('/goal plan dependencies 0\r')
            console.wait(lambda:b'"added":[12,13]' in console.data and b'"entry":18' in console.data)
            console.data.clear()
            console.send('/goal plan downstream 16 17\r')
            console.wait(lambda:b'"downstream_of":16' in console.data and b'"id":18' in console.data)
            assert b'"depends_on":[15,12,13,16]' in console.data
            console.data.clear()
            console.send('/goal plan upstream 18 12\r')
            console.wait(lambda:b'"upstream_of":18' in console.data and b'"id":16' in console.data)
            assert b'"id":13' in console.data and b'"id":15' in console.data and b'"id":12' not in console.data
            with closing(sqlite3.connect(next(path.parent.glob('*.requirements-*.sqlite')))) as db:
                db.execute('CREATE TRIGGER skip_row BEFORE INSERT ON requirements BEGIN SELECT RAISE(IGNORE); END')
                console.data.clear()
                console.send('/goal append-doc missing row\r')
                console.wait(lambda:b'incomplete requirement text' in console.data)
                assert db.execute('SELECT max(id) FROM versions').fetchone()==(9,)
                assert db.execute('SELECT max(id) FROM requirements').fetchone()==(18,)
                db.execute('CREATE TRIGGER skip_report BEFORE INSERT ON test_reports BEGIN SELECT RAISE(IGNORE); END')
                before=db.execute('SELECT count(*) FROM evidence').fetchone()
                console.send('/goal evidence report 15 done {"location":"local","test":"sample","result":"fail","note":"failed"}\r')
                console.wait(lambda:b'test report not written' in console.data)
                assert db.execute('SELECT count(*) FROM evidence').fetchone()==before
            assert path.read_bytes()==saved
            console.send('/exit\r')
            console.finish(0,'offline split')
            assert not console.records()
        finally: console.close()

def check_live_amendment(restart=False):
    # Standalone offline regression; no network fixtures or external model calls.
    with tempfile.TemporaryDirectory(prefix='i-amend-check-') as temporary:
        root=Path(temporary).resolve()
        backend=root/'backend'
        backend.write_text(r'''#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path
root=Path(os.environ['UI_TEST_ROOT'])
task=sys.argv[-1]
with (root/'calls.jsonl').open('a') as f: print(json.dumps(task),file=f)
if 'turn 1. No fixed' in task:
    print('AMEND_WAIT',flush=True)
    for _ in range(400):
        if (root/'release').exists(): break
        time.sleep(.05)
    path=next(root.glob('data/workspaces/*/sessions/amend.json'))
    def call(id,name,args):
        return dict(role='assistant',tool_calls=[dict(id=id,type='function',function=dict(name=name,arguments=json.dumps(args)))])
    rows=[dict(role='user',content=task), call('one','read',{}),
          dict(role='tool',tool_call_id='one',content='checked file'),
          call('two','update_goal',dict(status='active',evidence='inspected file',tasks=[dict(task='test',status='todo',note='')])),
          dict(role='tool',tool_call_id='two',content='Goal update staged for this checkpoint.'),
          dict(role='assistant',content='Inspected file.')]
    path.write_text(json.dumps(dict(version=1,workspace=str(root),messages=rows)))
else:
    print('AMEND_NEXT',flush=True)
''')
        backend.chmod(0o700)
        if restart:
            first_console=Console(root,backend,session='amend')
            try:
                first_console.send('/goal --paused original-task\r')
                first_console.wait(lambda:bool(list(root.glob('data/workspaces/*/goals/amend.json'))))
                first_console.send('/goal append-doc prior-condition\r')
                first_console.wait(lambda:b'Appended v1' in first_console.data)
                first_console.send('/exit\r')
                first_console.finish(0,'pause before restart')
                assert not first_console.records()
            finally: first_console.close()
        console=Console(root,backend,session='amend')
        try:
            if restart:
                console.send('/goal requirements\r')
                console.wait(lambda:b'prior-condition' in console.data)
                assert not console.records()
            console.send(('/goal resume' if restart else '/goal original-task')+'\r')
            console.wait(lambda:b'AMEND_WAIT' in console.data)
            path=next(root.glob('data/workspaces/*/goals/amend.json'))
            original=path.read_bytes()
            if not restart:
                console.send('现在进度如何？\r')
                console.wait(lambda:b'Goal (open): original-task' in console.data,2)
                console.send('其他terminal都类似\r')
                console.wait(lambda:b'/goal append-doc' in console.data and '待确认'.encode() in console.data,2)
                assert path.read_bytes()==original and len(console.records())==1
                console.send(b'\x03')
                console.send('顺便问一下：另一个问题\r')
                console.wait(lambda:b'/queue ' in console.data,2)
                console.send(b'\x03')
                console.send('另外也要支持 iTerm2\r')
                console.wait(lambda:b'iTerm2' in console.data,2)
                assert b'Appended' not in console.data
                console.send('\r')
            else:
                console.send('/goal append extra-condition\r')
            console.wait(lambda:b'Appended' in console.data)
            assert path.read_bytes()==original and len(console.records())==1
            (root/'release').touch()
            console.wait(lambda:b'AMEND_NEXT' in console.data)
            # The second backend call deliberately returns without a checkpoint.
            # The console must pause rather than reapply the first staged update.
            console.wait(lambda:b'no matching goal request' in console.data)
            first,second=console.records()
            if restart:
                assert 'through v1' in first and 'original-task' in first
                assert 'through v2' in second and 'turn 2. No fixed' in second
                assert 'Saved milestones:' in second and 'review_after=0' in second
                assert json.loads(path.read_text())['document_version']==2
                console.send('/exit\r')
                console.finish(0,'resume after restart')
                assert len(console.records())==2
                return
            assert 'through v1' not in first and 'turn 2. No fixed' in second
            assert 'through v1' in second and 'review_after=0' in second
            assert 'Saved milestones:' in second and 'original-task' in second
            assert json.loads(path.read_text())['document_version']==1
            # Click the visible goal counter with an unsent draft, not a command.
            console.send('keep-draft')
            row,col=next((i,cells.index(')')) for i,cells in enumerate(console.screen.lines,1)
                         if re.search(r'\(0/1 [^()]+\)', ''.join(cells)))
            start=len(console.data)
            console.send(f'\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m')
            console.wait(lambda:b'\x1b[6n' in console.data[start:])
            console.send(f'\x1b[{console.screen.y+1};3R')
            console.wait(lambda:b'#1 test' in console.data[start:])
            assert b'0/1' in console.data[start:] and len(console.records())==2
            console.send('\x1b')
            console.wait(lambda:console.screen.line()=='> keep-draft')
            console.send('\x03')
            console.send('/goal review\r')
            console.wait(lambda:'另外也要支持 iTerm2'.encode() in console.data.split(b'AMEND_NEXT')[-1])
            # Reports are data only. Neither commands nor evidence start another task.
            before=path.read_bytes()
            report=dict(location='src/main.rs:7',test='smoke',result='fail',note='fixture')
            console.send('/goal evidence report 1 in_progress '+json.dumps(report)+'\r')
            console.wait(lambda:b'recorded #1 in_progress' in console.data)
            console.send('/goal evidence 1 done bypass\r')
            console.wait(lambda:b'unresolved failed test: smoke' in console.data)
            report['result']='pass'
            console.send('/goal evidence report 1 done '+json.dumps(report)+'\r')
            console.wait(lambda:b'recorded #1 done' in console.data)
            console.send('/goal evidence list 1\r')
            console.wait(lambda:b'completed_turns' in console.data.split(b'recorded #1 done')[-1])
            assert path.read_bytes()==before
            # Seed a synthetic immutable page in this paused, disposable goal.
            import hashlib
            checkpoint=json.loads(before)
            raw=json.dumps(dict(items=[dict(id=2,task='offline',status='done',note='')],previous=None),
                           sort_keys=True,separators=(',',':')).encode()
            digest=hashlib.sha256(raw).hexdigest()
            page=path.with_suffix('.milestones-'+digest+'.page')
            page.write_bytes(raw)
            checkpoint['checklist']=dict(active=checkpoint['checklist'],archive=dict(head=digest,high=2))
            path.write_text(json.dumps(checkpoint))
            snapshot=path.read_bytes()
            for action in ('backup','restore'):
                if action=='restore': page.unlink()
                start=len(console.data)
                console.send('/goal archive '+action+'\r')
                console.wait(lambda:b'"copied_pages":1' in console.data[start:])
                assert page.read_bytes()==raw and path.read_bytes()==snapshot
            console.send('/exit\r')
            console.finish(0,'live amendment')
            assert len(console.records())==2
        finally: console.close()

def check_amendment_preview(second=None):
    with tempfile.TemporaryDirectory(prefix='i-amend-preview-') as temporary:
        root=Path(temporary).resolve()
        backend=root/'backend'
        backend.write_text("""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
root=Path(os.environ['UI_TEST_ROOT'])
with (root/'calls.jsonl').open('a') as f: print(json.dumps(sys.argv[-1]),file=f)
assert os.environ['I_CONSOLE_GOAL_PROPOSAL']=='1'
"""+SAVE_ADMISSION+"""
save_admission()
sys.stderr.write('\\x1e'+os.environ['I_APPROVAL_TOKEN']+':goal-draft:'+json.dumps('new-check')+'\\x1e')
""")
        backend.chmod(0o700)
        console=Console(root,backend,session='preview')
        try:
            request='Add to my goal and start it now'
            console.send(request+'\r')
            console.wait(lambda:b'No editable goal' in console.data)
            assert not list(root.glob('data/workspaces/*/goals/preview.json'))
            console.send('/goal --paused initial\r')
            console.wait(lambda:bool(list(root.glob('data/workspaces/*/goals/preview.json'))))
            path=next(root.glob('data/workspaces/*/goals/preview.json'))
            before=path.read_bytes()
            console.send((second or request)+'\r')
            console.wait(lambda:b'Amendment draft' in console.data)
            assert not list(path.parent.glob('*.sqlite')) and path.read_bytes()==before
            console.send('/goal\r')
            for _ in range(4): console.send('\x1b[B')
            console.send('\r')
            console.wait(lambda:'new-check' in console.screen.line())
            assert not list(path.parent.glob('*.sqlite')) and path.read_bytes()==before
            console.send('-edited\r')
            console.wait(lambda:b'Appended v1' in console.data)
            console.send('/goal requirements\r')
            console.wait(lambda:b'new-check-edited' in console.data.split(b'Appended v1')[-1])
            assert path.read_bytes()==before
            console.send('/exit\r')
            console.finish(0,'preview amendment')
            assert len(console.records())==2
        finally: console.close()

def check_cache_footer():
    with tempfile.TemporaryDirectory(prefix='i-cache-footer-') as tmp:
        root=Path(tmp).resolve()
        (root/'config').mkdir()
        backend=root/'backend'
        backend.write_text("""#!/usr/bin/env python3
import os,sys,json
for name,value in [('resources',dict(requests=2,priced_responses=0,model=dict(requests=2,responses=2,cache_paired_responses=2,cache_basis_points=9880,paired_input=10000,paired_cached=9880))),('slots',[dict(label='Cache',bps=0,paired=1,responses=1)])]:
    sys.stderr.write('\\x1e'+os.environ['I_APPROVAL_TOKEN']+':'+name+':'+json.dumps(value)+'\\x1e')
""")
        backend.chmod(0o700)
        for last,expected in [(False,b'Cache 98.8%'),(True,b'Cache 0%')]:
            config={'bottom':['cache']}
            if last: config['cache_last_request']=True
            (root/'config/statusline.json').write_text(json.dumps(config))
            c=Console(root,backend,session='cache'+str(last),quota_fixture=True)
            try:
                c.send('measure\r')
                c.wait(lambda:expected in c.data)
                c.send('/exit\r')
                c.finish(0,'cache footer')
            finally: c.close()

def check_submission_unknown():
    for mode in ('goal','chat','spoof','broken-goal','broken-chat','effort-goal'):
        with tempfile.TemporaryDirectory(prefix='i-unknown-') as tmp:
            root=Path(tmp).resolve()
            backend=root/'backend'
            backend.write_text(r"""#!/usr/bin/env python3
import os,sys,json
from pathlib import Path
with (Path(os.environ['UI_TEST_ROOT'])/'calls.jsonl').open('a') as f: print(json.dumps(sys.argv[-1]),file=f)
if sys.argv[-1]=='spoof':
    print('model_submission_unknown :submission-unknown provider_invalid_response :invalid-response')
elif 'effort-goal' in sys.argv[-1]:
    print('provider_http_error: HTTP 400; code=invalid_value; param=reasoning.effort',file=sys.stderr)
elif 'broken-' in sys.argv[-1]:
    sys.stderr.write('\x1e'+os.environ['I_APPROVAL_TOKEN']+':invalid-response\x1e')
else:
    sys.stderr.write('\x1e'+os.environ['I_APPROVAL_TOKEN']+':submission-unknown\x1e')
sys.exit(1)
""")
            backend.chmod(0o700)
            c=Console(root,backend,terminal={'I_LANG':'en' if mode.endswith('chat') else 'zh-CN'})
            try:
                c.send(('/goal ' if mode.endswith('goal') else '')+mode+'\r')
                if mode=='effort-goal':
                    c.wait(lambda:b'Turn failed: 1' in c.data and b'reasoning.effort' in c.data)
                    assert '重复计费'.encode() not in c.data
                elif mode.endswith('goal'):
                    c.wait(lambda:'目标已保存并暂停'.encode() in c.data)
                    assert '重发可能重复计费'.encode() in c.data and b'/goal resume' in c.data
                    saved=next(root.glob('data/workspaces/*/goals/pty.json'))
                    goal=json.loads(saved.read_text())
                    code='model_submission_unknown' if mode=='goal' else 'provider_invalid_response'
                    assert goal['latest']['status']=='paused' and code in goal['latest']['detail']
                    if mode=='broken-goal': assert '厂商响应不完整或无效'.encode() in c.data
                elif mode=='broken-chat':
                    c.wait(lambda:b'Response incomplete or invalid' in c.data and b'/recover' in c.data)
                    assert b'/goal resume' not in c.data and b'duplicate charges' in c.data
                elif mode=='chat':
                    c.wait(lambda:b'Submission and billing unknown' in c.data)
                    assert b'/goal resume' not in c.data
                else:
                    c.wait(lambda:b'Turn failed: 1' in c.data)
                    assert '重复计费'.encode() not in c.data
                if mode not in ('spoof','effort-goal'):
                    assert b'Turn failed:' not in c.data and b'/recover' in c.data
                    c.send('/recover\r')
                c.send('/exit\r')
                c.finish(1,'unknown submission')
                assert len(c.records())==1
                if mode=='effort-goal':
                    saved=next(root.glob('data/workspaces/*/goals/pty.json'))
                    latest=json.loads(saved.read_text())['latest']
                    assert latest['status']=='paused' and 'task failed' in latest['detail']
            finally: c.close()

if sys.argv[2:]==['--recovery-only']:
    check_submission_unknown()
    print('submission recovery: PASS')
    sys.exit(0)

def check_image_paste_status():
    if sys.platform != 'darwin':
        raise SystemExit('requires macOS Universal Clipboard paths')
    import struct, zlib
    def chunk(tag, data):
        return struct.pack('>I',len(data))+tag+data+struct.pack('>I',zlib.crc32(tag+data))
    with tempfile.TemporaryDirectory(prefix='i-paste-') as tmp:
        root=Path(tmp).resolve()
        backend=root/'backend'
        backend.write_text('#!/bin/sh\necho 1 >> "$UI_TEST_ROOT/calls.jsonl"\nexit 1\n')
        backend.chmod(0o700)
        item=root/'test-home/Library/Group Containers/group.com.apple.coreservices.useractivityd/shared-pasteboard/items/3293A804-15E3-4256-9CC3-9E6516741579/large.png'
        item.parent.mkdir(parents=True)
        header=struct.pack('>IIBBBBB',2400,1600,8,2,0,0,0)
        item.write_bytes(b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',header)+chunk(b'IDAT',zlib.compress(bytes(7201*1600)))+chunk(b'IEND',b''))
        # No fallback to system osascript. Hold the fake read until the hint is visible.
        stub=root/'osascript'
        stub.write_text('#!/bin/sh\nwhile [ ! -f "$UI_TEST_ROOT/release" ]; do /bin/sleep 0.02; done\n/bin/cp "$UI_TEST_ROOT/mock.png" "$3"\n')
        stub.chmod(0o700)
        (root/'mock.png').write_bytes(item.read_bytes())
        c=Console(root,backend,session='apple-paste',terminal={'PATH':str(root)})
        try:
            hint='正在粘贴图片…'
            paste=f"\x1b[200~'{item}' \x1b[201~"
            c.send('\x1b[200~draft\x1b[201~')
            assert hint.encode() not in c.data
            c.send(paste)
            c.wait(lambda:b'[Image #1]' in c.data,30)
            assert 0<=c.data.find(hint.encode())<c.data.find(b'[Image #1]')
            assert hint not in ''.join(map(''.join,c.screen.lines))
            c.data.clear()
            item.write_bytes(b'bad')
            c.send(paste)
            c.wait(lambda:b'image paste failed' in c.data)
            assert 0<=c.data.find(hint.encode())<c.data.find(b'image paste failed')
            screen=''.join(map(''.join,c.screen.lines))
            assert hint not in screen and 'draft' in screen and '[Image #1]' in screen
            c.data.clear()
            c.send(b'\x16')
            c.wait(lambda:hint in ''.join(map(''.join,c.screen.lines)))
            assert b'[Image #2]' not in c.data
            (root/'release').touch()
            c.wait(lambda:b'[Image #2]' in c.data,30)
            assert hint not in ''.join(map(''.join,c.screen.lines))
            assert not c.records()
            # A staging failure must return the caption and both images to the editor.
            blocked=root/'.i/attachments'
            blocked.parent.mkdir(exist_ok=True)
            blocked.touch(exist_ok=False)
            c.data.clear()
            c.send('\r')
            c.wait(lambda:b'image message rejected' in c.data)
            assert 'draft[Image #1][Image #2]' in c.screen.line(),c.screen.line()
            assert blocked.is_file() and not c.records()
            c.send(b'\x03'); c.send('/exit\r'); c.finish(0,'paste status')
        finally: c.close()

def check_resume_logo():
    with tempfile.TemporaryDirectory() as tmp:
        root=Path(tmp).resolve()
        c=Console(root,'/usr/bin/false')
        try:
            c.send('/exit\r');c.finish(0)
        finally: c.close()
        folder=next((root/'data/workspaces').iterdir())/'sessions'
        folder.mkdir(exist_ok=True)
        path=folder/'restore.json'
        raw=json.dumps(dict(version=1,workspace=str(root),messages=[dict(role='user',content='saved question')])).encode()
        path.write_bytes(raw)
        for fixed in ('0','1'):
            for logo in (True,False):
                c=Console(root,'/usr/bin/false',session='restore',terminal={'I_FIXED_COMPOSER':fixed},logo=logo)
                try:
                    c.wait(lambda:b'saved question' in c.data)
                    mark='▗▄█▄▖'.encode()
                    assert (mark in c.data)==logo,(fixed,logo)
                    if logo: assert c.data.index(mark)<c.data.index(b'saved question')
                    c.send('/exit\r');c.finish(0,'resume logo')
                    assert path.read_bytes()==raw
                finally: c.close()

def check_session_titles():
    for program in ('zed', 'iTerm.app', 'Apple_Terminal', 'vscode', 'ghostty', 'WezTerm', ''):
        with tempfile.TemporaryDirectory(prefix='i-title-') as tmp:
            root=Path(tmp).resolve()
            c=Console(root,Path('/usr/bin/false'),session='agent-fleet',terminal={'TERM_PROGRAM':program})
            try:
                assert '\x1b]0;i · agent-fleet\x07'.encode() in c.data, program
                c.send('/rename 打包验证\r')
                c.wait(lambda:'\x1b]0;打包验证\x07'.encode() in c.data)
                c.send('/new\r')
                c.wait(lambda:re.search(rb'\x1b\]0;i #[0-9a-f]{8}\x07',c.data))
                c.send('/exit\r');c.finish(0,program)
            finally:
                c.close()
            print('OSC 0:',program or 'generic','PASS')

if sys.argv[2:]==['--live-only']:
    check_live_amendment()
    check_live_amendment(restart=True)
    print('live input: PASS')
    sys.exit(0)

if sys.argv[2:]==['--titles-only']:
    check_session_titles()
    sys.exit(0)

if sys.argv[2:]==['--resume-logo-only']:
    check_resume_logo()
    print('resume logo: PASS')
    sys.exit(0)

if sys.argv[2:]==['--paste-only']:
    check_image_paste_status()
    print('image paste status: PASS')
    sys.exit(0)

if sys.argv[2:]==['--amend-only']:
    check_goal_steering_restart()
    check_long_promoted_goal()
    check_long_initial_goal()
    check_plan_split()
    check_cache_footer()
    check_amendment_preview()
    check_amendment_preview('把验收条件补充到当前 /goal，并自动启动')
    check_amendment_preview('把回归测试纳入现有长期目标，并自动启动')
    check_amendment_preview('Include tests in my long-term goal and start it now')
    check_live_amendment(restart=True)
    check_live_amendment()
    print('live amendment: PASS')
    sys.exit(0)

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
    # Startup maintenance also fetches models. Keep the cache cold until the click.
    release = Path(__file__).with_name('release-catalog')
    deadline = time.monotonic() + 12
    while not release.exists() and time.monotonic() < deadline:
        time.sleep(.01)
    assert release.exists(), 'catalog fixture was not released'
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
            if fixed:
                console.wait(lambda:b'Loading models' in console.data)
                (data/'release-catalog').touch()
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

check_resume_logo()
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
'''+SAVE_ADMISSION+'''
if not task.startswith('Session goal:') and session_path().stem in ('upgrade','repeat-turns'):
    save_admission()
if task.startswith('Session goal: switch-test'):
    first='turn 1. No fixed' in task
    if first:
        print('UPGRADE_WAIT',flush=True)
        for _ in range(400):
            if (root/'release-goal').exists(): break
            time.sleep(.05)
    else:
        print('UPGRADE_NEXT',flush=True)
    path=next(root.glob('data/workspaces/*/sessions/upgrade.json'))
    rows=json.loads(path.read_text())['messages']
    evidence='inspected file' if first else 'confirmed file after upgrade'
    update=dict(status='active' if first else 'complete',evidence=evidence,
                review=[] if first else [evidence],
                tasks=[dict(id=0 if first else 1,task='test',depends_on=[],
                            status='todo' if first else 'done',note=evidence)])
    rows.extend([dict(role='user',content=task),
          dict(role='assistant',tool_calls=[dict(id='one',type='function',function=dict(name='read',arguments='{}'))]),
          dict(role='tool',tool_call_id='one',content=evidence),
          dict(role='assistant',tool_calls=[dict(id='two',type='function',function=dict(name='update_goal',arguments=json.dumps(update)))]),
          dict(role='tool',tool_call_id='two',content='Goal update staged for this checkpoint.'),
          dict(role='assistant',content=evidence)])
    path.write_text(json.dumps(dict(version=1,workspace=str(root.resolve()),messages=rows)))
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
    if sys.argv[2:] == ['--check-goal']:
        console=Console(root,backend,session='menu',terminal={'I_LANG':'en'})
        try:
            def choose(index,label):
                console.data.clear()
                console.send('/goal\r')
                console.wait(lambda:label in console.data,3)
                console.send(b'\x1b[B'*index+b'\r')
            choose(0,b'New goal')
            console.send('slow\r')
            console.wait(lambda:b'GOAL_WAITING' in console.data,3)
            choose(1,b'Pause')
            console.wait(lambda:b'goal paused' in console.data,3)
            choose(2,b'Edit')
            console.send(' review\r')
            console.wait(lambda:b'Goal updated' in console.data,3)
            choose(1,b'Resume')
            console.wait(lambda:b'GOAL_WAITING' in console.data,3)
            assert console.records()[-1].startswith('Session goal: slow review')
            console.send('/goal pause\r')
            console.wait(lambda:b'goal paused' in console.data,3)
            choose(3,b'Clear')
            console.wait(lambda:b'Clear goal?' in console.data,3)
            console.send(b'\x1b[B\r')
            console.wait(lambda:b'Goal cleared' in console.data,3)
            console.send('/exit\r');console.finish(130, 'goal menu')
        finally: console.close()
        print('Goal menu: new, pause, edit, resume, confirm clear passed')
        sys.exit(0)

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
            # The done notification may arrive before the last composer repaint.
            console.wait(lambda: console.finished(1) and b'STREAM_DONE' in console.data
                         and console.screen.line()=='> '+draft)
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
        console.send('/goal switch-test\r')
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
        assert 'turn 1. No fixed' in console.records()[2] and 'turn 2. No fixed' in console.records()[3]
        # A continuous goal signals done once, not once per internal worker.
        console.wait(lambda:console.finished(1))
        goal=json.loads(next(upgrade.glob('data/workspaces/*/goals/upgrade.json')).read_text())
        assert goal['done'] and goal['continuous']['usage']['turns']==2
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
        direct = '中'*503+'\n/exit\n代码'
        assert len(direct)==512
        console.send(f'\x1b[200~{direct}\x1b[201~')
        assert '代码' in console.screen.line(),console.screen.line()
        assert console.records()==['乙好'] and console.child.poll() is None
        console.send(b'\x03')
        pasted = '文'+direct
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
        console.wait(lambda:'\x1b]0;🔐 i · pty\x07'.encode() in console.data)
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
    # Do not inherit the previous session's uncommitted drafts across /new.
    console=Console(root,backend,session='background')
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
        console.wait(lambda:'目标已暂停'.encode() in console.data)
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
        console.wait(lambda:b'View status' in console.data and b'Resume goal' in console.data)
        console.send('\r')  # The interactive resume menu defaults to /goal status.
        console.wait(lambda:b'Goal (open): slow' in console.data)
        assert console.records()==before, 'restoring an open goal replayed work'
        console.send('/goal resume\r')
        console.wait(lambda:b'GOAL_WAITING' in console.data)
        console.send(b'\x1b')
        console.wait(lambda:b'Esc again to stop' in console.data)
        assert b'goal paused' not in console.data
        console.send(b'\x1b')
        console.wait(lambda:b'goal paused' in console.data)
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
            console.wait(lambda:console.screen.line()=='>')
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
            return [''.join(row) for row in console.screen.lines if 'Reconnecting #' in ''.join(row)]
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
    console=Console(root,backend,session='split-tools',terminal={'I_FIXED_COMPOSER':'1','I_LANG':'en'},rows=20)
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
        console.wait(lambda:'\x1b]0;❓ i · manual\x07'.encode() in console.data)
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
