//! The FTP and FTPS server, built on libunftp.

use crate::access::AccessPolicy;
use crate::config::{FtpsMode, Permissions, Settings};
use crate::keys::TlsFiles;
use crate::state::{Level, Shared, human_bytes};
use async_trait::async_trait;
use libunftp::ServerBuilder;
use libunftp::notification::{DataEvent, DataListener, EventMeta, PresenceEvent, PresenceListener};
use libunftp::options::{ActivePassiveMode, FailedLoginsBlock, FailedLoginsPolicy, FtpsRequired, PassiveHost, Shutdown};
use std::collections::{HashMap, VecDeque};
use std::fmt::{self, Debug, Display};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use unftp_core::auth::{
    AuthenticationError, Authenticator, ChannelEncryptionState, Credentials, Principal, UserDetail, UserDetailError, UserDetailProvider,
};
use unftp_core::storage::{Error as StorageError, ErrorKind, Fileinfo, Result as StorageResult, StorageBackend};
use unftp_sbe_fs::Filesystem;

// ---------------------------------------------------------------------------------------------
// Users
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FerryUser {
    pub name: String,
    pub permissions: Permissions,
}

impl Display for FerryUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl UserDetail for FerryUser {}

/// Logins waiting to be matched with the "logged in" event that follows them. Keyed by the
/// lower-cased username, holding the client address and whether TLS was in use.
type Pending = Arc<Mutex<HashMap<String, VecDeque<(IpAddr, bool)>>>>;

#[derive(Debug)]
struct FerryAuthenticator {
    policy: Arc<AccessPolicy>,
    shared: SharedDebug,
    pending: Pending,
}

#[async_trait]
impl Authenticator for FerryAuthenticator {
    async fn authenticate(&self, username: &str, creds: &Credentials) -> Result<Principal, AuthenticationError> {
        let password = creds.password.as_deref().unwrap_or("");
        match self.policy.check_password(username, password) {
            Some(_) => {
                let tls = matches!(creds.command_channel_security, ChannelEncryptionState::Tls);
                self.pending.lock().unwrap().entry(username.to_lowercase()).or_default().push_back((creds.source_ip, tls));
                Ok(Principal { username: username.to_string() })
            }
            None => {
                self.shared.0.warn(format!("FTP login refused for \"{username}\" from {}", creds.source_ip));
                Err(AuthenticationError::BadPassword)
            }
        }
    }

    fn name(&self) -> &str {
        "ferry"
    }
}

#[derive(Debug)]
struct FerryUsers {
    policy: Arc<AccessPolicy>,
}

#[async_trait]
impl UserDetailProvider for FerryUsers {
    type User = FerryUser;

    async fn provide_user_detail(&self, principal: &Principal) -> Result<FerryUser, UserDetailError> {
        let who = self.policy.identify(&principal.username);
        Ok(FerryUser { name: who.display_name(&principal.username), permissions: self.policy.permissions(&who) })
    }
}

// ---------------------------------------------------------------------------------------------
// Storage with permission checks
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
struct Guarded {
    inner: Filesystem,
}

fn denied() -> StorageError {
    StorageError::from(ErrorKind::PermissionDenied)
}

#[async_trait]
impl StorageBackend<FerryUser> for Guarded {
    type Metadata = <Filesystem as StorageBackend<FerryUser>>::Metadata;

    fn name(&self) -> &str {
        "ferry"
    }

    fn supported_features(&self) -> u32 {
        StorageBackend::<FerryUser>::supported_features(&self.inner)
    }

    async fn metadata<P: AsRef<Path> + Send + Debug>(&self, user: &FerryUser, path: P) -> StorageResult<Self::Metadata> {
        self.inner.metadata(user, path).await
    }

    async fn list<P: AsRef<Path> + Send + Debug>(&self, user: &FerryUser, path: P) -> StorageResult<Vec<Fileinfo<PathBuf, Self::Metadata>>>
    where
        <Self as StorageBackend<FerryUser>>::Metadata: unftp_core::storage::Metadata,
    {
        self.inner.list(user, path).await
    }

    async fn get<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &FerryUser,
        path: P,
        start_pos: u64,
    ) -> StorageResult<Box<dyn tokio::io::AsyncRead + Send + Sync + Unpin>> {
        if !user.permissions.download {
            return Err(denied());
        }
        self.inner.get(user, path, start_pos).await
    }

    async fn put<P: AsRef<Path> + Send + Debug, R: tokio::io::AsyncRead + Send + Sync + Unpin + 'static>(
        &self,
        user: &FerryUser,
        input: R,
        path: P,
        start_pos: u64,
    ) -> StorageResult<u64> {
        if !user.permissions.upload {
            return Err(denied());
        }
        if !user.permissions.modify && self.inner.metadata(user, path.as_ref()).await.is_ok() {
            // Replacing or appending to an existing file counts as changing it.
            return Err(denied());
        }
        self.inner.put(user, input, path, start_pos).await
    }

    async fn del<P: AsRef<Path> + Send + Debug>(&self, user: &FerryUser, path: P) -> StorageResult<()> {
        if !user.permissions.modify {
            return Err(denied());
        }
        self.inner.del(user, path).await
    }

    async fn mkd<P: AsRef<Path> + Send + Debug>(&self, user: &FerryUser, path: P) -> StorageResult<()> {
        if !user.permissions.make_dirs {
            return Err(denied());
        }
        self.inner.mkd(user, path).await
    }

    async fn rename<P: AsRef<Path> + Send + Debug>(&self, user: &FerryUser, from: P, to: P) -> StorageResult<()> {
        if !user.permissions.modify {
            return Err(denied());
        }
        self.inner.rename(user, from, to).await
    }

    async fn rmd<P: AsRef<Path> + Send + Debug>(&self, user: &FerryUser, path: P) -> StorageResult<()> {
        if !user.permissions.modify {
            return Err(denied());
        }
        self.inner.rmd(user, path).await
    }

    async fn cwd<P: AsRef<Path> + Send + Debug>(&self, user: &FerryUser, path: P) -> StorageResult<()> {
        self.inner.cwd(user, path).await
    }
}

// ---------------------------------------------------------------------------------------------
// Activity: logins, logouts and transfers
// ---------------------------------------------------------------------------------------------

/// `Shared` with a Debug impl, which libunftp's listener traits require.
#[derive(Clone)]
struct SharedDebug(Shared);

impl Debug for SharedDebug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Shared")
    }
}

#[derive(Debug, Clone)]
struct Activity {
    shared: SharedDebug,
    pending: Pending,
    /// libunftp session trace id -> Ferry session id.
    sessions: Arc<Mutex<HashMap<String, u64>>>,
}

impl Activity {
    fn session(&self, m: &EventMeta) -> Option<u64> {
        self.sessions.lock().unwrap().get(&m.trace_id).copied()
    }
}

#[async_trait]
impl PresenceListener for Activity {
    async fn receive_presence_event(&self, e: PresenceEvent, m: EventMeta) {
        let shared = &self.shared.0;
        match e {
            PresenceEvent::LoggedIn => {
                let (ip, tls) = self
                    .pending
                    .lock()
                    .unwrap()
                    .get_mut(&m.username.to_lowercase())
                    .and_then(|q| q.pop_front())
                    .unwrap_or((IpAddr::V4(Ipv4Addr::UNSPECIFIED), false));
                let protocol = if tls { "FTPS" } else { "FTP" };
                let id = shared.add_session(protocol, m.username.clone(), ip.to_string());
                self.sessions.lock().unwrap().insert(m.trace_id.clone(), id);
                shared.success(format!("{protocol}: {} logged in from {ip}", m.username));
            }
            PresenceEvent::LoggedOut => {
                let id = self.sessions.lock().unwrap().remove(&m.trace_id);
                if let Some(s) = id.and_then(|id| shared.remove_session(id)) {
                    shared.info(format!("{}: {} disconnected from {}", s.protocol, s.user, s.peer));
                }
            }
        }
    }
}

#[async_trait]
impl DataListener for Activity {
    async fn receive_data_event(&self, e: DataEvent, m: EventMeta) {
        let shared = &self.shared.0;
        let id = self.session(&m);
        let user = &m.username;
        match e {
            DataEvent::Got { path, bytes } => {
                shared.record_transfer(id, bytes, 0, format!("Downloaded {path}"));
                shared.log(Level::Transfer, format!("{user} downloaded {path} ({})", human_bytes(bytes)));
            }
            DataEvent::Put { path, bytes } => {
                shared.record_transfer(id, 0, bytes, format!("Uploaded {path}"));
                shared.log(Level::Transfer, format!("{user} uploaded {path} ({})", human_bytes(bytes)));
            }
            DataEvent::Deleted { path } => shared.info(format!("{user} deleted {path}")),
            DataEvent::MadeDir { path } => shared.info(format!("{user} created folder {path}")),
            DataEvent::RemovedDir { path } => shared.info(format!("{user} removed folder {path}")),
            DataEvent::Renamed { from, to } => shared.info(format!("{user} renamed {from} to {to}")),
        }
    }
}

/// Passes libunftp's own warnings and errors to the activity log.
struct LogDrain(Shared);

impl slog::Drain for LogDrain {
    type Ok = ();
    type Err = slog::Never;

    fn log(&self, record: &slog::Record, _values: &slog::OwnedKVList) -> Result<(), slog::Never> {
        // libunftp warns about routine things too (a client asking for a folder that doesn't
        // exist, hanging up mid-command), so only pass on errors and warnings about the
        // network or TLS, which explain failed transfers.
        let msg = record.msg().to_string();
        let important = record.level().is_at_least(slog::Level::Error)
            || (record.level().is_at_least(slog::Level::Warning)
                && ["TLS", "tls", "bind", "passive", "Passive", "handshake"].iter().any(|k| msg.contains(k)));
        if important && !msg.contains("connection reset") && !msg.contains("Broken pipe") {
            self.0.warn(format!("FTP: {msg}"));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Starting and stopping
// ---------------------------------------------------------------------------------------------

pub struct FtpRunning {
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    pub task: tokio::task::JoinHandle<()>,
}

impl FtpRunning {
    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

/// Starts the FTP server. Must be called inside the Tokio runtime. Fails straight away if the
/// port can't be opened.
pub async fn start(settings: &Settings, policy: Arc<AccessPolicy>, tls: Option<&TlsFiles>, shared: Shared) -> std::io::Result<FtpRunning> {
    let bind_ip: Ipv4Addr = settings.bind_ip.parse().unwrap_or(Ipv4Addr::UNSPECIFIED);
    let addr = SocketAddr::new(IpAddr::V4(bind_ip), settings.ftp_port);

    // Check the port is free now, so problems show up as soon as Start is pressed.
    drop(tokio::net::TcpListener::bind(addr).await?);

    let root = settings.root.clone();
    Filesystem::new(root.clone())?; // fail early if the folder can't be used
    let pending: Pending = Arc::default();
    let activity = Activity { shared: SharedDebug(shared.clone()), pending: pending.clone(), sessions: Arc::default() };
    let authenticator = Arc::new(FerryAuthenticator { policy: policy.clone(), shared: SharedDebug(shared.clone()), pending });

    let logger = slog::Logger::root(slog::Fuse(LogDrain(shared.clone())), slog::o!());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();

    let mut builder = ServerBuilder::with_user_detail_provider(
        Box::new(move || Guarded { inner: Filesystem::new(root.clone()).expect("shared folder") }),
        Arc::new(FerryUsers { policy }),
    )
    .authenticator(authenticator)
    .greeting("Welcome to Ferry")
    .logger(logger)
    .passive_ports(settings.passive_port_start..=settings.passive_port_end)
    .active_passive_mode(if settings.allow_active_mode { ActivePassiveMode::ActiveAndPassive } else { ActivePassiveMode::PassiveOnly })
    .idle_session_timeout(settings.idle_timeout_secs.max(30))
    .notify_presence(activity.clone())
    .notify_data(activity)
    .shutdown_indicator(async move {
        let _ = rx.await;
        Shutdown::new().grace_period(Duration::from_secs(2))
    });

    let passive_ip = settings.passive_ip.trim();
    if let Ok(ip) = passive_ip.parse::<Ipv4Addr>() {
        builder = builder.passive_host(PassiveHost::Ip(ip));
    } else if !bind_ip.is_unspecified() {
        builder = builder.passive_host(PassiveHost::Ip(bind_ip));
    } else {
        builder = builder.passive_host(PassiveHost::FromConnection);
    }

    if settings.block_failed_logins {
        builder = builder.failed_logins_policy(FailedLoginsPolicy::new(5, Duration::from_secs(300), FailedLoginsBlock::UserAndIP));
    }

    if let (Some(tls), true) = (tls, settings.ftps != FtpsMode::Off) {
        builder = builder.ftps(tls.cert.clone(), tls.key.clone());
        if settings.ftps == FtpsMode::Required {
            builder = builder.ftps_required(FtpsRequired::All, FtpsRequired::All);
        }
    }

    let server = builder.build().map_err(|e| std::io::Error::other(e.to_string()))?;
    let task_shared = shared.clone();
    let task = tokio::spawn(async move {
        if let Err(e) = server.listen(addr.to_string()).await {
            task_shared.error(format!("FTP server stopped: {e}"));
        }
    });
    Ok(FtpRunning { shutdown: Some(tx), task })
}
