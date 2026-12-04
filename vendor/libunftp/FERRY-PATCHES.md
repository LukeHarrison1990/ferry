# Ferry's changes to libunftp 0.25.1

This is libunftp 0.25.1 from crates.io (Apache-2.0, see LICENSE) with two small fixes in
`src/server/datachan.rs`, each marked with a "Ferry patch" comment:

1. A TLS handshake that fails on an FTPS data connection no longer panics (it called
   `.unwrap()`), which could stop the whole server. The transfer now fails with an error.
2. After an FTPS upload the server answers the client's TLS `close_notify` with its own, so
   strict clients (for example Python's `ftplib`) see a clean shutdown instead of an error.

Tests, examples and repository housekeeping files were left out to keep the download small.
