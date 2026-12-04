#!/usr/bin/env python3
"""End-to-end tests for Ferry using real FTP, FTPS and SFTP clients.

Starts `ferry-cli` with different settings and talks to it with Python's ftplib,
paramiko, OpenSSH's sftp and curl.

    cargo build --bin ferry-cli
    pip install paramiko
    python3 tests/integration_test.py [path/to/ferry-cli]
"""

import ftplib
import io
import os
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import time
import traceback

import paramiko

HERE = os.path.dirname(os.path.abspath(__file__))
CLI = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "..", "target", "debug", "ferry-cli")
FTP_PORT, SFTP_PORT = 2121, 2222
results = []


class Server:
    def __init__(self, *args, data_dir=None):
        self.root = tempfile.mkdtemp(prefix="ferry-root-")
        self.data = data_dir or tempfile.mkdtemp(prefix="ferry-data-")
        with open(os.path.join(self.root, "hello.txt"), "w") as f:
            f.write("hello from ferry\n")
        os.mkdir(os.path.join(self.root, "sub"))
        with open(os.path.join(self.root, "sub", "big.bin"), "wb") as f:
            f.write(os.urandom(3 * 1024 * 1024 + 17))
        env = dict(os.environ, FERRY_DATA_DIR=self.data)
        cmd = [CLI, "--root", self.root, "--ip", "127.0.0.1", "--ftp-port", str(FTP_PORT),
               "--sftp-port", str(SFTP_PORT), "--passive", "50000-50020", *args]
        self.proc = subprocess.Popen(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        self.output = ""
        deadline = time.time() + 15
        while time.time() < deadline:
            line = self.proc.stdout.readline()
            self.output += line
            if "Press Ctrl+C" in line or self.proc.poll() is not None:
                break
        if self.proc.poll() is not None:
            self.output += self.proc.stdout.read()

    def started(self):
        return self.proc.poll() is None

    def log(self):
        # Let the server finish writing, then collect what it printed.
        time.sleep(0.4)
        os.set_blocking(self.proc.stdout.fileno(), False)
        try:
            more = self.proc.stdout.read()
            if more:
                self.output += more
        except (TypeError, BlockingIOError):
            pass
        return self.output

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            self.proc.wait(5)
        shutil.rmtree(self.root, ignore_errors=True)


def check(name, fn):
    try:
        fn()
        results.append((name, True, ""))
        print(f"  PASS  {name}")
    except Exception as e:  # noqa: BLE001
        results.append((name, False, repr(e)))
        print(f"  FAIL  {name}: {e!r}")
        traceback.print_exc(limit=2)


def expect_error(fn, *errors):
    try:
        fn()
    except errors:
        return
    raise AssertionError("expected an error but the operation succeeded")


def ftp(user="anonymous", password="", tls=False, passive=True):
    f = ftplib.FTP_TLS() if tls else ftplib.FTP()
    if tls:
        f.context = ssl._create_unverified_context()
    f.connect("127.0.0.1", FTP_PORT, timeout=10)
    if tls:
        f.auth()
    f.login(user, password)
    if tls:
        f.prot_p()
    f.set_pasv(passive)
    return f


def sftp(user, password):
    t = paramiko.Transport(("127.0.0.1", SFTP_PORT))
    t.connect(username=user, password=password)
    return t, paramiko.SFTPClient.from_transport(t)


def ftp_get(f, path):
    buf = io.BytesIO()
    f.retrbinary(f"RETR {path}", buf.write)
    return buf.getvalue()


# ---------------------------------------------------------------------------------------------
print("\n== Full access: anonymous + account, FTPS optional")
s = Server("--anonymous", "--user", "luke", "--password", "s3cret")
assert s.started(), s.output


def anon_ftp_basics():
    f = ftp()
    assert "hello.txt" in f.nlst()
    assert ftp_get(f, "hello.txt") == b"hello from ferry\n"
    f.storbinary("STOR up.txt", io.BytesIO(b"uploaded"))
    assert open(os.path.join(s.root, "up.txt"), "rb").read() == b"uploaded"
    f.mkd("newdir")
    f.rename("up.txt", "newdir/moved.txt")
    assert os.path.exists(os.path.join(s.root, "newdir", "moved.txt"))
    f.delete("newdir/moved.txt")
    f.rmd("newdir")
    f.quit()


def anon_any_password():
    ftp("anonymous", "someone@example.com").quit()
    ftp("ftp", "").quit()


def account_login():
    f = ftp("luke", "s3cret")
    f.cwd("sub")
    data = ftp_get(f, "big.bin")
    assert data == open(os.path.join(s.root, "sub", "big.bin"), "rb").read()
    f.quit()


def account_case_insensitive_user():
    ftp("LUKE", "s3cret").quit()


def bad_password():
    expect_error(lambda: ftp("luke", "nope"), ftplib.error_perm)
    expect_error(lambda: ftp("bob", "x"), ftplib.error_perm)


def active_mode():
    f = ftp(passive=False)
    assert ftp_get(f, "hello.txt") == b"hello from ferry\n"
    f.quit()


def ftps_explicit():
    f = ftp("luke", "s3cret", tls=True)
    f.storbinary("STOR tls.txt", io.BytesIO(b"secure"))
    assert ftp_get(f, "tls.txt") == b"secure"
    f.delete("tls.txt")
    f.quit()


def ftp_cannot_escape():
    f = ftp()
    expect_error(lambda: f.cwd("../../.."), ftplib.error_perm)
    assert f.pwd() == "/"
    expect_error(lambda: ftp_get(f, "../../etc/passwd"), ftplib.error_perm, ftplib.error_temp)
    f.quit()


def resume_download():
    f = ftp()
    buf = io.BytesIO()
    f.retrbinary("RETR hello.txt", buf.write, rest=6)
    assert buf.getvalue() == b"from ferry\n", buf.getvalue()
    f.quit()


def sftp_account():
    t, c = sftp("luke", "s3cret")
    assert "hello.txt" in c.listdir("/")
    with c.open("/hello.txt") as fh:
        assert fh.read() == b"hello from ferry\n"
    big = open(os.path.join(s.root, "sub", "big.bin"), "rb").read()
    with c.open("/sub/big.bin") as fh:
        fh.prefetch()
        assert fh.read() == big
    c.putfo(io.BytesIO(b"x" * 100000), "/sftp-up.bin")
    assert os.path.getsize(os.path.join(s.root, "sftp-up.bin")) == 100000
    c.utime("/sftp-up.bin", (1600000000, 1600000000))
    assert int(os.path.getmtime(os.path.join(s.root, "sftp-up.bin"))) == 1600000000
    assert c.stat("/sftp-up.bin").st_size == 100000
    c.mkdir("/sdir")
    c.rename("/sftp-up.bin", "/sdir/renamed.bin")
    c.remove("/sdir/renamed.bin")
    c.rmdir("/sdir")
    assert c.normalize("../../..") == "/"
    t.close()


def sftp_anonymous_password():
    t, c = sftp("anonymous", "anything")
    assert "hello.txt" in c.listdir(".")
    t.close()


def sftp_bad_password():
    expect_error(lambda: sftp("luke", "wrong"), paramiko.AuthenticationException)
    expect_error(lambda: sftp("mallory", "x"), paramiko.AuthenticationException)


def sftp_cannot_escape():
    t, c = sftp("luke", "s3cret")
    expect_error(lambda: c.open("/../../../etc/passwd").read(), IOError)
    names = c.listdir("/../..")
    assert "hello.txt" in names, names
    t.close()


def openssh_sftp_anonymous_no_password():
    batch = os.path.join(s.data, "batch.txt")
    with open(batch, "w") as f:
        f.write("ls\nget hello.txt " + os.path.join(s.data, "got.txt") + "\n")
    r = subprocess.run(["sftp", "-b", batch, "-P", str(SFTP_PORT), "-o", "StrictHostKeyChecking=no",
                        "-o", "UserKnownHostsFile=/dev/null", "-o", "BatchMode=yes", "anonymous@127.0.0.1"],
                       capture_output=True, text=True, timeout=30)
    assert r.returncode == 0, r.stderr
    assert open(os.path.join(s.data, "got.txt")).read() == "hello from ferry\n"


def openssh_no_shell():
    r = subprocess.run(["ssh", "-p", str(SFTP_PORT), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
                        "-o", "BatchMode=yes", "anonymous@127.0.0.1", "echo", "pwned"], capture_output=True, text=True, timeout=30)
    assert "pwned" not in r.stdout


def curl_ftp_and_sftp():
    r = subprocess.run(["curl", "-s", f"ftp://127.0.0.1:{FTP_PORT}/hello.txt"], capture_output=True, text=True, timeout=20)
    assert r.stdout == "hello from ferry\n", r
    r = subprocess.run(["curl", "-s", "-k", "--insecure", "-u", "luke:s3cret", f"sftp://127.0.0.1:{SFTP_PORT}/hello.txt"],
                       capture_output=True, text=True, timeout=20)
    assert r.stdout == "hello from ferry\n", r
    r = subprocess.run(["curl", "-s", "--ssl-reqd", "-k", "-u", "luke:s3cret", f"ftp://127.0.0.1:{FTP_PORT}/hello.txt"],
                       capture_output=True, text=True, timeout=20)
    assert r.stdout == "hello from ferry\n", r


def lftp_mirror():
    out = os.path.join(s.data, "mirror")
    r = subprocess.run(["lftp", "-e", f"set ssl:verify-certificate no; mirror / {out}; bye", "-u", "luke,s3cret",
                        f"ftp://127.0.0.1:{FTP_PORT}"], capture_output=True, text=True, timeout=60)
    assert r.returncode == 0, r.stderr
    assert os.path.getsize(os.path.join(out, "sub", "big.bin")) == 3 * 1024 * 1024 + 17


def links_cannot_escape():
    os.symlink("/etc", os.path.join(s.root, "escape"))
    try:
        f = ftp()
        expect_error(lambda: ftp_get(f, "escape/hostname"), ftplib.error_perm, ftplib.error_temp)
        f.quit()
        t, c = sftp("luke", "s3cret")
        expect_error(lambda: c.open("/escape/hostname").read(), IOError)
        expect_error(lambda: c.listdir("/escape"), IOError)
        t.close()
    finally:
        os.remove(os.path.join(s.root, "escape"))


def bad_tls_data_connection_does_not_crash():
    # Ask for a protected data connection, then talk plain text on it instead of TLS.
    f = ftp("luke", "s3cret", tls=True)
    f.sendcmd("TYPE I")
    host, port = ftplib.parse227(f.sendcmd("PASV"))
    raw = socket.create_connection((host, port), timeout=5)
    f.putcmd("RETR hello.txt")
    raw.sendall(b"this is not a TLS handshake\r\n" * 20)
    raw.close()
    time.sleep(1)
    # The server must still be alive and serving.
    g = ftp()
    assert ftp_get(g, "hello.txt") == b"hello from ferry\n"
    g.quit()
    assert s.started()


def activity_is_logged():
    log = s.log()
    for needle in ["logged in from 127.0.0.1", "uploaded /up.txt", "downloaded", "login refused", "SFTP: luke logged in"]:
        assert needle in log, f"missing {needle!r} in log"


for name, fn in [("anonymous FTP: list, get, put, mkdir, rename, delete", anon_ftp_basics),
                 ("anonymous FTP accepts any password", anon_any_password),
                 ("account FTP login and 3 MB download", account_login),
                 ("usernames aren't case-sensitive", account_case_insensitive_user),
                 ("wrong passwords and unknown users refused", bad_password),
                 ("active mode (PORT) works", active_mode),
                 ("FTPS explicit TLS with protected data", ftps_explicit),
                 ("FTP can't leave the shared folder", ftp_cannot_escape),
                 ("FTP resume (REST) works", resume_download),
                 ("SFTP account: list, get, put, utime, mkdir, rename, delete", sftp_account),
                 ("SFTP anonymous with any password", sftp_anonymous_password),
                 ("SFTP wrong passwords refused", sftp_bad_password),
                 ("SFTP can't leave the shared folder", sftp_cannot_escape),
                 ("OpenSSH sftp anonymous with no password", openssh_sftp_anonymous_no_password),
                 ("no shell or command execution over SSH", openssh_no_shell),
                 ("curl FTP, FTPS and SFTP downloads", curl_ftp_and_sftp),
                 ("lftp mirror of the whole share", lftp_mirror),
                 ("links pointing outside the share are refused", links_cannot_escape),
                 ("a broken TLS data connection doesn't crash the server", bad_tls_data_connection_does_not_crash),
                 ("activity log records logins and transfers", activity_is_logged)]:
    check(name, fn)
s.stop()

# ---------------------------------------------------------------------------------------------
print("\n== Anonymous read-only, account full")
s = Server("--anonymous", "--anonymous-read-only", "--user", "luke", "--password", "pw")


def anon_read_only():
    f = ftp()
    assert ftp_get(f, "hello.txt")
    expect_error(lambda: f.storbinary("STOR nope.txt", io.BytesIO(b"x")), ftplib.error_perm)
    expect_error(lambda: f.delete("hello.txt"), ftplib.error_perm)
    expect_error(lambda: f.mkd("x"), ftplib.error_perm)
    f.quit()
    t, c = sftp("anonymous", "")
    expect_error(lambda: c.putfo(io.BytesIO(b"x"), "/nope.txt"), IOError)
    expect_error(lambda: c.remove("/hello.txt"), IOError)
    t.close()
    assert os.path.exists(os.path.join(s.root, "hello.txt"))
    assert not os.path.exists(os.path.join(s.root, "nope.txt"))


def account_still_writes():
    f = ftp("luke", "pw")
    f.storbinary("STOR ok.txt", io.BytesIO(b"x"))
    f.quit()


check("anonymous users can only download", anon_read_only)
check("the account can still upload", account_still_writes)
s.stop()

# ---------------------------------------------------------------------------------------------
print("\n== Account only, read-only, FTPS required")
s = Server("--no-anonymous", "--user", "luke", "--password", "pw", "--read-only", "--ftps", "required")


def no_anonymous():
    expect_error(lambda: ftp("anonymous", "", tls=True), ftplib.error_perm)
    expect_error(lambda: sftp("anonymous", ""), paramiko.AuthenticationException)


def tls_required():
    expect_error(lambda: ftp("luke", "pw"), ftplib.error_perm)
    ftp("luke", "pw", tls=True).quit()


def read_only_everyone():
    t, c = sftp("luke", "pw")
    expect_error(lambda: c.putfo(io.BytesIO(b"x"), "/nope.txt"), IOError)
    expect_error(lambda: c.mkdir("/d"), IOError)
    assert c.open("/hello.txt").read() == b"hello from ferry\n"
    t.close()


check("anonymous turned off for FTP and SFTP", no_anonymous)
check("plain FTP refused when TLS is required", tls_required)
check("read-only applies to the account", read_only_everyone)
s.stop()

# ---------------------------------------------------------------------------------------------
print("\n== Start-up problems")


def port_in_use():
    blocker = socket.socket()
    blocker.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    blocker.bind(("127.0.0.1", FTP_PORT))
    blocker.listen()
    try:
        srv = Server("--anonymous")
        out = srv.log()
        ok = not srv.started() and "already in use" in out
        srv.stop()
        assert ok, out
    finally:
        blocker.close()


def keys_are_kept():
    data = tempfile.mkdtemp(prefix="ferry-data-")
    a = Server("--anonymous", data_dir=data)
    fp1 = [line for line in a.output.splitlines() if line.strip().startswith("SFTP host key:")]
    a.stop()
    b = Server("--anonymous", data_dir=data)
    fp2 = [line for line in b.output.splitlines() if line.strip().startswith("SFTP host key:")]
    b.stop()
    assert fp1 and fp1 == fp2, (fp1, fp2)


def nothing_enabled():
    srv = Server("--no-anonymous")
    out = srv.log()
    ok = not srv.started() and "Allow anonymous logins" in out
    srv.stop()
    assert ok, out


check("a busy port gives a clear message", port_in_use)
check("host key and certificate are reused between runs", keys_are_kept)
check("refuses to start with no way to log in", nothing_enabled)

# ---------------------------------------------------------------------------------------------
failed = [r for r in results if not r[1]]
print(f"\n{len(results) - len(failed)} of {len(results)} checks passed")
sys.exit(1 if failed else 0)
