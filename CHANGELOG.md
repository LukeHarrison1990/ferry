# Changelog

## 1.0.0 - 2026-12-04

First release.

- FTP, explicit FTPS (optional or required) and SFTP from one small portable exe.
- Anonymous logins (any password, or none for SFTP) and/or a named account with a
  password stored as a PBKDF2 hash.
- Choose the network adapter to listen on, or all of them.
- Permissions for download, upload, delete/rename/overwrite and creating folders, with an
  optional read-only mode for anonymous users.
- Passive and active FTP, configurable passive port range and advertised address, resume
  (REST) and MLSD/MLST listings.
- Self-signed FTPS certificate (valid 20 years) and Ed25519 SFTP host key made on first run
  and reused after that, with fingerprints shown in the window.
- Live list of connected users and transfers, activity log with filter, copy and optional
  log file.
- Clear messages for busy ports, missing folders and other start-up problems.
- Slows down repeated failed logins.
- `ferry-cli` for running the same server without a window.
