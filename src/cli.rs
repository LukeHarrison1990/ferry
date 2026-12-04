//! ferry-cli: the same server without a window, for scripts, servers and testing.
//!
//! With no options it uses the settings saved by the Ferry window. Options override them
//! for this run only.

use ferry::config::{self, FtpsMode, Permissions};
use ferry::engine::Engine;
use ferry::state::Shared;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
ferry-cli - tiny FTP, FTPS and SFTP server

USAGE:
    ferry-cli [OPTIONS]

With no options, the settings saved by the Ferry window are used.

OPTIONS:
    --root <FOLDER>          Folder to share
    --ip <ADDRESS>           IPv4 address to listen on (default 0.0.0.0 = all adapters)
    --ftp-port <PORT>        FTP port (default 21)
    --sftp-port <PORT>       SFTP port (default 2222)
    --no-ftp                 Don't run the FTP server
    --no-sftp                Don't run the SFTP server
    --ftps <off|optional|required>
                             FTP over TLS (default optional)
    --anonymous              Allow anonymous logins
    --no-anonymous           Don't allow anonymous logins
    --anonymous-read-only    Anonymous users can only download
    --user <NAME>            Enable a user account with this name
    --password <PASSWORD>    Password for --user
    --read-only              Everyone can only download
    --passive <FROM-TO>      Passive port range (default 50000-50100)
    --passive-ip <ADDRESS>   Address to advertise for passive mode (e.g. your public IP)
    --list-adapters          Show network adapters and exit
    -h, --help               Show this help
    -V, --version            Show the version
";

fn main() -> ExitCode {
    let mut s = config::load();
    let mut args = std::env::args().skip(1);
    let mut password: Option<String> = None;

    while let Some(arg) = args.next() {
        let mut value = |name: &str| -> Result<String, String> { args.next().ok_or_else(|| format!("{name} needs a value")) };
        let r: Result<(), String> = (|| {
            match arg.as_str() {
                "-h" | "--help" => {
                    print!("{HELP}");
                    std::process::exit(0);
                }
                "-V" | "--version" => {
                    println!("ferry-cli {}", ferry::APP_VERSION);
                    std::process::exit(0);
                }
                "--list-adapters" => {
                    for a in ferry::netif::list() {
                        println!("{:<16} {}", a.ip, a.label());
                    }
                    std::process::exit(0);
                }
                "--root" => s.root = PathBuf::from(value("--root")?),
                "--ip" => s.bind_ip = value("--ip")?,
                "--ftp-port" => s.ftp_port = value("--ftp-port")?.parse().map_err(|_| "bad --ftp-port")?,
                "--sftp-port" => s.sftp_port = value("--sftp-port")?.parse().map_err(|_| "bad --sftp-port")?,
                "--no-ftp" => s.ftp_enabled = false,
                "--no-sftp" => s.sftp_enabled = false,
                "--ftps" => {
                    s.ftps = match value("--ftps")?.to_lowercase().as_str() {
                        "off" => FtpsMode::Off,
                        "optional" => FtpsMode::Optional,
                        "required" => FtpsMode::Required,
                        other => return Err(format!("unknown --ftps mode \"{other}\"")),
                    }
                }
                "--anonymous" => s.allow_anonymous = true,
                "--no-anonymous" => s.allow_anonymous = false,
                "--anonymous-read-only" => s.anonymous_read_only = true,
                "--user" => {
                    s.username = value("--user")?;
                    s.account_enabled = true;
                }
                "--password" => password = Some(value("--password")?),
                "--read-only" => s.permissions = Permissions::READ_ONLY,
                "--passive" => {
                    let v = value("--passive")?;
                    let (a, b) = v.split_once('-').ok_or("--passive needs FROM-TO")?;
                    s.passive_port_start = a.trim().parse().map_err(|_| "bad --passive")?;
                    s.passive_port_end = b.trim().parse().map_err(|_| "bad --passive")?;
                }
                "--passive-ip" => s.passive_ip = value("--passive-ip")?,
                other => return Err(format!("unknown option \"{other}\" (try --help)")),
            }
            Ok(())
        })();
        if let Err(e) = r {
            eprintln!("ferry-cli: {e}");
            return ExitCode::from(2);
        }
    }
    if let Some(p) = password {
        s.set_password(&p);
    }

    let shared = Shared::new();
    shared.set_echo_stdout(true);
    let mut engine = match Engine::new(shared) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("ferry-cli: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = engine.start(&s) {
        eprintln!("ferry-cli: {e}");
        return ExitCode::FAILURE;
    }
    if let Some(info) = engine.info() {
        for a in info.ftp_addresses.iter().chain(&info.sftp_addresses) {
            println!("  {a}");
        }
        if let Some(fp) = &info.sftp_fingerprint {
            println!("  SFTP host key: {fp}");
        }
        if let Some(fp) = &info.ftps_fingerprint {
            println!("  FTPS certificate SHA-256: {fp}");
        }
    }
    println!("Press Ctrl+C to stop.");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        engine.check_health();
        if !engine.is_running() {
            return ExitCode::FAILURE;
        }
    }
}
