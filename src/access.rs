//! Who may log in, what they may do, and keeping them inside the shared folder.

use crate::config::{Permissions, Settings, verify_password};
use std::io;
use std::path::{Component, Path, PathBuf};

/// The kind of user behind a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    Anonymous,
    Account(String),
}

impl Identity {
    pub fn display_name(&self, typed: &str) -> String {
        match self {
            Identity::Anonymous if is_anonymous_name(typed) => "anonymous".into(),
            Identity::Anonymous => format!("{typed} (anonymous)"),
            Identity::Account(name) => name.clone(),
        }
    }
}

/// True for the usernames FTP clients conventionally use for anonymous access.
pub fn is_anonymous_name(user: &str) -> bool {
    user.eq_ignore_ascii_case("anonymous") || user.eq_ignore_ascii_case("ftp")
}

/// A snapshot of the login rules, taken when the server starts.
#[derive(Debug, Clone)]
pub struct AccessPolicy {
    allow_anonymous: bool,
    anonymous_read_only: bool,
    account: Option<(String, String)>,
    permissions: Permissions,
}

impl AccessPolicy {
    pub fn from_settings(s: &Settings) -> Self {
        let account = if s.account_enabled && !s.username.trim().is_empty() && !s.password_hash.is_empty() {
            Some((s.username.trim().to_string(), s.password_hash.clone()))
        } else {
            None
        };
        AccessPolicy {
            allow_anonymous: s.allow_anonymous,
            anonymous_read_only: s.anonymous_read_only,
            account,
            permissions: s.permissions,
        }
    }

    fn is_account_name(&self, user: &str) -> bool {
        matches!(&self.account, Some((name, _)) if name.eq_ignore_ascii_case(user))
    }

    /// Checks a username and password. Anonymous names accept any password, including none.
    pub fn check_password(&self, user: &str, password: &str) -> Option<Identity> {
        if let Some((name, hash)) = &self.account {
            if name.eq_ignore_ascii_case(user) {
                return verify_password(password, hash).then(|| Identity::Account(name.clone()));
            }
        }
        if self.allow_anonymous && is_anonymous_name(user) {
            return Some(Identity::Anonymous);
        }
        None
    }

    /// Checks a login that offers no password at all (SFTP "none" authentication).
    pub fn check_no_password(&self, user: &str) -> Option<Identity> {
        (self.allow_anonymous && is_anonymous_name(user) && !self.is_account_name(user)).then_some(Identity::Anonymous)
    }

    /// Works out the identity of a user who has already logged in.
    pub fn identify(&self, user: &str) -> Identity {
        match &self.account {
            Some((name, _)) if name.eq_ignore_ascii_case(user) => Identity::Account(name.clone()),
            _ => Identity::Anonymous,
        }
    }

    pub fn permissions(&self, who: &Identity) -> Permissions {
        match who {
            Identity::Anonymous if self.anonymous_read_only => Permissions {
                download: self.permissions.download,
                ..Permissions::READ_ONLY
            },
            _ => self.permissions,
        }
    }
}

/// Maps client paths like `/photos/2024/a.jpg` onto the shared folder, and refuses anything
/// that would end up outside it (`..`, drive letters, links pointing elsewhere).
#[derive(Debug, Clone)]
pub struct Jail {
    root: PathBuf,
    canonical_root: PathBuf,
}

impl Jail {
    pub fn new(root: &Path) -> io::Result<Self> {
        let canonical_root = root.canonicalize()?;
        Ok(Jail { root: root.to_path_buf(), canonical_root })
    }

    /// Normalises a client path (relative to `cwd`) into a clean absolute virtual path that
    /// always starts with `/`.
    pub fn normalize(cwd: &str, path: &str) -> String {
        let path = path.replace('\\', "/");
        let joined = if path.starts_with('/') { path } else { format!("{cwd}/{path}") };
        let mut parts: Vec<&str> = Vec::new();
        for part in joined.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        format!("/{}", parts.join("/"))
    }

    /// Turns a normalised virtual path into a real path inside the shared folder.
    pub fn real_path(&self, virtual_path: &str) -> io::Result<PathBuf> {
        let mut real = self.root.clone();
        for part in virtual_path.split('/').filter(|p| !p.is_empty()) {
            let piece = Path::new(part);
            let mut comps = piece.components();
            match (comps.next(), comps.next()) {
                (Some(Component::Normal(name)), None) if !part.contains(':') => real.push(name),
                _ => return Err(io::Error::new(io::ErrorKind::PermissionDenied, "invalid path")),
            }
        }
        self.check_inside(&real)?;
        Ok(real)
    }

    /// Makes sure a real path (or, if it doesn't exist yet, its parent) resolves inside the
    /// shared folder, so links and junctions can't be used to escape it.
    fn check_inside(&self, real: &Path) -> io::Result<()> {
        let mut probe = real.to_path_buf();
        loop {
            match probe.canonicalize() {
                Ok(c) => {
                    return if c.starts_with(&self.canonical_root) {
                        Ok(())
                    } else {
                        Err(io::Error::new(io::ErrorKind::PermissionDenied, "outside the shared folder"))
                    };
                }
                Err(_) => {
                    if !probe.pop() {
                        return Err(io::Error::new(io::ErrorKind::NotFound, "not found"));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::hash_password;

    fn policy(anon: bool, ro: bool, account: bool) -> AccessPolicy {
        let mut s = Settings::default();
        s.allow_anonymous = anon;
        s.anonymous_read_only = ro;
        s.account_enabled = account;
        s.username = "Luke".into();
        s.password_hash = hash_password("secret");
        AccessPolicy::from_settings(&s)
    }

    #[test]
    fn anonymous_rules() {
        let p = policy(true, false, false);
        assert_eq!(p.check_password("anonymous", ""), Some(Identity::Anonymous));
        assert_eq!(p.check_password("FTP", "me@example.com"), Some(Identity::Anonymous));
        assert_eq!(p.check_password("bob", "x"), None);
        assert_eq!(p.check_no_password("anonymous"), Some(Identity::Anonymous));
        let p = policy(false, false, true);
        assert_eq!(p.check_password("anonymous", ""), None);
        assert_eq!(p.check_no_password("anonymous"), None);
    }

    #[test]
    fn account_rules() {
        let p = policy(true, false, true);
        assert_eq!(p.check_password("luke", "secret"), Some(Identity::Account("Luke".into())));
        assert_eq!(p.check_password("Luke", "wrong"), None);
        assert_eq!(p.check_no_password("Luke"), None);
    }

    #[test]
    fn anonymous_read_only() {
        let p = policy(true, true, true);
        assert_eq!(p.permissions(&Identity::Anonymous), Permissions::READ_ONLY);
        assert_eq!(p.permissions(&Identity::Account("Luke".into())), Permissions::FULL);
    }

    #[test]
    fn normalize_paths() {
        assert_eq!(Jail::normalize("/", "a/b"), "/a/b");
        assert_eq!(Jail::normalize("/a", "../../.."), "/");
        assert_eq!(Jail::normalize("/a", "/x/./y/../z"), "/x/z");
        assert_eq!(Jail::normalize("/", "a\\b"), "/a/b");
    }

    #[test]
    fn jail_blocks_escape() {
        let dir = std::env::temp_dir().join(format!("ferry-jail-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("inside")).unwrap();
        let jail = Jail::new(&dir).unwrap();
        assert!(jail.real_path("/inside").is_ok());
        assert!(jail.real_path("/inside/new-file.txt").is_ok());
        assert!(jail.real_path("/C:").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/", dir.join("escape")).unwrap();
            assert!(jail.real_path("/escape/etc").is_err());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
