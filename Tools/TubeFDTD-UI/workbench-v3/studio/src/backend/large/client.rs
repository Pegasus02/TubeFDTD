//! Verified optional Python client. Only cancellation accepts a job argument.
use super::*;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Action {
    Status,
    Logs,
    Fetch,
    Submit,
    CheckCancel(String),
    Cancel(String),
}

impl Action {
    pub(super) fn op(&self) -> &'static str {
        match self {
            Self::Status | Self::CheckCancel(_) => "status",
            Self::Logs => "logs",
            Self::Fetch => "fetch",
            Self::Submit => "submit",
            Self::Cancel(_) => "cancel",
        }
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Status => "作业状态与进度",
            Self::CheckCancel(_) => "核对待取消的作业",
            Self::Logs => "远端日志",
            Self::Fetch => "求解摘要",
            Self::Submit => "提交回执",
            Self::Cancel(_) => "取消回执",
        }
    }
}

#[derive(serde::Deserialize, Clone, Default, Debug, PartialEq, Eq)]
#[serde(default)]
pub(super) struct Target {
    pub(super) profile: String,
    pub(super) target_sha256: String,
    pub(super) preset_sha256: String,
    pub(super) approved_account: String,
    pub(super) run_label: String,
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(serde::Deserialize, Default, Debug)]
pub(super) struct Reply {
    pub(super) ok: bool,
    pub(super) text: String,
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) state: Option<String>,
    #[serde(default)]
    pub(super) can_submit: bool,
    #[serde(default)]
    pub(super) can_cancel: bool,
    #[serde(flatten)]
    pub(super) target: Target,
}

impl Reply {
    pub(super) fn id(&self) -> &str {
        self.id.as_deref().unwrap_or("")
    }

    pub(super) fn state(&self) -> &str {
        self.state.as_deref().unwrap_or("")
    }

    pub(super) fn ready(&self) -> bool {
        self.ok
            && self.can_submit
            && self.state() == "IDLE"
            && self.id().is_empty()
            && !self.target.approved_account.is_empty()
            && valid_digest(&self.target.target_sha256)
            && valid_digest(&self.target.preset_sha256)
    }

    pub(super) fn active(&self) -> bool {
        self.ok
            && self.can_cancel
            && valid_digest(&self.target.target_sha256)
            && valid_id(self.id())
            && matches!(self.state(), "PENDING" | "RUNNING")
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('0')
        && id.len() <= 20
        && id.bytes().all(|b| b.is_ascii_digit())
}

fn parse_reply(raw: &[u8], success: bool) -> Result<Reply> {
    let answer: Reply = serde_json::from_slice(raw)
        .map_err(|_| "未收到有效的控制程序回执。请重连核实远端状态。".to_string())?;
    if !success || !answer.ok {
        return Err(if answer.text.trim().is_empty() {
            "请求失败，请刷新状态后再操作。".into()
        } else {
            answer.text
        });
    }
    Ok(answer)
}

const CLIENT: [(&str, &[u8]); 2] = [
    ("control.py", include_bytes!("../../../../large/control.py")),
    (
        "preset_protocol.py",
        include_bytes!("../../../../large/preset_protocol.py"),
    ),
];

fn command(python: &Path, dir: &Path, action: &Action) -> Result<Command> {
    if !python.is_file() {
        return Err("找不到本机 TubeFDTD Python 环境，请检查 venv 安装。".into());
    }
    for (name, expected) in CLIENT {
        let script = inside(dir, name)?;
        check(
            read(&script, expected.len() as u64).is_ok_and(|bytes| bytes == expected),
            "缺少匹配的大规模控制器，请用同版源码运行 prepare.py --large。",
        )?;
    }
    let mut cmd = Command::new(python);
    cmd.current_dir(dir)
        .args(["-I", "-B", "-X", "utf8", "control.py", action.op()])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    if let Action::Cancel(id) = action {
        check(valid_id(id), "请先刷新作业编号")?;
        cmd.arg(id);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    Ok(cmd)
}

fn bind(cmd: &mut Command, action: &Action, target: &Target) -> Result<()> {
    for key in [
        "TUBE_LARGE_TARGET",
        "TUBE_PRESET_SHA256",
        "TUBE_LARGE_RUN",
        "TUBE_LARGE_ACCOUNT",
    ] {
        cmd.env_remove(key);
    }
    if matches!(
        action,
        Action::Submit | Action::CheckCancel(_) | Action::Cancel(_)
    ) {
        check(valid_digest(&target.target_sha256), "请先刷新站点和预设。")?;
        cmd.env("TUBE_LARGE_TARGET", &target.target_sha256);
        if matches!(action, Action::Submit) {
            check(!target.approved_account.is_empty(), "请先核对站点账户。")?;
            cmd.env("TUBE_LARGE_ACCOUNT", &target.approved_account);
        }
        if !target.preset_sha256.is_empty() {
            cmd.env("TUBE_PRESET_SHA256", &target.preset_sha256);
        }
        if matches!(action, Action::Cancel(_)) {
            cmd.env("TUBE_LARGE_RUN", &target.run_label);
        }
    }
    Ok(())
}

pub(super) fn call(action: &Action, target: &Target) -> Result<Reply> {
    let python = crate::python_runtime()?;
    let dir = inside(&crate::installation_root()?, "bin/large")?;
    let mut cmd = command(&python, &dir, action)?;
    bind(&mut cmd, action, target)?;
    let out = cmd.output().map_err(io)?;
    parse_reply(&out.stdout, out.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_cannot_mark_an_operation_successful() {
        let message =
            r#"{"ok":true,"id":"38","text":"第 1 行\n第 2 行","state":"RUNNING"}"#.as_bytes();
        assert_eq!(parse_reply(message, true).unwrap().text, "第 1 行\n第 2 行");
        assert!(parse_reply(message, false).is_err());
        assert!(parse_reply(b"{}", true).is_err());
        assert_eq!(
            parse_reply(br#"{"ok":false,"text":"offline"}"#, false).unwrap_err(),
            "offline"
        );
    }

    #[test]
    fn mutating_commands_bind_the_confirmed_destination() {
        let mut cmd = Command::new("python");
        assert!(bind(&mut cmd, &Action::Submit, &Target::default()).is_err());
        let fields = json!({"ok": true, "text":"", "profile":"demo",
            "target_sha256":"a".repeat(64), "preset_sha256":"b".repeat(64),
            "run_label":"ring_1234567890abcdef", "id":"42", "state":"RUNNING", "can_cancel":true});
        let reply = parse_reply(fields.to_string().as_bytes(), true).unwrap();
        assert!(reply.active());
        bind(&mut cmd, &Action::Cancel("42".into()), &reply.target).unwrap();
        let env: std::collections::HashMap<_, _> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?, v?.to_str()?)))
            .collect();
        assert_eq!(env["TUBE_LARGE_TARGET"], "a".repeat(64));
        assert_eq!(env["TUBE_PRESET_SHA256"], "b".repeat(64));
        assert_eq!(env["TUBE_LARGE_RUN"], "ring_1234567890abcdef");
        assert!(bind(&mut cmd, &Action::Submit, &reply.target).is_err());
        let mut target = reply.target;
        target.approved_account = "approved".into();
        bind(&mut cmd, &Action::Submit, &target).unwrap();
        assert!(cmd.get_envs().any(|(k, v)| {
            k == "TUBE_LARGE_ACCOUNT" && v == Some(std::ffi::OsStr::new("approved"))
        }));
        bind(&mut cmd, &Action::Status, &target).unwrap();
        assert!(cmd.get_envs().all(|(_, v)| v.is_none()));
    }

    #[test]
    fn only_cancel_passes_the_job_number() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let python = dir.join("python.exe");
        std::fs::write(&python, b"").unwrap();
        assert!(command(&python, dir, &Action::Status).is_err());
        std::fs::write(dir.join("control.py"), b"").unwrap();
        assert!(command(&python, dir, &Action::Status).is_err());
        for (name, data) in CLIENT {
            assert!(command(&python, dir, &Action::Status).is_err());
            std::fs::write(dir.join(name), data).unwrap();
        }
        for (action, op) in [
            (Action::CheckCancel("42".to_owned()), "status"),
            (Action::Status, "status"),
            (Action::Submit, "submit"),
            (Action::Logs, "logs"),
            (Action::Fetch, "fetch"),
            (Action::Cancel("42".to_owned()), "cancel"),
        ] {
            let cmd = command(&python, dir, &action).unwrap();
            assert_eq!(cmd.get_current_dir(), Some(dir));
            let mut want = vec!["-I", "-B", "-X", "utf8", "control.py", op];
            if op == "cancel" {
                want.push("42");
            }
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), want);
        }
        assert!(command(&python, dir, &Action::Cancel("42 7".into())).is_err());
    }
}
