//! Starts and stops the FTP and SFTP servers together.

use crate::access::AccessPolicy;
use crate::config::{self, FtpsMode, Settings};
use crate::ftp::{self, FtpRunning};
use crate::keys;
use crate::netif;
use crate::sftp::{self, SftpRunning};
use crate::state::Shared;
use chrono::{DateTime, Local};
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;

/// Details about the running server, for the window to show.
#[derive(Debug, Clone)]
pub struct RunInfo {
    pub started: DateTime<Local>,
    pub ftp_addresses: Vec<String>,
    pub sftp_addresses: Vec<String>,
    pub ftps_fingerprint: Option<String>,
    pub sftp_fingerprint: Option<String>,
    pub settings: Settings,
}

struct Running {
    ftp: Option<FtpRunning>,
    sftp: Option<SftpRunning>,
    info: RunInfo,
}

pub struct Engine {
    rt: tokio::runtime::Runtime,
    shared: Shared,
    running: Option<Running>,
}

impl Engine {
    pub fn new(shared: Shared) -> io::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("ferry-net").enable_all().build()?;
        Ok(Engine { rt, shared, running: None })
    }

    pub fn shared(&self) -> &Shared {
        &self.shared
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub fn info(&self) -> Option<&RunInfo> {
        self.running.as_ref().map(|r| &r.info)
    }

    /// Starts the server with these settings. On failure nothing is left running and the error
    /// is a sentence a person can act on.
    pub fn start(&mut self, settings: &Settings) -> Result<(), String> {
        if self.running.is_some() {
            return Ok(());
        }
        let problems = settings.problems();
        if !problems.is_empty() {
            return Err(problems.join(" "));
        }
        let dir = config::data_dir();
        let shared = self.shared.clone();

        let log_path = settings.log_to_file.then(|| dir.join("logs").join(format!("ferry-{}.log", Local::now().format("%Y-%m-%d"))));
        if let Err(e) = shared.set_log_file(log_path.as_deref()) {
            shared.warn(format!("Couldn't open the log file: {e}"));
        }

        let tls = if settings.ftp_enabled && settings.ftps != FtpsMode::Off {
            let t = keys::tls_files(&dir).map_err(|e| format!("Couldn't prepare the FTPS certificate: {e}"))?;
            if t.created {
                shared.info("Created a new FTPS certificate (valid for 20 years).");
            }
            Some(t)
        } else {
            None
        };
        let host_key = if settings.sftp_enabled {
            let (key, fp, created) = keys::host_key(&dir).map_err(|e| format!("Couldn't prepare the SFTP host key: {e}"))?;
            if created {
                shared.info("Created a new SFTP host key.");
            }
            Some((key, fp))
        } else {
            None
        };

        let policy = Arc::new(AccessPolicy::from_settings(settings));
        let result = self.rt.block_on(async {
            let ftp = if settings.ftp_enabled {
                Some(ftp::start(settings, policy.clone(), tls.as_ref(), shared.clone()).await.map_err(|e| explain("FTP", settings.ftp_port, e))?)
            } else {
                None
            };
            let sftp = match &host_key {
                Some((key, _)) => match sftp::start(settings, policy.clone(), key.clone(), shared.clone()).await {
                    Ok(s) => Some(s),
                    Err(e) => {
                        if let Some(mut f) = ftp {
                            f.stop();
                        }
                        return Err(explain("SFTP", settings.sftp_port, e));
                    }
                },
                None => None,
            };
            Ok((ftp, sftp))
        });
        let (ftp, sftp) = result?;

        let bind_ip: Ipv4Addr = settings.bind_ip.parse().unwrap_or(Ipv4Addr::UNSPECIFIED);
        let ips = netif::reachable_addresses(bind_ip);
        let login = if settings.account_enabled { settings.username.trim().to_string() } else { "anonymous".to_string() };
        let ftp_addresses = if ftp.is_some() {
            ips.iter()
                .map(|ip| if settings.ftp_port == 21 { format!("ftp://{ip}/") } else { format!("ftp://{ip}:{}/", settings.ftp_port) })
                .collect()
        } else {
            Vec::new()
        };
        let sftp_addresses = if sftp.is_some() {
            ips.iter()
                .map(|ip| if settings.sftp_port == 22 { format!("sftp://{login}@{ip}/") } else { format!("sftp://{login}@{ip}:{}/", settings.sftp_port) })
                .collect()
        } else {
            Vec::new()
        };

        let where_ = if bind_ip.is_unspecified() { "all network adapters".to_string() } else { bind_ip.to_string() };
        shared.success(format!("Server started on {where_}, sharing {}", settings.root.display()));
        if ftp.is_some() {
            let mode = match settings.ftps {
                FtpsMode::Off => "plain FTP",
                FtpsMode::Optional => "FTP with optional TLS",
                FtpsMode::Required => "FTP with TLS required",
            };
            shared.info(format!("FTP listening on port {} ({mode}), passive ports {}-{}", settings.ftp_port, settings.passive_port_start, settings.passive_port_end));
        }
        if sftp.is_some() {
            shared.info(format!("SFTP listening on port {}", settings.sftp_port));
        }
        let mut who = Vec::new();
        if settings.allow_anonymous {
            who.push(if settings.anonymous_read_only { "anonymous (read-only)" } else { "anonymous" }.to_string());
        }
        if settings.account_enabled {
            who.push(format!("user \"{}\"", settings.username.trim()));
        }
        shared.info(format!("Logins allowed: {}. Permissions: {}.", who.join(" and "), settings.permissions.summary()));

        self.running = Some(Running {
            ftp,
            sftp,
            info: RunInfo {
                started: Local::now(),
                ftp_addresses,
                sftp_addresses,
                ftps_fingerprint: tls.map(|t| t.fingerprint),
                sftp_fingerprint: host_key.map(|(_, fp)| fp),
                settings: settings.clone(),
            },
        });
        Ok(())
    }

    /// Stops everything and disconnects every client.
    pub fn stop(&mut self) {
        let Some(mut r) = self.running.take() else { return };
        if let Some(f) = r.ftp.as_mut() {
            f.stop();
        }
        if let Some(s) = r.sftp.as_mut() {
            s.stop();
        }
        // Give the servers a moment to say goodbye, then make sure they've gone.
        self.rt.block_on(async {
            let deadline = tokio::time::sleep(std::time::Duration::from_secs(3));
            tokio::pin!(deadline);
            let ftp_task = async {
                if let Some(f) = r.ftp.as_mut() {
                    let _ = (&mut f.task).await;
                }
            };
            tokio::select! {
                _ = ftp_task => {}
                _ = &mut deadline => {}
            }
            if let Some(f) = r.ftp.as_ref() {
                f.task.abort();
            }
            if let Some(s) = r.sftp.as_ref() {
                s.task.abort();
            }
        });
        self.shared.clear_sessions();
        self.shared.info("Server stopped.");
        let _ = self.shared.set_log_file(None);
    }

    /// Notices if a server stopped by itself (for example its network adapter went away).
    pub fn check_health(&mut self) {
        let dead = match &self.running {
            Some(r) => r.ftp.as_ref().is_some_and(|f| f.task.is_finished()) || r.sftp.as_ref().is_some_and(|s| s.task.is_finished()),
            None => false,
        };
        if dead {
            self.shared.error("Part of the server stopped unexpectedly, so Ferry has stopped the rest. Check the messages above.");
            self.stop();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Turns a socket error into advice.
fn explain(what: &str, port: u16, e: io::Error) -> String {
    match e.kind() {
        io::ErrorKind::AddrInUse => format!(
            "{what} couldn't start because port {port} is already in use by another program (perhaps another FTP or SSH server). Stop that program or choose a different port."
        ),
        io::ErrorKind::AddrNotAvailable => {
            format!("{what} couldn't start because the chosen network adapter's address isn't available any more. Refresh the adapter list and choose again.")
        }
        io::ErrorKind::PermissionDenied => format!("{what} couldn't start because this computer won't let Ferry use port {port}. Try a different port."),
        _ => format!("{what} couldn't start: {e}"),
    }
}
