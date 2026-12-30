//! Owner-only Unix transport. The descriptor is not a network invitation.

use super::{Access, Host, Request, Response, SessionHost, read_frame, write_frame};
use anyhow::{Context, Result, ensure};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const VERSION: u32 = 3;
const TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 8;
const MAX_WAITERS: usize = MAX_CONNECTIONS - 2;

#[derive(Default)]
struct WaitSlots(Mutex<usize>);

struct Permit<'a>(&'a WaitSlots);

impl WaitSlots {
    fn acquire(&self) -> Option<Permit<'_>> {
        let mut count = self.0.lock().ok()?;
        if *count >= MAX_WAITERS {
            return None;
        }
        *count += 1;
        Some(Permit(self))
    }
}
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if let Ok(mut count) = self.0.0.lock() {
            *count -= 1;
        }
    }
}

#[test]
fn waiters_leave_room_for_control() {
    let slots = WaitSlots::default();
    let permits: Vec<_> = (0..MAX_WAITERS).map(|_| slots.acquire().unwrap()).collect();
    assert!(slots.acquire().is_none());
    drop(permits);
    assert!(slots.acquire().is_some());
}

#[derive(Clone, Deserialize, Serialize)]
struct Descriptor {
    version: u32,
    socket: PathBuf,
    nonce: uuid::Uuid,
}

#[derive(Deserialize, Serialize)]
struct Envelope {
    nonce: uuid::Uuid,
    restrict_to: Access,
    request: Request,
}

fn private_dir(path: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && metadata.mode() & 0o077 == 0,
        "share directory must be private"
    );
    Ok(())
}

struct Deadline<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
}

impl<'a> Deadline<'a> {
    fn new(stream: &'a UnixStream) -> Self {
        Self::within(stream, TIMEOUT)
    }

    fn within(stream: &'a UnixStream, duration: Duration) -> Self {
        Self {
            stream,
            deadline: Instant::now() + duration,
        }
    }

    fn attempt(
        &self,
        interest: PollFlags,
        mut operation: impl FnMut(&UnixStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        // A partial frame must not renew its budget. Let the kernel sleep
        // until readiness rather than repeatedly probing a nonblocking fd.
        while let Some(left) = self.deadline.checked_duration_since(Instant::now()) {
            match operation(self.stream) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let timeout =
                        Timespec::try_from(left).map_err(|_| io::ErrorKind::InvalidInput)?;
                    match poll(&mut [PollFd::new(self.stream, interest)], Some(&timeout)) {
                        Ok(0) => break,
                        Ok(_) | Err(rustix::io::Errno::INTR) => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
                result => return result,
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }
}

impl io::Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.attempt(PollFlags::IN, |mut stream| stream.read(buf))
    }
}

#[test]
fn partial_frame_waits_in_kernel_and_expires() {
    use std::io::{Read, Write};
    let (reader, mut writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    writer.write_all(&[0, 0]).unwrap();
    let mut frame = Deadline::within(&reader, Duration::from_millis(80));
    let mut header = [0; 4];
    frame.read_exact(&mut header[..2]).unwrap();
    let mut attempts = 0;
    let error = frame
        .attempt(PollFlags::IN, |mut socket| {
            attempts += 1;
            socket.read(&mut header[2..])
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(attempts <= 5, "unexpected polling: {attempts} reads");
    writer.write_all(&[1, 2]).unwrap();
    assert_eq!(
        frame.read(&mut header).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    Deadline::new(&reader).read_exact(&mut header[2..]).unwrap();
    assert_eq!(header, [0, 0, 1, 2]);
}

#[test]
fn stalled_reader_cannot_hold_writer_forever() {
    use std::io::Write;
    let (_reader, writer) = UnixStream::pair().unwrap();
    writer.set_nonblocking(true).unwrap();
    let mut frame = Deadline::within(&writer, Duration::from_millis(80));
    let bytes = [0; 16384];
    let error = loop {
        if let Err(error) = frame.write_all(&bytes) {
            break error;
        }
    };
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

impl io::Write for Deadline<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.attempt(PollFlags::OUT, |mut stream| stream.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct LocalHost {
    owner: Arc<SessionHost>,
    descriptor: PathBuf,
    socket: PathBuf,
    nonce: uuid::Uuid,
    accept: Option<JoinHandle<()>>,
    _socket_dir: tempfile::TempDir,
}

#[test]
fn local_discovery_rechecks_privacy_and_shutdown_preserves_a_replaced_endpoint() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let directory = root.path().join("share");
    let endpoint = directory.join("endpoint.json");
    let host = LocalHost::bind(&directory)?;
    let original = fs::read(&endpoint)?;
    for (path, open, private) in [(&directory, 0o750, 0o700), (&endpoint, 0o640, 0o600)] {
        fs::set_permissions(path, fs::Permissions::from_mode(open))?;
        assert!(LocalClient::discover(&directory).is_err());
        if path == &directory {
            assert!(LocalHost::bind(&directory).is_err());
        }
        assert_eq!(fs::read(&endpoint)?, original);
        fs::set_permissions(path, fs::Permissions::from_mode(private))?;
        assert!(matches!(
            LocalClient::discover(&directory)?.request(Request::Status)?,
            Response::Status { .. }
        ));
    }
    let mut successor = read_descriptor(&endpoint)?;
    successor.nonce = uuid::Uuid::new_v4();
    let replacement = serde_json::to_vec(&successor)?;
    fs::write(&endpoint, &replacement)?;
    drop(host);
    assert_eq!(fs::read(&endpoint)?, replacement);
    Ok(())
}

#[test]
fn restart_replaces_stale_descriptor_without_reusing_authority() -> Result<()> {
    let root = tempfile::tempdir()?;
    let directory = root.path().join("share");
    let endpoint = directory.join("endpoint.json");
    let first = LocalHost::bind(&directory)?;
    let old = LocalClient::discover(&directory)?;
    // Retain a link to the original inode to simulate stale discovery after a crash.
    let stale = directory.join("stale");
    fs::hard_link(&endpoint, &stale)?;
    drop(first);
    fs::hard_link(&stale, &endpoint)?;
    assert!(
        LocalClient::discover(&directory)?
            .request(Request::Status)
            .is_err()
    );

    let next = LocalHost::bind(&directory)?;
    let current = LocalClient::discover(&directory)?;
    assert_ne!(current.0.nonce, old.0.nonce);
    assert_eq!(read_descriptor(&stale)?.nonce, old.0.nonce);
    assert_eq!(fs::metadata(&endpoint)?.mode() & 0o077, 0);
    let mut stale_client = old;
    stale_client.0.socket = current.0.socket.clone();
    assert!(stale_client.request(Request::Status).is_err());
    assert!(matches!(
        current.request(Request::Status)?,
        Response::Status { .. }
    ));
    drop(next);
    assert!(!endpoint.exists());
    Ok(())
}

#[test]
fn incomplete_attachment_does_not_block_status_or_shutdown() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("share");
    let host = LocalHost::bind(&directory).unwrap();
    let mut slow = UnixStream::connect(&host.socket).unwrap();
    slow.write_all(&[0, 0]).unwrap();
    let client = LocalClient::discover(&directory).unwrap();
    assert!(matches!(
        client.request(Request::Status).unwrap(),
        Response::Status { .. }
    ));
    let (sender, receiver) = std::sync::mpsc::channel();
    let closer = thread::spawn(move || {
        drop(host);
        let _ = sender.send(());
    });
    let result = receiver.recv_timeout(TIMEOUT + Duration::from_secs(3));
    drop(slow);
    closer.join().unwrap();
    result.expect("local shutdown waited indefinitely on a partial frame");
    assert!(!directory.join("endpoint.json").exists());
}

impl LocalHost {
    pub fn session(&self) -> &SessionHost {
        &self.owner
    }
    pub fn publisher(&self) -> std::sync::Weak<Mutex<Host>> {
        Arc::downgrade(&self.owner.state)
    }
    /// `directory` is a private application-state path dedicated to one session.
    pub fn bind(directory: &Path) -> Result<Self> {
        Self::bind_session(directory, None, None)
    }

    pub fn bind_session(
        directory: &Path,
        session: Option<&Path>,
        catalog: Option<super::host::ModelCatalog>,
    ) -> Result<Self> {
        private_dir(directory)?;
        let mut host = SessionHost::open(directory, session)?;
        host.catalog = catalog;
        let owner = Arc::new(host);
        // Darwin's sockaddr_un limits path length, regardless of workspace location.
        let socket_dir = tempfile::Builder::new()
            .prefix("i-ipc-")
            .tempdir_in("/tmp")?;
        let socket = socket_dir.path().join("socket");
        let listener = UnixListener::bind(&socket)?;
        let descriptor = directory.join("endpoint.json");
        let nonce = uuid::Uuid::new_v4();
        let accept = {
            let owner = owner.clone();
            thread::Builder::new()
                .name("i-share-local".into())
                .spawn(move || {
                    let slots = Arc::new(WaitSlots::default());
                    let mut clients: Vec<JoinHandle<()>> = Vec::new();
                    while !owner.is_stopping() {
                        let connection = listener.accept();
                        clients.retain(|client| !client.is_finished());
                        if owner.is_stopping() {
                            break;
                        }
                        match connection {
                            Ok((stream, _)) if clients.len() < MAX_CONNECTIONS => {
                                let owner = owner.clone();
                                let slots = slots.clone();
                                if let Ok(client) = thread::Builder::new()
                                    .name("i-share-request".into())
                                    .spawn(move || {
                                        let _ = serve(stream, &owner, nonce, &slots);
                                    })
                                {
                                    clients.push(client);
                                }
                            }
                            Ok(_) => {}
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                            Err(_) => break,
                        }
                    }
                    for client in clients {
                        let _ = client.join();
                    }
                })?
        };
        let local = Self {
            owner,
            descriptor,
            socket: socket.clone(),
            nonce,
            accept: Some(accept),
            _socket_dir: socket_dir,
        };
        // Publish a complete descriptor atomically, but don't wait for a disk
        // barrier: the socket and its nonce are valid only for this process.
        crate::state::storage::stage(|| {
            let mut temp = tempfile::NamedTempFile::new_in(directory)?;
            serde_json::to_writer(
                &mut temp,
                &Descriptor {
                    version: VERSION,
                    socket: socket.clone(),
                    nonce,
                },
            )?;
            temp.persist(&local.descriptor).map_err(|err| err.error)?;
            Ok(())
        })?;
        Ok(local)
    }

    pub fn state(&self) -> Result<std::sync::MutexGuard<'_, Host>> {
        self.owner.state()
    }
}

impl Drop for LocalHost {
    fn drop(&mut self) {
        self.owner.shutdown();
        if let Some(thread) = self.accept.take() {
            let _ = UnixStream::connect(&self.socket);
            let _ = thread.join();
        }
        if read_descriptor(&self.descriptor).is_ok_and(|descriptor| descriptor.nonce == self.nonce)
        {
            let _ = fs::remove_file(&self.descriptor);
        }
    }
}

fn serve(
    stream: UnixStream,
    owner: &SessionHost,
    nonce: uuid::Uuid,
    slots: &WaitSlots,
) -> Result<()> {
    stream.set_nonblocking(true)?;
    let envelope: Envelope = read_frame(Deadline::new(&stream))?;
    ensure!(envelope.nonce == nonce, "stale or invalid local attachment");
    let _permit = if matches!(
        envelope.request,
        Request::Wait { .. } | Request::WaitTurn { .. }
    ) {
        let Some(permit) = slots.acquire() else {
            return write_frame(
                Deadline::new(&stream),
                &Response::Rejected {
                    reason: "too many concurrent waits".into(),
                },
            );
        };
        Some(permit)
    } else {
        None
    };
    // The local nonce already authenticates an owner. A bridge may narrow
    // that grant; network clients never supply this envelope.
    let response = owner.dispatch(envelope.restrict_to, envelope.request)?;
    write_frame(Deadline::new(&stream), &response)
}

fn read_descriptor(path: &Path) -> Result<Descriptor> {
    let attr = fs::symlink_metadata(path)?;
    ensure!(
        attr.is_file() && attr.mode() & 0o077 == 0,
        "share endpoint must be private"
    );
    let descriptor: Descriptor =
        serde_json::from_slice(&super::super::state::read_bounded(path, 4096)?)?;
    ensure!(descriptor.version == VERSION, "unsupported share protocol");
    Ok(descriptor)
}

#[derive(Clone)]
pub struct LocalClient(Descriptor);

impl LocalClient {
    pub fn discover(directory: &Path) -> Result<Self> {
        let attr = fs::symlink_metadata(directory)?;
        ensure!(
            attr.is_dir() && attr.mode() & 0o077 == 0,
            "share directory must be private"
        );
        Ok(Self(read_descriptor(&directory.join("endpoint.json"))?))
    }

    /// Only a successfully authenticated response confirms a live host.
    pub fn request(&self, request: Request) -> Result<Response> {
        let waiting = matches!(request, Request::Wait { .. } | Request::WaitTurn { .. });
        let stream = UnixStream::connect(&self.0.socket).context("connect to local share host")?;
        stream.set_nonblocking(true)?;
        write_frame(
            Deadline::new(&stream),
            &Envelope {
                nonce: self.0.nonce,
                restrict_to: Access::Owner,
                request,
            },
        )
        .context("send local share request")?;
        if waiting {
            return read_frame(Deadline::within(&stream, Duration::from_secs(17)))
                .context("wait for local share response");
        }
        read_frame(Deadline::new(&stream)).context("receive local share response")
    }
}
