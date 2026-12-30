use super::*;

// Two real PTYs attach to one detached owner. The first leaves while the
// parent request is on the wire, the second reads the saved result. Guest
// submissions keep the share gate even when no external bridge is enabled.
#[test]
fn local_host_keeps_one_parent_turn_but_denies_guest_delegation_across_reattach() -> Result<()> {
    host(false)
}

#[test]
fn resident_owner_keeps_its_catalog_but_cannot_auto_approve() -> Result<()> {
    host(true)
}

fn host(owner: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let config = root.join(".app/config");
    fs::create_dir_all(&config)?;
    fs::write(
        config.join("config.json"),
        json!({
            "protocol":"openai","model":"test-model","max_tokens":2048,
            "resources":{"rates":{"test-model":{"input":2.0,"cached":0.1,"output":10.0}}}
        })
        .to_string(),
    )?;
    fs::write(config.join("fleet.json"), json!({
        "global":{"collaboration":true,"delegate":true,"requests":8,"micros":2000000,
            "concurrency":2},"models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192
    }).to_string())?;
    let mut command = Command::new("python3");
    support::isolate(&mut command, root);
    let result = command.current_dir(root).env("HOME",root).env("TEST_OWNER",if owner {"1"} else {"0"})
        .env("TERM","xterm-256color").env("I_LANG","en")
        .args(["-c", r#"
import fcntl, http.server, json, os, pty, select, struct, subprocess, sys, termios, threading, time
calls=[]
owner=os.environ['TEST_OWNER']=='1'
release=threading.Event()
class Provider(http.server.BaseHTTPRequestHandler):
    def log_message(self,*args): pass
    def do_POST(self):
        body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        calls.append(body)
        message={'role':'assistant'}
        if len(calls)==1:
            message['tool_calls']=[{'type':'function','id':'call_review','function':{
                'name':'fleet_delegate','arguments':json.dumps({'tasks':['Review a branch']})}}]
        else:
            release.wait(15)
            message['content']='final-note-724'
        data=json.dumps({'choices':[{'message':message,'finish_reason':
            'tool_calls' if 'tool_calls' in message else 'stop'}],
            'usage':{'prompt_tokens':120,'completion_tokens':12}}).encode()
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length',str(len(data)))
        self.end_headers()
        self.wfile.write(data)

server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Provider)
threading.Thread(target=server.serve_forever,daemon=True).start()
os.environ.update(API_KEY='fixture',API_BASE_URL=f'http://127.0.0.1:{server.server_port}/v1')
os.environ['PATH']=os.path.dirname(sys.argv[1])+os.pathsep+os.environ['PATH']
def host(*args):
    return subprocess.check_output([sys.argv[1],'host','demo',*args],timeout=12)
def guest(first):
    master,slave=pty.openpty()
    fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack('HHHH',48,200,0,0))
    child=subprocess.Popen([sys.argv[1],'start','--session-name','demo'],stdin=slave,stdout=slave,stderr=slave)
    os.close(slave)
    data=bytearray()
    def wait(done):
        deadline=time.monotonic()+12
        while not done():
            assert child.poll() is None and time.monotonic()<deadline, (len(calls),data[-1200:])
            if select.select([master],[],[],0.1)[0]:
                data.extend(os.read(master,65536))
    try:
        wait(lambda: b'shared session' in data)
        if first and not owner:
            os.write(master,b'Independently review correctness and recovery.\r')
            wait(lambda: len(calls)==2)
        elif not first:
            wait(lambda: b'final-note-724' in data)
        os.write(master,b'/leave\r')
        deadline=time.monotonic()+8
        while child.poll() is None:
            assert time.monotonic()<deadline,data[-1200:]
            if select.select([master],[],[],0.1)[0]:
                try: data.extend(os.read(master,65536))
                except OSError: break
        assert child.wait(2)==0
    finally:
        if child.poll() is None: child.kill(); child.wait()
        os.close(master)
try:
    if owner:
        subprocess.check_output([sys.argv[1],'host','demo','run'],input=b'Independently review correctness and recovery.',timeout=12)
        deadline=time.monotonic()+12
        while len(calls)<2:
            assert time.monotonic()<deadline,len(calls)
            time.sleep(0.05)
    else:
        host()
    guest(True)
    assert any(t['function']['name']=='fleet_delegate' for t in calls[0]['tools'])==owner
    receipt=calls[1]['messages'][-1]
    assert receipt['role']=='tool' and receipt['tool_call_id']=='call_review',receipt
    assert 'denied' in receipt['content'].lower(),receipt
    assert json.loads(host('status'))['background']
    release.set()
    host('wait')
    guest(False)
    assert len(calls)==2,len(calls)
finally:
    release.set()
    host('stop')
    server.shutdown()
"#, env!("CARGO_BIN_EXE_i")])
        .output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let store = support::store(root);
    assert!(!store.join("fleets").exists());
    assert!(!store.join("fleet-budget.sqlite3").exists());
    let saved = i_session::session_log::inspect(&store.join("sessions/demo.json"))?;
    let rows = saved["messages"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .filter(|row| row["content"] == "final-note-724")
            .count(),
        1
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["tool_call_id"] == "call_review")
            .count(),
        1
    );
    Ok(())
}
