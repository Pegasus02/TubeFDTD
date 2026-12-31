//! Windows OpenSSH transport. The application owns the command templates, the OS
//! owns user authentication. Never return OpenSSH's raw stderr or configuration.
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempPath;

#[derive(Clone)]
pub struct Ssh {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub fingerprint: String,
}

const BAD_PIN: &str = "HOST_KEY:主机密钥与可信指纹不一致，请通过独立渠道复核";
const BAD_PROFILE: &str = "CONFIG:检查 SSH 别名、主机、端口及用户名";
const NO_SSH: &str = "SSH_CLIENT:请检查系统 OpenSSH 客户端与本机执行权限";
const BAD_PATH: &str = "PERMISSION:请检查传输目录、文件权限与相对路径";
const TIMEOUT: &str = "NETWORK:连接中断或超时，请恢复连接后查询原任务";
const LIMIT: &str = "BUDGET:传输大小超出工作台限制";
const MIB: u64 = 1024 * 1024;
const OPTIONS: &[&str] = &[
    "BatchMode=yes",
    "PreferredAuthentications=publickey",
    "PasswordAuthentication=no",
    "KbdInteractiveAuthentication=no",
    "ProxyCommand=none",
    "PermitLocalCommand=no",
    "RemoteCommand=none",
    "KnownHostsCommand=none",
    "StrictHostKeyChecking=yes",
    "UpdateHostKeys=no",
    "GlobalKnownHostsFile=none",
    "VerifyHostKeyDNS=no",
    "HostKeyAlias=tube-pinned",
    "ForwardAgent=no",
    "ForwardX11=no",
    "ClearAllForwardings=yes",
    "CanonicalizeHostname=no",
    "ControlMaster=no",
    "ControlPath=none",
    "ConnectTimeout=8",
    "ConnectionAttempts=1",
    "ServerAliveInterval=5",
    "ServerAliveCountMax=2",
    "RequestTTY=no",
    "LogLevel=ERROR",
];

fn program(name: &str) -> Result<PathBuf, String> {
    #[cfg(windows)]
    let base =
        PathBuf::from(std::env::var_os("SystemRoot").ok_or(NO_SSH)?).join("System32/OpenSSH");
    #[cfg(not(windows))]
    let base = PathBuf::from("/usr/bin");
    if !base.is_absolute() {
        return Err(NO_SSH.into());
    }
    Ok(base.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
}

fn command(name: &str) -> Result<Command, String> {
    let mut cmd = Command::new(program(name)?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.env_remove("SSH_ASKPASS")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env_remove("DISPLAY");
    Ok(cmd)
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !s.contains("..")
}

fn failure(stderr: &[u8], sftp: bool, code: Option<i32>) -> String {
    let msg = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let has = |terms: &[&str]| terms.iter().any(|s| msg.contains(s));
    let detail = if has(&[
        "host key verification",
        "host identification has changed",
        "no matching host key",
        "strict checking",
        "host key is not known",
    ]) {
        BAD_PIN
    } else if has(&[
        "permission denied (",
        "authentication failed",
        "no supported authentication",
        "bad permissions",
        "sign_and_send_pubkey",
        "too many authentication",
        "load key ",
    ]) {
        "SSH_AUTH:系统 SSH 公钥认证失败，请检查用户名、SSH 配置及密钥代理"
    } else if has(&[
        "permission denied",
        "access denied",
        "read-only file system",
    ]) {
        BAD_PATH
    } else if has(&[
        "bad configuration",
        "unsupported option",
        "bad config",
        "invalid argument",
        "bad owner",
        "unknown configuration",
        "bad ssh",
        "invalid config",
    ]) {
        BAD_PROFILE
    } else if has(&[
        "timed out",
        "connection refused",
        "could not resolve",
        "no route",
        "connection reset",
        "connection closed",
        "network is unreachable",
        "broken pipe",
        "connection lost",
    ]) || code == Some(255)
    {
        TIMEOUT
    } else if sftp {
        "INCOMPLETE:SFTP 传输未完成，请检查工作目录、文件与配额"
    } else {
        "REMOTE:远端命令未成功退出，请检查解释器与 Slurm 环境"
    };
    detail.to_owned()
}

fn reader(stream: impl Read + Send + 'static, max: u64) -> mpsc::Receiver<Result<Vec<u8>, String>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut data = Vec::new();
        let result = match stream.take(max + 1).read_to_end(&mut data) {
            Err(_) => Err(TIMEOUT.to_owned()),
            Ok(_) if data.len() as u64 > max => Err(LIMIT.to_owned()),
            Ok(_) => Ok(data),
        };
        let _ = tx.send(result);
    });
    rx
}

// Pipes are drained concurrently. No unlimited output, no indefinitely blocking
// stdin write, and on timeout only the local client we just created is stopped.
fn run(
    cmd: &mut Command,
    input: &[u8],
    timeout: Duration,
    downloads: &[PathBuf],
    sftp: bool,
) -> Result<Vec<u8>, String> {
    if input.len() as u64 > MIB {
        return Err(LIMIT.into());
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| NO_SSH)?;
    let stdout = reader(child.stdout.take().unwrap(), 4 * MIB);
    let stderr = reader(child.stderr.take().unwrap(), 256 * 1024);
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_owned();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(stdin.write_all(&input).is_ok());
    });
    let start = Instant::now();
    let status = loop {
        let stop = if start.elapsed() >= timeout {
            Some(TIMEOUT)
        } else if !within_budget(downloads, 32 * MIB) {
            Some(LIMIT)
        } else {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => None,
                Err(_) => Some(TIMEOUT),
            }
        };
        if let Some(error) = stop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
        thread::sleep(Duration::from_millis(25));
    };
    let drain = Duration::from_secs(1);
    let err = stderr.recv_timeout(drain).map_err(|_| TIMEOUT)??;
    let bytes = stdout.recv_timeout(drain).map_err(|_| TIMEOUT)??;
    if !status.success() {
        return Err(failure(&err, sftp, status.code()));
    }
    if !rx.recv_timeout(drain).unwrap_or(false) {
        return Err(TIMEOUT.into());
    }
    if !within_budget(downloads, 32 * MIB) {
        return Err(LIMIT.into());
    }
    Ok(bytes)
}

fn within_budget(paths: &[PathBuf], limit: u64) -> bool {
    let mut total = 0u64;
    for file in paths {
        match fs::symlink_metadata(file) {
            Ok(m) if m.is_file() => total = total.saturating_add(m.len()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            _ => return false,
        }
        if total > limit {
            return false;
        }
    }
    true
}

// SFTP batch mode also accepts local shell commands, wildcards and special
// prefixes. Restrict it to our literal paths and fixed operations.
fn check_batch(cwd: &Path, batch: &str) -> Result<Vec<PathBuf>, String> {
    check_transfers(cwd, batch, false)
}

fn check_transfers(cwd: &Path, batch: &str, resume: bool) -> Result<Vec<PathBuf>, String> {
    let mut uploads = vec![];
    let mut downloads = vec![];
    let root = cwd.canonicalize().map_err(|_| BAD_PATH)?;
    if batch.is_empty() || batch.len() > 1024 * 1024 {
        return Err(BAD_PATH.into());
    }
    for line in batch.lines() {
        if line.len() > 2048 || line.bytes().any(|b| b.is_ascii_control()) {
            return Err(BAD_PATH.into());
        }
        let parts = line.split_ascii_whitespace().collect::<Vec<_>>();
        for path in parts.iter().skip(1) {
            if path.starts_with('-')
                || path.split('/').any(|p| {
                    p.is_empty()
                        || p == "."
                        || p == ".."
                        || p.ends_with('.')
                        || !p
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
            {
                return Err(BAD_PATH.into());
            }
        }
        let (name, put) = match parts.as_slice() {
            ["cd" | "mkdir", _] => continue,
            ["put", file] | ["put", file, _] => (*file, true),
            ["get", _, file] => (*file, false),
            ["reget", _, file] if resume => (*file, false),
            ["get", file] => (file.rsplit('/').next().ok_or(BAD_PATH)?, false),
            _ => return Err(BAD_PATH.into()),
        };
        let local = cwd.join(name);
        let parent = local
            .parent()
            .ok_or(BAD_PATH)?
            .canonicalize()
            .map_err(|_| BAD_PATH)?;
        if !parent.starts_with(&root) {
            return Err(BAD_PATH.into());
        }
        if put {
            if !fs::symlink_metadata(&local).is_ok_and(|m| m.is_file())
                || !local
                    .canonicalize()
                    .map_err(|_| BAD_PATH)?
                    .starts_with(&root)
            {
                return Err(BAD_PATH.into());
            }
            uploads.push(local);
        } else {
            let acceptable = if parts[0] == "reget" {
                fs::symlink_metadata(&local).is_ok_and(|m| m.is_file())
                    && local.canonicalize().map_err(|_| BAD_PATH)? == root.join(name)
            } else {
                !fs::symlink_metadata(&local).is_ok()
            };
            if !acceptable || downloads.contains(&local) {
                return Err(BAD_PATH.into());
            }
            downloads.push(local);
        }
    }
    if !within_budget(&uploads, 128 * MIB) {
        return Err(LIMIT.into());
    }
    Ok(downloads)
}

struct HostKey {
    // Windows clients reject the original writable tempfile handle. Reopen
    // read-only and deny replacement until both verification and SSH finish.
    // Field order releases this handle before TempPath cleans up.
    #[cfg(windows)]
    _guard: fs::File,
    file: TempPath,
    algorithms: &'static str,
}

impl HostKey {
    fn name(&self) -> &str {
        // tempfile generates an ASCII basename. A relative name avoids quoting
        // an arbitrary Unicode user profile or a path containing spaces twice
        // (sftp.exe spawns ssh.exe).
        self.file.file_name().unwrap().to_str().unwrap()
    }

    fn checked(cwd: &Path, line: &str, expected: &str) -> Result<Self, String> {
        let parts = line.split_ascii_whitespace().collect::<Vec<_>>();
        let (kind, blob) = match parts.as_slice() {
            [kind, blob] => (*kind, *blob),
            [host, kind, blob, ..] if !host.starts_with(['#', '@']) => (*kind, *blob),
            _ => return Err(BAD_PIN.into()),
        };
        let algorithms = match kind {
            "ssh-ed25519" => "ssh-ed25519",
            "ecdsa-sha2-nistp256" => "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp384" => "ecdsa-sha2-nistp384",
            "ecdsa-sha2-nistp521" => "ecdsa-sha2-nistp521",
            "ssh-rsa" => "rsa-sha2-512,rsa-sha2-256",
            _ => return Err(BAD_PIN.into()),
        };
        if blob.len() > 8192
            || !blob
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        {
            return Err(BAD_PIN.into());
        }
        // Retain just one public key, no host names, comments or commands from
        // a scan. OpenSSH checks this exact file during the real connection.
        let mut file = tempfile::Builder::new()
            .prefix("tube-pin-")
            .tempfile_in(cwd)
            .map_err(|_| BAD_PATH)?;
        writeln!(file, "tube-pinned {kind} {blob}").map_err(|_| BAD_PATH)?;
        file.flush().map_err(|_| BAD_PATH)?;
        let file = file.into_temp_path();
        #[cfg(windows)]
        let guard = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&file)
                .map_err(|_| BAD_PATH)?
        };
        let key = HostKey {
            #[cfg(windows)]
            _guard: guard,
            file,
            algorithms,
        };
        let mut tool = command("ssh-keygen")?;
        tool.current_dir(cwd)
            .args(["-E", "sha256", "-l", "-f", key.name()]);
        let info = run(&mut tool, &[], Duration::from_secs(5), &[], false)?;
        if String::from_utf8_lossy(&info)
            .split_ascii_whitespace()
            .nth(1)
            != Some(expected)
        {
            return Err(BAD_PIN.into());
        }
        Ok(key)
    }
}

impl Ssh {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.host)
            || self.port == 0
            || self
                .user
                .as_ref()
                .is_some_and(|u| !valid_name(u) || u.len() > 64)
        {
            return Err(BAD_PROFILE.into());
        }
        if !self.fingerprint.strip_prefix("SHA256:").is_some_and(|s| {
            s.len() == 43
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
        }) {
            return Err("HOST_KEY:需要独立核验的 SHA256 主机指纹".into());
        }
        Ok(())
    }

    fn options(&self, cmd: &mut Command) {
        for opt in OPTIONS {
            cmd.args(["-o", opt]);
        }
        cmd.arg("-o").arg(format!("Port={}", self.port));
        if let Some(user) = &self.user {
            cmd.arg("-o").arg(format!("User={user}"));
        }
    }

    fn hostname(&self) -> Result<String, String> {
        // -G is local only. Discard every field except the effective HostName.
        let mut cmd = command("ssh")?;
        self.options(&mut cmd);
        cmd.arg("-G").arg(&self.host);
        let cfg = run(&mut cmd, &[], Duration::from_secs(8), &[], false)?;
        String::from_utf8_lossy(&cfg)
            .lines()
            .find_map(|s| s.strip_prefix("hostname "))
            .filter(|s| valid_name(s))
            .map(|s| s.to_ascii_lowercase())
            .ok_or_else(|| BAD_PROFILE.into())
    }

    fn pin(&self, cwd: &Path, host: &str) -> Result<HostKey, String> {
        let endpoint = if self.port == 22 {
            host.to_owned()
        } else {
            format!("[{host}]:{}", self.port)
        };
        let mut lookup = command("ssh-keygen")?;
        lookup.args(["-F", &endpoint]);
        let candidates =
            run(&mut lookup, &[], Duration::from_secs(5), &[], false).unwrap_or_default();
        let check = |data: &[u8]| {
            String::from_utf8_lossy(data)
                .lines()
                .take(32)
                .find_map(|line| HostKey::checked(cwd, line, &self.fingerprint).ok())
        };
        if let Some(key) = check(&candidates) {
            return Ok(key);
        }
        // An unauthenticated scan is just a source of candidate bytes. It
        // cannot supply trust, change a pin, or modify the user's known_hosts.
        let mut scan = command("ssh-keyscan")?;
        scan.args([
            "-T",
            "6",
            "-t",
            "ed25519,ecdsa,rsa",
            "-p",
            &self.port.to_string(),
            host,
        ]);
        let found = run(&mut scan, &[], Duration::from_secs(12), &[], false).map_err(|e| {
            if e.starts_with("REMOTE:") {
                "HOST_KEY:无法获取候选公钥，请核实联网与系统 known_hosts 条目".to_owned()
            } else {
                e
            }
        })?;
        check(&found).ok_or_else(|| BAD_PIN.into())
    }

    fn prepare(&self, cmd: &mut Command, cwd: &Path) -> Result<HostKey, String> {
        self.validate()?;
        let host = self.hostname()?;
        let key = self.pin(cwd, &host)?;
        self.configure_pinned(cmd, cwd, &host, &key);
        Ok(key)
    }

    fn configure_pinned(&self, cmd: &mut Command, cwd: &Path, host: &str, key: &HostKey) {
        self.options(cmd);
        cmd.current_dir(cwd)
            .arg("-o")
            .arg(format!("HostName={host}"))
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", key.name()))
            .arg("-o")
            .arg(format!("HostKeyAlgorithms={}", key.algorithms))
            .arg(&self.host);
    }

    /// script must be a fixed, application-owned command. Data goes to stdin.
    pub fn exec(&self, script: &str, stdin: &[u8]) -> Result<Vec<u8>, String> {
        if script.is_empty() || script.contains('\0') || script.encode_utf16().count() > 29000 {
            return Err("CONFIG:固定远端命令长度无效".into());
        }
        let dir = tempfile::Builder::new()
            .prefix("tube-ssh-")
            .tempdir()
            .map_err(|_| BAD_PATH)?;
        let mut cmd = command("ssh")?;
        cmd.arg("-T");
        let _pin = self.prepare(&mut cmd, dir.path())?;
        cmd.arg(script);
        run(&mut cmd, stdin, Duration::from_secs(45), &[], false)
    }

    /// cwd is a private staging directory. A download always creates fresh
    /// files, leaving failed partial transfers untouched for the caller.
    pub fn transfer(&self, cwd: &Path, batch: &str) -> Result<(), String> {
        let downloads = check_batch(cwd, batch)?;
        self.checked_transfer(cwd, batch, downloads)
    }

    /// Only the v1 collector may resume a private, newly staged partial file.
    pub(super) fn resume(&self, cwd: &Path, batch: &str) -> Result<(), String> {
        let downloads = check_transfers(cwd, batch, true)?;
        self.checked_transfer(cwd, batch, downloads)
    }

    fn checked_transfer(
        &self,
        cwd: &Path,
        batch: &str,
        downloads: Vec<PathBuf>,
    ) -> Result<(), String> {
        let mut cmd = command("sftp")?;
        cmd.arg("-S").arg(program("ssh")?).args(["-b", "-"]);
        let _pin = self.prepare(&mut cmd, cwd)?;
        let mut commands = batch.as_bytes().to_vec();
        if !commands.ends_with(b"\n") {
            commands.push(b'\n');
        }
        run(
            &mut cmd,
            &commands,
            Duration::from_secs(90),
            &downloads,
            true,
        )?;
        if !downloads.iter().all(|p| p.is_file()) {
            return Err("INCOMPLETE:SFTP 未回读全部文件".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Synthetic SSH wire-format fixture with public bytes 0..31. No live host.
    const HOST: &str = "cluster.example.invalid";
    const PIN: &str = "SHA256:ZkAslGjFiUHdGf/WUL8rQvkib4PTvQatUV0OUQSncCA";
    const PUB: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f";

    fn test_server() -> Ssh {
        Ssh {
            host: HOST.into(),
            port: 22,
            user: None,
            fingerprint: PIN.into(),
        }
    }

    #[test]
    fn rejects_option_injection_before_any_command() {
        for text in [
            "",
            "-o",
            "x -p 1",
            "user@host",
            "h\nabc",
            "%h",
            "$(evil)",
            "x;",
        ] {
            let mut bad = test_server();
            bad.host = text.into();
            assert!(bad.validate().is_err());
            bad.host = HOST.into();
            bad.user = Some(text.into());
            assert!(bad.validate().is_err());
        }
        let mut bad = test_server();
        bad.port = 0;
        assert!(bad.validate().is_err());
        bad.port = 22;
        bad.fingerprint = "SHA256:abc".into();
        assert!(bad.validate().is_err());
        bad.fingerprint = PIN.into();
        bad.host = "cluster-test".into();
        assert!(bad.validate().is_ok());
    }

    #[test]
    fn public_key_checked_offline_with_unicode_cwd() {
        let dir = tempfile::Builder::new()
            .prefix("集群 测试 ")
            .tempdir()
            .unwrap();
        let key = HostKey::checked(dir.path(), PUB, PIN).unwrap();
        assert_eq!(
            fs::read_to_string(&key.file).unwrap(),
            format!("tube-pinned {PUB}\n")
        );
        assert_eq!(key.algorithms, "ssh-ed25519");
        assert!(HostKey::checked(dir.path(), PUB, &format!("SHA256:{}", "0".repeat(43))).is_err());
        drop(key);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn openssh_configuration_is_local_direct_and_batch_only() {
        // -G prints configuration and exits before opening a connection.
        // -F points only to this synthetic, intentionally conflicting profile.
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("mock-config"),
            concat!(
                "Host *\n",
                "  ProxyJump blocked.invalid\n",
                "  UserKnownHostsFile other-hosts\n",
                "  ForwardAgent yes\n",
                "  PermitLocalCommand yes\n",
                "  KnownHostsCommand ignored\n",
                "  RemoteCommand ignored\n",
                "  LocalForward 12222 blocked.invalid:22\n",
                "  ControlPath other-control\n",
            ),
        )
        .unwrap();
        let mut cmd = command("ssh").unwrap();
        cmd.args(["-G", "-F", "mock-config"]);
        let key = HostKey::checked(dir.path(), PUB, PIN).unwrap();
        test_server().configure_pinned(&mut cmd, dir.path(), HOST, &key);
        let out = run(&mut cmd, &[], Duration::from_secs(5), &[], false).unwrap();
        let cfg = String::from_utf8(out).unwrap();
        assert!(
            !["blocked.invalid", "other-hosts", "other-control", "ignored"]
                .iter()
                .any(|s| cfg.contains(s))
        );
        for expected in [
            "hostname cluster.example.invalid",
            "port 22",
            "batchmode yes",
            "stricthostkeychecking true",
            "hostkeyalias tube-pinned",
            "permitlocalcommand no",
            "forwardagent no",
            "hostkeyalgorithms ssh-ed25519",
        ] {
            assert!(
                cfg.lines().any(|line| line == expected),
                "missing {expected}"
            );
        }
        assert!(!cfg
            .lines()
            .any(|l| l.starts_with("proxycommand ") || l.starts_with("proxyjump ")));
    }

    #[test]
    fn resume_is_scoped_to_an_existing_private_path() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        fs::create_dir(d.join("bundle")).unwrap();
        fs::write(d.join("bundle/input.json"), b"prefix").unwrap();
        let valid = "cd tasks/test\nreget bundle/input.json bundle/input.json\n";
        assert!(check_batch(d, valid).is_err());
        assert!(check_transfers(d, valid, true).is_ok());
        for batch in [
            "reget a unknown",
            "reget a ../b",
            "reget x bundle",
            "reget x bundle/input.json\n!echo",
            "reget x bundle/input.json\nreget y bundle/input.json",
        ] {
            assert!(check_transfers(d, batch, true).is_err());
        }
    }

    #[test]
    fn restricted_sftp_vocabulary_and_no_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        fs::write(d.join("data.bin"), b"input").unwrap();
        assert!(check_batch(
            d,
            "cd run-1\nmkdir a\nput data.bin a/input.bin\nget a/e.bin out.part\n"
        )
        .is_ok());
        for cmd in [
            "!echo",
            "get a data.bin",
            "put ../input",
            "cd /tmp",
            "get #",
            "get foo C:/evil",
            "get a ../foo",
            "get *",
            "get a\n!echo",
            "rm data.bin",
            "-get a",
            "get -r a",
            "put data.bin a;bad",
            "get a x\nget b x",
        ] {
            assert!(check_batch(d, cmd).is_err(), "accepted {cmd}");
        }
    }

    #[test]
    fn no_raw_client_errors_or_credentials() {
        for (text, code) in [
            ("Host key verification failed.", "HOST_KEY"),
            ("Permission denied (publickey).", "SSH_AUTH"),
            ("open local: Permission denied", "PERMISSION"),
            ("connection reset by peer", "NETWORK"),
            ("no such file", "INCOMPLETE"),
        ] {
            let detail = failure(format!("{text} sensitive").as_bytes(), true, Some(1));
            assert!(detail.starts_with(code));
            assert!(!detail.contains("sensitive"));
        }
    }

    #[test]
    fn output_and_timeout_limits() {
        let bytes = &b"abc"[..];
        assert_eq!(reader(bytes, 2).recv().unwrap().unwrap_err(), LIMIT);
        let mut local = command("ssh-keygen").unwrap();
        local.args(["-l", "-f", "not-a-key"]);
        assert_eq!(
            run(&mut local, &[], Duration::ZERO, &[], false).unwrap_err(),
            TIMEOUT
        );
    }
}
