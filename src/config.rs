//! Settings, where they are stored, and password hashing.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

/// How FTPS (FTP over TLS) is offered on the FTP port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FtpsMode {
    /// Plain FTP only.
    Off,
    /// Clients may upgrade with AUTH TLS, but plain FTP still works.
    #[default]
    Optional,
    /// Every client must upgrade with AUTH TLS before logging in.
    Required,
}

impl FtpsMode {
    pub const ALL: [FtpsMode; 3] = [FtpsMode::Off, FtpsMode::Optional, FtpsMode::Required];

    pub fn label(self) -> &'static str {
        match self {
            FtpsMode::Off => "Off (plain FTP only)",
            FtpsMode::Optional => "Allowed (explicit TLS, optional)",
            FtpsMode::Required => "Required (explicit TLS only)",
        }
    }
}

/// What a logged-in user may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    pub download: bool,
    pub upload: bool,
    /// Delete and rename files and folders, and overwrite existing files.
    pub modify: bool,
    pub make_dirs: bool,
}

impl Permissions {
    pub const FULL: Permissions = Permissions { download: true, upload: true, modify: true, make_dirs: true };
    pub const READ_ONLY: Permissions = Permissions { download: true, upload: false, modify: false, make_dirs: false };

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.download {
            parts.push("download");
        }
        if self.upload {
            parts.push("upload");
        }
        if self.modify {
            parts.push("delete/rename");
        }
        if self.make_dirs {
            parts.push("create folders");
        }
        if parts.is_empty() { "no access".into() } else { parts.join(", ") }
    }
}

impl Default for Permissions {
    fn default() -> Self {
        Permissions::FULL
    }
}

/// Everything the user can configure. Saved as JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The folder that is shared.
    pub root: PathBuf,
    /// IPv4 address to listen on. "0.0.0.0" means every network adapter.
    pub bind_ip: String,

    pub ftp_enabled: bool,
    pub ftp_port: u16,
    pub ftps: FtpsMode,

    pub sftp_enabled: bool,
    pub sftp_port: u16,

    /// Allow logins as "anonymous" or "ftp" with any password.
    pub allow_anonymous: bool,
    /// Anonymous users may only download, whatever the permissions below say.
    pub anonymous_read_only: bool,

    /// Enable the named account below.
    pub account_enabled: bool,
    pub username: String,
    /// "pbkdf2-sha256$<iterations>$<salt hex>$<hash hex>". Empty when no password is set.
    pub password_hash: String,

    pub permissions: Permissions,

    pub passive_port_start: u16,
    pub passive_port_end: u16,
    /// Address advertised for passive data connections. Empty means automatic.
    pub passive_ip: String,
    /// Allow the old "active" FTP mode (PORT/EPRT) as well as passive mode.
    pub allow_active_mode: bool,

    /// Disconnect idle sessions after this many seconds.
    pub idle_timeout_secs: u64,
    /// Block an IP address for a while after repeated failed logins.
    pub block_failed_logins: bool,
    /// Start the server as soon as Ferry opens.
    pub autostart: bool,
    /// Also write the activity log to a file in the data folder.
    pub log_to_file: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            root: default_share_folder(),
            bind_ip: "0.0.0.0".into(),
            ftp_enabled: true,
            ftp_port: 21,
            ftps: FtpsMode::Optional,
            sftp_enabled: true,
            sftp_port: 2222,
            allow_anonymous: true,
            anonymous_read_only: false,
            account_enabled: false,
            username: "ferry".into(),
            password_hash: String::new(),
            permissions: Permissions::FULL,
            passive_port_start: 50000,
            passive_port_end: 50100,
            passive_ip: String::new(),
            allow_active_mode: true,
            idle_timeout_secs: 600,
            block_failed_logins: true,
            autostart: false,
            log_to_file: false,
        }
    }
}

fn default_share_folder() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let downloads = PathBuf::from(&home).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        return PathBuf::from(home);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

impl Settings {
    /// Checks the settings and returns a list of problems a person can fix.
    pub fn problems(&self) -> Vec<String> {
        let mut p = Vec::new();
        if !self.root.is_dir() {
            p.push(format!("The shared folder \"{}\" doesn't exist.", self.root.display()));
        }
        if !self.ftp_enabled && !self.sftp_enabled {
            p.push("Turn on FTP, SFTP or both.".into());
        }
        if !self.allow_anonymous && !self.account_enabled {
            p.push("Allow anonymous logins, turn on the user account, or both.".into());
        }
        if self.account_enabled {
            if self.username.trim().is_empty() {
                p.push("Enter a username for the user account.".into());
            }
            if self.password_hash.is_empty() {
                p.push("Set a password for the user account.".into());
            }
        }
        if self.ftp_enabled && self.sftp_enabled && self.ftp_port == self.sftp_port {
            p.push("FTP and SFTP can't use the same port.".into());
        }
        if self.ftp_enabled && self.ftp_port == 0 {
            p.push("Choose a port for FTP.".into());
        }
        if self.sftp_enabled && self.sftp_port == 0 {
            p.push("Choose a port for SFTP.".into());
        }
        if self.bind_ip.parse::<std::net::Ipv4Addr>().is_err() {
            p.push("Choose a network adapter.".into());
        }
        if self.ftp_enabled {
            if self.passive_port_start == 0 || self.passive_port_start > self.passive_port_end {
                p.push("The passive port range must go from a lower to a higher port.".into());
            }
            let range = self.passive_port_start..=self.passive_port_end;
            if range.contains(&self.ftp_port) || (self.sftp_enabled && range.contains(&self.sftp_port)) {
                p.push("The passive port range overlaps the FTP or SFTP port.".into());
            }
            if !self.passive_ip.trim().is_empty() && self.passive_ip.trim().parse::<std::net::Ipv4Addr>().is_err() {
                p.push("The passive address must be an IPv4 address like 203.0.113.5, or left blank.".into());
            }
        }
        p
    }

    pub fn set_password(&mut self, password: &str) {
        self.password_hash = if password.is_empty() { String::new() } else { hash_password(password) };
    }
}

// ---------------------------------------------------------------------------------------------
// Where settings live
// ---------------------------------------------------------------------------------------------

const DATA_DIR_NAME: &str = "Ferry-data";
const SETTINGS_FILE: &str = "settings.json";

/// The folder for settings, keys and logs.
///
/// Ferry is portable: it keeps everything in a `Ferry-data` folder beside the exe. If that
/// folder can't be written (for example the exe is in Program Files), it falls back to
/// `%APPDATA%\Ferry`. `FERRY_DATA_DIR` overrides both.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("FERRY_DATA_DIR") {
        let dir = PathBuf::from(dir);
        let _ = fs::create_dir_all(&dir);
        return dir;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let dir = parent.join(DATA_DIR_NAME);
            if is_writable_dir(&dir) {
                return dir;
            }
        }
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("Ferry");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn is_writable_dir(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-test");
    let ok = fs::write(&probe, b"ok").is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

pub fn settings_path() -> PathBuf {
    data_dir().join(SETTINGS_FILE)
}

/// Loads saved settings, or the defaults if there are none (or they can't be read).
pub fn load() -> Settings {
    match fs::read_to_string(settings_path()) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => Settings::default(),
    }
}

/// Saves settings, writing a temporary file first so a crash can't leave half a file.
pub fn save(settings: &Settings) -> io::Result<()> {
    let path = settings_path();
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(settings).map_err(io::Error::other)?;
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &path)
}

// ---------------------------------------------------------------------------------------------
// Passwords
// ---------------------------------------------------------------------------------------------

const PBKDF2_ITERATIONS: u32 = 120_000;

/// Hashes a password with PBKDF2-HMAC-SHA256 and a random salt, so settings files never hold
/// the password itself.
pub fn hash_password(password: &str) -> String {
    use ring::rand::SecureRandom;
    let mut salt = [0u8; 16];
    ring::rand::SystemRandom::new().fill(&mut salt).expect("system random number generator failed");
    let mut out = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(PBKDF2_ITERATIONS).unwrap(),
        &salt,
        password.as_bytes(),
        &mut out,
    );
    format!("pbkdf2-sha256${}${}${}", PBKDF2_ITERATIONS, to_hex(&salt), to_hex(&out))
}

/// Checks a password against a hash made by [`hash_password`], in constant time.
pub fn verify_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 4 || parts[0] != "pbkdf2-sha256" {
        return false;
    }
    let (Ok(iterations), Some(salt), Some(hash)) = (parts[1].parse::<u32>(), from_hex(parts[2]), from_hex(parts[3])) else {
        return false;
    };
    let Some(iterations) = NonZeroU32::new(iterations) else {
        return false;
    };
    ring::pbkdf2::verify(ring::pbkdf2::PBKDF2_HMAC_SHA256, iterations, &salt, password.as_bytes(), &hash).is_ok()
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_round_trip() {
        let h = hash_password("correct horse");
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("Correct horse", &h));
        assert!(!verify_password("", &h));
        assert!(!verify_password("x", "garbage"));
    }

    #[test]
    fn defaults_are_valid_apart_from_folder() {
        let mut s = Settings::default();
        s.root = std::env::temp_dir();
        assert!(s.problems().is_empty(), "{:?}", s.problems());
    }

    #[test]
    fn account_needs_password() {
        let mut s = Settings::default();
        s.root = std::env::temp_dir();
        s.account_enabled = true;
        assert!(!s.problems().is_empty());
        s.set_password("pw");
        assert!(s.problems().is_empty());
    }

    #[test]
    fn old_settings_files_still_load() {
        let s: Settings = serde_json::from_str(r#"{"ftp_port": 2121}"#).unwrap();
        assert_eq!(s.ftp_port, 2121);
        assert_eq!(s.sftp_port, 2222);
    }
}
