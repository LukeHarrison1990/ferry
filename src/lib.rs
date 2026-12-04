//! Ferry: a tiny portable FTP, FTPS and SFTP server.
//!
//! The server engine lives in this library so that the GUI (`ferry.exe`) and the
//! headless command line version (`ferry-cli`) share exactly the same code.

pub mod access;
pub mod config;
pub mod engine;
pub mod ftp;
pub mod keys;
pub mod netif;
pub mod sftp;
pub mod state;

pub const APP_NAME: &str = "Ferry";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
