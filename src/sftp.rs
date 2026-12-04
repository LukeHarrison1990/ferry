//! The SFTP server, built on russh and russh-sftp. Only the SFTP subsystem is offered: there
//! is no shell and no command execution.

use crate::access::{AccessPolicy, Identity, Jail};
use crate::config::{Permissions, Settings};
use crate::state::{Level, Shared, human_bytes};
use russh::keys::PrivateKey;
use russh::server::{Auth, ChannelOpenHandle, Msg, Server as _, Session};
use russh::{Channel, ChannelId, MethodKind, MethodSet};
use russh_sftp::protocol::{Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status, StatusCode, Version};
use std::collections::HashMap;
use std::io::{self, ErrorKind, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

// ---------------------------------------------------------------------------------------------
// SSH layer
// ---------------------------------------------------------------------------------------------

#[derive(Clone)]
struct SshServer {
    policy: Arc<AccessPolicy>,
    jail: Arc<Jail>,
    shared: Shared,
}

impl russh::server::Server for SshServer {
    type Handler = SshClient;

    fn new_client(&mut self, peer: Option<SocketAddr>) -> SshClient {
        SshClient {
            peer: peer.map(|p| p.ip().to_string()).unwrap_or_else(|| "unknown".into()),
            policy: self.policy.clone(),
            jail: self.jail.clone(),
            shared: self.shared.clone(),
            login: None,
            session_id: None,
            channels: HashMap::new(),
        }
    }

    fn handle_session_error(&mut self, _error: russh::Error) {}
}

struct SshClient {
    peer: String,
    policy: Arc<AccessPolicy>,
    jail: Arc<Jail>,
    shared: Shared,
    /// What the user typed and who they turned out to be.
    login: Option<(String, Identity)>,
    session_id: Option<u64>,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl SshClient {
    fn reject() -> Auth {
        Auth::Reject { proceed_with_methods: Some(MethodSet::from(&[MethodKind::Password][..])), partial_success: false }
    }

    fn accept(&mut self, user: &str, who: Identity) -> Auth {
        let name = who.display_name(user);
        self.shared.success(format!("SFTP: {name} logged in from {}", self.peer));
        self.session_id = Some(self.shared.add_session("SFTP", name, self.peer.clone()));
        self.login = Some((user.to_string(), who));
        Auth::Accept
    }
}

impl Drop for SshClient {
    fn drop(&mut self) {
        if let Some(s) = self.session_id.and_then(|id| self.shared.remove_session(id)) {
            self.shared.info(format!("SFTP: {} disconnected from {}", s.user, s.peer));
        }
    }
}

impl russh::server::Handler for SshClient {
    type Error = russh::Error;

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Self::Error> {
        Ok(match self.policy.check_no_password(user) {
            Some(who) => self.accept(user, who),
            None => Self::reject(),
        })
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(match self.policy.check_password(user, password) {
            Some(who) => self.accept(user, who),
            None => {
                self.shared.warn(format!("SFTP login refused for \"{user}\" from {}", self.peer));
                Self::reject()
            }
        })
    }

    async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: ChannelOpenHandle, _session: &mut Session) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        session.close(channel)?;
        Ok(())
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        session.data(channel, "Ferry only offers SFTP file transfer, not a shell.\r\n")?;
        session.channel_failure(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn exec_request(&mut self, channel: ChannelId, _data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn subsystem_request(&mut self, channel_id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        let (Some(channel), Some((_, who))) = (self.channels.remove(&channel_id), self.login.clone()) else {
            session.channel_failure(channel_id)?;
            return Ok(());
        };
        if name != "sftp" {
            session.channel_failure(channel_id)?;
            return Ok(());
        }
        session.channel_success(channel_id)?;
        let handler = SftpHandler {
            jail: self.jail.clone(),
            permissions: self.policy.permissions(&who),
            shared: self.shared.clone(),
            session_id: self.session_id,
            user: self.login.as_ref().map(|(u, w)| w.display_name(u)).unwrap_or_default(),
            handles: HashMap::new(),
            next_handle: 0,
            initialised: false,
        };
        russh_sftp::server::run(channel.into_stream(), handler).await;
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// SFTP layer
// ---------------------------------------------------------------------------------------------

enum Open {
    File { file: tokio::fs::File, path: String, read: u64, written: u64 },
    Dir { real: PathBuf, sent: bool, pending: Vec<File> },
}

struct SftpHandler {
    jail: Arc<Jail>,
    permissions: Permissions,
    shared: Shared,
    session_id: Option<u64>,
    user: String,
    handles: HashMap<Vec<u8>, Open>,
    next_handle: u64,
    initialised: bool,
}

/// Largest read we'll answer in one go.
const MAX_READ: u32 = 256 * 1024;
/// Directory entries sent per READDIR reply.
const DIR_BATCH: usize = 256;

fn ok(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
}

fn io_status(e: io::Error) -> StatusCode {
    match e.kind() {
        ErrorKind::NotFound => StatusCode::NoSuchFile,
        ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn path_str(p: &SftpString) -> Result<String, StatusCode> {
    Ok(p.to_string())
}

fn attrs_for(meta: &std::fs::Metadata) -> FileAttributes {
    let mut a = FileAttributes::from(meta);
    // Windows has no Unix permission bits, so describe the entry in the usual way.
    let kind = if meta.is_dir() { 0o040000 } else { 0o100000 };
    let perm = if meta.is_dir() { 0o755 } else if meta.permissions().readonly() { 0o444 } else { 0o644 };
    a.permissions = Some(kind | perm);
    a.uid = Some(0);
    a.gid = Some(0);
    a.user = Some("ferry".into());
    a.group = Some("ferry".into());
    a
}

impl SftpHandler {
    fn real(&self, path: &SftpString) -> Result<(String, PathBuf), StatusCode> {
        let virt = Jail::normalize("/", &path_str(path)?);
        let real = self.jail.real_path(&virt).map_err(io_status)?;
        Ok((virt, real))
    }

    fn new_handle(&mut self, open: Open) -> Vec<u8> {
        self.next_handle += 1;
        let h = format!("h{}", self.next_handle).into_bytes();
        self.handles.insert(h.clone(), open);
        h
    }

    fn require(&self, allowed: bool) -> Result<(), StatusCode> {
        if allowed { Ok(()) } else { Err(StatusCode::PermissionDenied) }
    }

    fn note(&self, text: String) {
        self.shared.info(format!("{} {text}", self.user));
    }
}

impl russh_sftp::server::Handler for SftpHandler {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _version: u32, _extensions: HashMap<String, String>) -> Result<Version, Self::Error> {
        if self.initialised {
            return Err(StatusCode::ConnectionLost);
        }
        self.initialised = true;
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let virt = Jail::normalize("/", &path_str(&path)?);
        Ok(Name { id, files: vec![File::dummy(virt)] })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let (_, real) = self.real(&path)?;
        let meta = tokio::fs::metadata(&real).await.map_err(io_status)?;
        Ok(Attrs { id, attrs: attrs_for(&meta) })
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
        match self.handles.get(handle.as_bytes()) {
            Some(Open::File { file, .. }) => {
                let meta = file.metadata().await.map_err(io_status)?;
                Ok(Attrs { id, attrs: attrs_for(&meta) })
            }
            Some(Open::Dir { real, .. }) => {
                let meta = tokio::fs::metadata(real).await.map_err(io_status)?;
                Ok(Attrs { id, attrs: attrs_for(&meta) })
            }
            None => Err(StatusCode::Failure),
        }
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        let (_, real) = self.real(&path)?;
        let meta = tokio::fs::metadata(&real).await.map_err(io_status)?;
        if !meta.is_dir() {
            return Err(StatusCode::NoSuchFile);
        }
        let h = self.new_handle(Open::Dir { real, sent: false, pending: Vec::new() });
        Ok(Handle { id, handle: h.into() })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        let Some(Open::Dir { real, sent, pending }) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        if !*sent {
            *sent = true;
            let mut rd = tokio::fs::read_dir(&real).await.map_err(io_status)?;
            if let Ok(meta) = tokio::fs::metadata(&real).await {
                pending.push(File::new(".", attrs_for(&meta)));
                pending.push(File::new("..", attrs_for(&meta)));
            }
            while let Ok(Some(entry)) = rd.next_entry().await {
                let Ok(meta) = entry.metadata().await else { continue };
                let name = entry.file_name().to_string_lossy().to_string();
                pending.push(File::new(name, attrs_for(&meta)));
            }
            pending.reverse();
        }
        if pending.is_empty() {
            return Err(StatusCode::Eof);
        }
        let take = pending.len().min(DIR_BATCH);
        let at = pending.len() - take;
        let mut files = pending.split_off(at);
        files.reverse();
        Ok(Name { id, files })
    }

    async fn open(&mut self, id: u32, filename: SftpString, pflags: OpenFlags, _attrs: FileAttributes) -> Result<Handle, Self::Error> {
        let (virt, real) = self.real(&filename)?;
        let wants_write = pflags.intersects(OpenFlags::WRITE | OpenFlags::APPEND | OpenFlags::CREATE | OpenFlags::TRUNCATE);
        let exists = tokio::fs::metadata(&real).await.map(|m| m.is_file()).unwrap_or(false);
        if real.is_dir() {
            return Err(StatusCode::Failure);
        }
        let mut opts = tokio::fs::OpenOptions::new();
        if wants_write {
            self.require(self.permissions.upload)?;
            if exists {
                // Overwriting or appending to an existing file counts as changing it.
                self.require(self.permissions.modify)?;
            }
            if pflags.contains(OpenFlags::EXCLUDE) && exists {
                return Err(StatusCode::Failure);
            }
            opts.write(true)
                .read(pflags.contains(OpenFlags::READ))
                .create(pflags.contains(OpenFlags::CREATE))
                .truncate(pflags.contains(OpenFlags::TRUNCATE));
        } else {
            self.require(self.permissions.download)?;
            opts.read(true);
        }
        let mut file = opts.open(&real).await.map_err(io_status)?;
        if pflags.contains(OpenFlags::APPEND) {
            file.seek(SeekFrom::End(0)).await.map_err(io_status)?;
        }
        let h = self.new_handle(Open::File { file, path: virt, read: 0, written: 0 });
        Ok(Handle { id, handle: h.into() })
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Result<Data, Self::Error> {
        let Some(Open::File { file, read, .. }) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset)).await.map_err(io_status)?;
        let mut buf = vec![0u8; len.min(MAX_READ) as usize];
        let mut filled = 0;
        while filled < buf.len() {
            let n = file.read(&mut buf[filled..]).await.map_err(io_status)?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(filled);
        *read += filled as u64;
        Ok(Data { id, data: buf })
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Result<Status, Self::Error> {
        let Some(Open::File { file, written, .. }) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset)).await.map_err(io_status)?;
        file.write_all(&data).await.map_err(io_status)?;
        *written += data.len() as u64;
        Ok(ok(id))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        if let Some(Open::File { mut file, path, read, written }) = self.handles.remove(handle.as_bytes()) {
            let _ = file.flush().await;
            if written > 0 {
                self.shared.record_transfer(self.session_id, 0, written, format!("Uploaded {path}"));
                self.shared.log(Level::Transfer, format!("{} uploaded {path} ({})", self.user, human_bytes(written)));
            } else if read > 0 {
                self.shared.record_transfer(self.session_id, read, 0, format!("Downloaded {path}"));
                self.shared.log(Level::Transfer, format!("{} downloaded {path} ({})", self.user, human_bytes(read)));
            }
        }
        Ok(ok(id))
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
        self.require(self.permissions.modify)?;
        let (virt, real) = self.real(&filename)?;
        tokio::fs::remove_file(&real).await.map_err(io_status)?;
        self.note(format!("deleted {virt}"));
        Ok(ok(id))
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        self.require(self.permissions.make_dirs)?;
        let (virt, real) = self.real(&path)?;
        tokio::fs::create_dir(&real).await.map_err(io_status)?;
        self.note(format!("created folder {virt}"));
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        self.require(self.permissions.modify)?;
        let (virt, real) = self.real(&path)?;
        if virt == "/" {
            return Err(StatusCode::PermissionDenied);
        }
        tokio::fs::remove_dir(&real).await.map_err(io_status)?;
        self.note(format!("removed folder {virt}"));
        Ok(ok(id))
    }

    async fn rename(&mut self, id: u32, oldpath: SftpString, newpath: SftpString) -> Result<Status, Self::Error> {
        self.require(self.permissions.modify)?;
        let (from_v, from) = self.real(&oldpath)?;
        let (to_v, to) = self.real(&newpath)?;
        if from_v == "/" || tokio::fs::metadata(&to).await.is_ok() {
            return Err(StatusCode::Failure);
        }
        tokio::fs::rename(&from, &to).await.map_err(io_status)?;
        self.note(format!("renamed {from_v} to {to_v}"));
        Ok(ok(id))
    }

    async fn setstat(&mut self, id: u32, path: SftpString, attrs: FileAttributes) -> Result<Status, Self::Error> {
        let (_, real) = self.real(&path)?;
        if (attrs.mtime.is_some() || attrs.size.is_some()) && self.permissions.upload {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&real) {
                apply_attrs(&f, &attrs, self.permissions);
            }
        }
        Ok(ok(id))
    }

    async fn fsetstat(&mut self, id: u32, handle: SftpHandle, attrs: FileAttributes) -> Result<Status, Self::Error> {
        let perms = self.permissions;
        if let Some(Open::File { file, .. }) = self.handles.get_mut(handle.as_bytes()) {
            let _ = file.flush().await;
            if let Ok(std_file) = file.try_clone().await {
                let std_file = std_file.into_std().await;
                apply_attrs(&std_file, &attrs, perms);
            }
        }
        Ok(ok(id))
    }
}

/// Applies the attributes clients commonly set after an upload: the modified time (so
/// "preserve timestamps" works) and, if allowed, the file size.
fn apply_attrs(file: &std::fs::File, attrs: &FileAttributes, perms: Permissions) {
    if let Some(mtime) = attrs.mtime {
        let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(mtime as u64));
    }
    if let Some(size) = attrs.size {
        if perms.modify {
            let _ = file.set_len(size);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Starting and stopping
// ---------------------------------------------------------------------------------------------

pub struct SftpRunning {
    handle: russh::server::RunningServerHandle,
    pub task: tokio::task::JoinHandle<()>,
}

impl SftpRunning {
    pub fn stop(&mut self) {
        self.handle.shutdown("Server stopped".into());
    }
}

/// Starts the SFTP server. Must be called inside the Tokio runtime. Fails straight away if the
/// port can't be opened.
pub async fn start(settings: &Settings, policy: Arc<AccessPolicy>, host_key: PrivateKey, shared: Shared) -> io::Result<SftpRunning> {
    let bind_ip: Ipv4Addr = settings.bind_ip.parse().unwrap_or(Ipv4Addr::UNSPECIFIED);
    let addr = SocketAddr::new(IpAddr::V4(bind_ip), settings.sftp_port);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let jail = Arc::new(Jail::new(&settings.root)?);

    let config = Arc::new(russh::server::Config {
        server_id: russh::SshId::Standard(format!("SSH-2.0-Ferry_{}", crate::APP_VERSION).into()),
        methods: MethodSet::from(&[MethodKind::None, MethodKind::Password][..]),
        auth_rejection_time: Duration::from_secs(1),
        auth_rejection_time_initial: Some(Duration::from_secs(0)),
        inactivity_timeout: Some(Duration::from_secs(settings.idle_timeout_secs.max(30))),
        keepalive_interval: Some(Duration::from_secs(30)),
        max_auth_attempts: if settings.block_failed_logins { 5 } else { 20 },
        keys: vec![host_key],
        nodelay: true,
        ..Default::default()
    });

    let mut server = SshServer { policy, jail, shared: shared.clone() };
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let running = server.run_on_socket(config, &listener);
        let _ = tx.send(running.handle());
        if let Err(e) = running.await {
            shared.error(format!("SFTP server stopped: {e}"));
        }
    });
    let handle = rx.await.map_err(|_| io::Error::other("the SFTP server didn't start"))?;
    Ok(SftpRunning { handle, task })
}
